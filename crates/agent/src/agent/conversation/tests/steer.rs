//! Shared by the Agent unit tests and the daemon Conversation integration suite.
//! Keep this module independent of Rig and the daemon binary.

use std::path::PathBuf;

use metheus_daemon_core::store::Store;
use ring::digest::{SHA256, digest};
use tokio::sync::oneshot;
use uuid::Uuid;

/// Own the same on-disk Conversation across Store or daemon lifetimes.
pub struct RecoveryHome {
    _profile: tempfile::TempDir,
    pub db: PathBuf,
}

impl RecoveryHome {
    pub fn new() -> Self {
        let profile = tempfile::tempdir().unwrap();
        let db = profile.path().join("conversation/.metheus/metheus.sqlite3");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        std::fs::File::create_new(&db).unwrap();
        Self {
            _profile: profile,
            db,
        }
    }

    /// Drop the previous Store or stop the process before running startup recovery.
    pub fn open(&self) -> Store {
        Store::open(&self.db).unwrap()
    }
}

/// Await the first future inside the tool executor. The second resolves only after
/// entry, yielding the one-shot release handle. Its `closed()` observes cancellation.
pub fn tool_barrier<T>() -> (
    impl Future<Output = T>,
    impl Future<Output = oneshot::Sender<T>>,
) {
    let (entered, started) = oneshot::channel();
    let tool = async move {
        let (release, result) = oneshot::channel();
        assert!(entered.send(release).is_ok(), "tool controller dropped");
        result.await.expect("tool dropped without release")
    };
    (
        tool,
        async move { started.await.expect("tool did not start") },
    )
}

#[tokio::test(start_paused = true)]
async fn a_tool_can_be_held_across_other_work_and_released_once() {
    let (tool, started) = tool_barrier();
    let running = tokio::spawn(tool);
    let release = started.await;
    tokio::time::advance(std::time::Duration::from_secs(300)).await;
    assert!(!running.is_finished());
    release.send("label written").unwrap();
    assert_eq!(running.await.unwrap(), "label written");
}

pub struct DeviceSender {
    pub id: Uuid,
    pub token: String,
}

impl DeviceSender {
    /// Pair before launching the daemon so both adapters use the same durable identity.
    pub async fn pair(store: &Store, name: &str) -> Self {
        let code = digest(&SHA256, Uuid::new_v4().as_bytes());
        let token = Uuid::new_v4().to_string();
        store
            .issue_pairing_code(code, name.into(), 1, 10)
            .await
            .unwrap();
        let device = store
            .exchange_pairing_code(code, digest(&SHA256, token.as_bytes()), None, 2)
            .await
            .unwrap()
            .unwrap();
        Self {
            id: device.id,
            token,
        }
    }
}
