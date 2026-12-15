//! The daemon owns profile deletion even on starts without a graphical executor.
use super::{Executor, executor::Client};
use crate::store::Store;
use metheus_private_fs::{open_absolute_dir, open_dir};
use std::{
    io,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Clone)]
pub struct Profiles {
    home: PathBuf,
    store: Store,
    client: Option<Client>,
}

impl Profiles {
    /// Retry only committed deletions before admitting screen requests. A
    /// fresh database must leave every existing profile alone.
    pub async fn recover(store: &Store, home: &Path, executor: Option<&Executor>) -> Self {
        let mut profiles = Self {
            store: store.clone(),
            home: home.to_owned(),
            client: None,
        };
        let pending = store
            .with_connection(|db| {
                let mut stmt = db.prepare("SELECT bot_id FROM pending_profile_deletions")?;
                let rows = stmt.query_map([], |row| row.get(0).map(Uuid::from_bytes))?;
                Ok(rows.collect::<Result<Vec<_>, _>>()?)
            })
            .await;
        match pending {
            Ok(bots) => {
                for bot in bots {
                    profiles.delete(bot).await;
                }
            }
            Err(_) => report(),
        }
        profiles.client = executor.map(|executor| executor.client.clone());
        profiles
    }

    /// Exercise a committed deletion without running the agent in graphical tests.
    #[cfg(feature = "test-util")]
    pub async fn delete_bot(&self, bot: Uuid) {
        assert!(self.store.delete_bot(bot).await.expect("delete test Bot"));
        self.delete(bot).await;
    }

    pub(crate) async fn delete(&self, bot: Uuid) {
        if let Some(client) = &self.client
            && !client.delete(bot).await
        {
            report();
            return;
        }
        let home = self.home.clone();
        if !matches!(
            tokio::task::spawn_blocking(move || remove(&home, bot)).await,
            Ok(Ok(()))
        ) {
            report();
            return;
        }
        if self
            .store
            .with_connection(move |db| {
                db.execute(
                    "DELETE FROM pending_profile_deletions WHERE bot_id = ?1",
                    [bot.as_bytes()],
                )?;
                Ok(())
            })
            .await
            .is_err()
        {
            report();
        }
    }
}

fn report() {
    tracing::error!(
        error_code = "browser_profile_deletion_failed",
        "Could not finish browser profile deletion"
    );
}

fn remove(home: &Path, bot: Uuid) -> io::Result<()> {
    let home = open_absolute_dir(&home.canonicalize()?)?;
    let root = match open_dir(&home, "chromium".as_ref()) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    let name = bot.to_string();
    let profile = match open_dir(&root, name.as_ref()) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    wait_for_exit(&profile)?;
    drop(profile);
    root.remove_dir_all(name)
}

// After a crash the executor can exit just before Chromium receives its
// parent-death signal. Read the lock target as data, never as a pathname.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn wait_for_exit(profile: &cap_std::fs::Dir) -> io::Result<()> {
    use rustix::{
        io::Errno,
        process::{Pid, test_kill_process},
        system::uname,
    };
    use std::time::{Duration, Instant};

    let lock = match profile.read_link_contents("SingletonLock") {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    let (host, pid) = lock
        .to_str()
        .and_then(|s| s.rsplit_once('-'))
        .and_then(|(host, pid)| Some((host, Pid::from_raw(pid.parse().ok()?)?)))
        .ok_or(io::ErrorKind::InvalidData)?;
    // This daemon holds the home's lock, so a lock from another host (such as a
    // replaced container) is stale. Its PID could belong to any process here.
    if uname().nodename().to_bytes() != host.as_bytes() {
        return Ok(());
    }
    let deadline = Instant::now() + Duration::from_secs(1);
    while test_kill_process(pid) != Err(Errno::SRCH) {
        if Instant::now() >= deadline {
            return Err(io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}
