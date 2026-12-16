//! The daemon owns profile deletion even on starts without a graphical executor.
use super::{Executor, executor::Client};
use crate::store::Store;
use cap_std::fs::Dir;
use metheus_private_fs::open_dir;
use std::{io, sync::Arc};
use uuid::Uuid;

#[derive(Clone)]
pub struct Profiles {
    // The locked home itself. Another home could since have taken its path.
    home: Arc<Dir>,
    store: Store,
    client: Option<Client>,
}

impl Profiles {
    /// Retry only committed deletions before admitting screen requests. A
    /// fresh database must leave every existing profile alone.
    pub async fn recover(store: &Store, home: Dir, executor: Option<&Executor>) -> Self {
        let mut profiles = Self {
            store: store.clone(),
            home: Arc::new(home),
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
        let home = Arc::clone(&self.home);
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

fn remove(home: &Dir, bot: Uuid) -> io::Result<()> {
    let root = match open_dir(home, "chromium".as_ref()) {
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use cap_std::ambient_authority;
    use std::fs;

    #[test]
    fn removal_stays_in_the_locked_home_after_another_takes_its_path() {
        let directory = tempfile::tempdir().unwrap();
        let (path, moved) = (
            directory.path().join("home"),
            directory.path().join("moved"),
        );
        let bot = Uuid::new_v4();
        let profile = format!("chromium/{bot}");
        fs::create_dir_all(path.join(&profile)).unwrap();
        let home = Dir::open_ambient_dir(&path, ambient_authority()).unwrap();
        fs::rename(&path, &moved).unwrap();
        fs::create_dir_all(path.join(&profile)).unwrap();
        remove(&home, bot).unwrap();
        assert!(!moved.join(&profile).exists());
        assert!(path.join(&profile).exists());
    }
}
