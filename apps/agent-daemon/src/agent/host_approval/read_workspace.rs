//! Retain typed filesystem failures until the authorized host read can retry them.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use rig_harness::prelude::CallPlace;
use rig_harness::rig_tools::process::{Launcher, Process, Spawn};
use rig_harness::rig_tools::workspace::{Contents, Excerpt, Listed, Listing, Stat, Workspace};
use tokio::runtime::Handle;

use crate::agent::read_retry::{ReadRetry, transient_io};
use crate::approvals::Check;
use crate::store::Store;

pub(super) type ReadGrant = Arc<OnceLock<Grant>>;

pub(super) struct Grant {
    pub(super) revision: i64,
    pub(super) target: PathBuf,
    pub(super) check: Check,
}

pub(super) struct ReadWorkspace {
    workspace: Arc<dyn Workspace>,
    grant: ReadGrant,
    store: Store,
    runtime: Handle,
    retries: Mutex<ReadRetry>,
}

impl fmt::Debug for ReadWorkspace {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ReadWorkspace")
            .finish_non_exhaustive()
    }
}

impl ReadWorkspace {
    pub(super) fn place(
        place: &CallPlace,
        grant: ReadGrant,
        store: Store,
        runtime: Handle,
    ) -> CallPlace {
        CallPlace {
            workspace: Arc::new(Self {
                workspace: place.workspace.clone(),
                grant,
                store,
                runtime,
                retries: Mutex::default(),
            }),
            ..place.clone()
        }
    }

    fn read_with_retry<T>(&self, path: &Path, read: impl Fn() -> io::Result<T>) -> io::Result<T> {
        loop {
            let result = read();
            let Some(grant) = self
                .grant
                .get()
                .filter(|_| result.as_ref().is_err_and(transient_io))
            else {
                return result;
            };
            let Some(delay) = self
                .retries
                .lock()
                .expect("host read retries poisoned")
                .next_delay()
            else {
                return result;
            };
            // Rig calls read/excerpt from its blocking tool worker. Wait and
            // verify the original scope there before invoking the next read.
            let authorized = self.runtime.block_on(async {
                tokio::time::sleep(delay).await;
                self.store
                    .approval_is_current(Some(grant.revision), grant.check.clone())
                    .await
                    .unwrap_or(false)
            });
            if !authorized || self.workspace.canonical(path) != grant.target {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Host read authorization changed",
                ));
            }
        }
    }
}

impl Workspace for ReadWorkspace {
    fn host(&self) -> Option<&str> {
        self.workspace.host()
    }

    fn host_for(&self, path: &Path) -> Option<&str> {
        self.workspace.host_for(path)
    }

    fn stat(&self, path: &Path) -> io::Result<Stat> {
        self.workspace.stat(path)
    }

    fn read(&self, path: &Path, limit: u64) -> io::Result<Contents> {
        self.read_with_retry(path, || self.workspace.read(path, limit))
    }

    fn excerpt(&self, path: &Path, first: usize, count: usize) -> io::Result<Excerpt> {
        self.read_with_retry(path, || self.workspace.excerpt(path, first, count))
    }

    fn canonical(&self, path: &Path) -> PathBuf {
        self.workspace.canonical(path)
    }

    fn join(&self, base: &Path, path: &Path) -> PathBuf {
        self.workspace.join(base, path)
    }

    fn files(&self, root: &Path, glob: Option<&str>, listing: Listing) -> io::Result<Listed> {
        self.workspace.files(root, glob, listing)
    }

    fn write(&self, _: &Path, _: &[u8]) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn remove(&self, _: &Path) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn rename(&self, _: &Path, _: &Path) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn spawn(
        &self,
        _: &Launcher,
        _: Option<&Path>,
        _: &OsStr,
        _: &[OsString],
        _: Spawn,
    ) -> io::Result<Process> {
        Err(io::ErrorKind::Unsupported.into())
    }
}
