//! Retry typed I/O failures only while the original read approval is current.

use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use metheus_local_tools::{Error, ReadResult};
use rig_harness::prelude::CallPlace;

use crate::agent::host_tools::resolve;
use metheus_daemon_core::approvals::Check;
use metheus_daemon_core::read_retry::{ReadRetry, transient_io};
use metheus_daemon_core::store::Store;

pub(in crate::agent) type FileGrant = Arc<OnceLock<Grant>>;

pub(in crate::agent) struct Grant {
    pub(in crate::agent) target: PathBuf,
    pub(super) retry: Option<ReadApproval>,
}

pub(super) struct ReadApproval {
    pub(super) revision: i64,
    pub(super) check: Check,
    pub(super) store: Store,
}

pub(in crate::agent) async fn read<F: Future<Output = Result<ReadResult, Error>>>(
    grant: &FileGrant,
    place: &CallPlace,
    path: &Path,
    mut attempt: impl FnMut() -> F,
) -> Result<ReadResult, Error> {
    let Some(Grant {
        target,
        retry: Some(approval),
    }) = grant.get()
    else {
        return attempt().await;
    };
    let mut retries = ReadRetry::default();
    loop {
        let result = attempt().await;
        if !matches!(&result, Err(Error::Io(error)) if transient_io(error)) || !retries.wait().await
        {
            return result;
        }
        let authorized = approval
            .store
            .approval_is_current(Some(approval.revision), approval.check.clone())
            .await
            .unwrap_or(false);
        if !authorized || !resolve(place, path).is_ok_and(|current| current == *target) {
            return Err(Error::Access(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Host read authorization changed",
            )));
        }
    }
}
