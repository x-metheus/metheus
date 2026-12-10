//! Observe workspace metadata on the daemon host, under the same path boundary as Prechecks.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use cap_std::fs::{Dir, Metadata};
use cap_std::time::SystemTime;
use metheus_private_fs::open_absolute_dir;
use rig_harness::prelude::Wake;
use tokio::sync::{Semaphore, mpsc, oneshot, watch};
use uuid::Uuid;

use crate::agent::AgentCommand;
use crate::store::scheduled_tasks::events::{Event, EventData, FileChange, Registration};
use crate::workspace_path;

const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
const VALIDATION_TIMEOUT: Duration = Duration::from_secs(2);
const UNSAFE_PATH: &str =
    "A file Trigger needs a regular Agent Workspace file path without symlinks.";
static VALIDATIONS: Semaphore = Semaphore::const_new(1);

type Registrations = HashMap<Uuid, Watch>;

#[derive(Clone)]
struct Watch {
    registration: Registration,
    initial: Option<Snapshot>,
}

pub(crate) struct InitialSnapshot {
    path: String,
    snapshot: Snapshot,
}

pub(crate) struct Watches {
    registrations: watch::Sender<Registrations>,
}

impl Watches {
    pub(crate) fn new(
        workspace: Option<PathBuf>,
        turns: mpsc::UnboundedSender<AgentCommand>,
        wake: Wake,
    ) -> Self {
        let (registrations, updates) = watch::channel(HashMap::new());
        if let Some(workspace) = workspace {
            tokio::spawn(watch_files(Arc::from(workspace), updates, turns, wake));
        }
        Self { registrations }
    }

    pub(crate) fn set(
        &self,
        task: Uuid,
        registration: Option<Registration>,
        initial: Option<InitialSnapshot>,
    ) {
        self.registrations.send_if_modified(|registrations| {
            if registrations.get(&task).map(|watch| &watch.registration) == registration.as_ref() {
                return false;
            }
            if let Some(registration) = registration
                && let Some(path) = registration.trigger.workspace_file()
            {
                let initial = initial
                    .filter(|initial| initial.path == path)
                    .map(|initial| initial.snapshot);
                registrations.insert(
                    task,
                    Watch {
                        registration,
                        initial,
                    },
                );
            } else {
                registrations.remove(&task);
            }
            true
        });
    }

    pub(crate) fn discard_bot(&self, bot: Uuid) {
        self.registrations.send_if_modified(|registrations| {
            let before = registrations.len();
            registrations.retain(|_, watch| watch.registration.bot != bot);
            before != registrations.len()
        });
    }
}

/// Check a file Trigger and capture the baseline for its first watcher sample.
///
/// # Errors
/// Returns the tool's rejection reason if the path is unsafe or the workspace probe fails.
pub(crate) async fn validate(
    workspace: Option<PathBuf>,
    path: String,
) -> Result<InitialSnapshot, &'static str> {
    workspace_path::validate(&path)?;
    let workspace = workspace
        .ok_or("Enable Daemon-host file tools to configure an Agent Workspace file Trigger.")?;
    #[cfg(test)]
    test_support::wait_at_validation_barrier(&workspace).await;
    let permit = VALIDATIONS
        .try_acquire()
        .map_err(|_| "The Agent Workspace could not be checked. Try again.")?;
    let probe = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let directory = open_absolute_dir(&workspace)
            .map_err(|_| "The configured Agent Workspace is unavailable or has moved.")?;
        let snapshot = snapshot(directory, &path).map_err(|_| UNSAFE_PATH)?;
        Ok(InitialSnapshot { path, snapshot })
    });
    tokio::time::timeout(VALIDATION_TIMEOUT, probe)
        .await
        .map_err(|_| "The Agent Workspace path check timed out.")?
        .map_err(|_| "The Agent Workspace could not be checked. Try again.")?
}

async fn watch_files(
    workspace: Arc<Path>,
    mut updates: watch::Receiver<Registrations>,
    turns: mpsc::UnboundedSender<AgentCommand>,
    wake: Wake,
) {
    let mut baselines = Baselines::default();
    loop {
        let registrations = updates.borrow_and_update().clone();
        baselines.retain(&registrations);
        if registrations.is_empty() {
            if updates.changed().await.is_err() {
                break;
            }
            continue;
        }

        let workspace = Arc::clone(&workspace);
        let observations = tokio::task::spawn_blocking(move || {
            let directory = open_absolute_dir(&workspace);
            registrations
                .into_values()
                .map(|watch| {
                    let state = directory.as_ref().ok().and_then(|dir| {
                        let path = watch.registration.trigger.workspace_file()?;
                        snapshot(dir.try_clone().ok()?, path).ok()
                    });
                    (watch, state)
                })
                .collect::<Vec<_>>()
        })
        .await;
        if let Ok(observations) = observations {
            let events = observations
                .into_iter()
                .filter_map(|(watch, state)| baselines.observe(watch, state))
                .collect::<Vec<_>>();
            if !events.is_empty() {
                // Let the Agent Daemon admit or skip this batch before sampling again.
                let (observed, done) = oneshot::channel();
                if turns
                    .send(AgentCommand::ScheduledEvents { events, observed })
                    .is_err()
                {
                    break;
                }
                wake.wake();
                if done.await.is_err() {
                    break;
                }
            }
        }

        tokio::select! {
            changed = updates.changed() => if changed.is_err() { break; },
            () = tokio::time::sleep(SAMPLE_INTERVAL) => {},
        }
    }
}

#[derive(Default)]
struct Baselines(HashMap<Uuid, State>);

impl Baselines {
    fn retain(&mut self, registrations: &Registrations) {
        // Key baselines by task so pruning does not need a separate revision index.
        self.0.retain(|task, state| {
            registrations
                .get(task)
                .is_some_and(|watch| watch.registration.revision == state.revision)
        });
    }

    fn observe(&mut self, watch: Watch, snapshot: Option<Snapshot>) -> Option<Event> {
        let Watch {
            registration,
            initial,
        } = watch;
        let before = self.0.insert(
            registration.task,
            State {
                revision: registration.revision,
                snapshot: snapshot.clone(),
            },
        );
        let before = match before {
            Some(before) if before.revision == registration.revision => before.snapshot,
            _ => initial,
        };
        let change = match (before?, snapshot?) {
            (Snapshot::Missing, Snapshot::File(_)) => FileChange::Created,
            (Snapshot::File(_), Snapshot::Missing) => FileChange::Removed,
            (Snapshot::File(before), Snapshot::File(after)) if before != after => {
                FileChange::Modified
            }
            _ => return None,
        };
        let path = registration.trigger.workspace_file()?;
        Some(Event {
            data: EventData::FileChange {
                path: path.to_owned(),
                change,
            },
            registration,
        })
    }
}

struct State {
    revision: Uuid,
    snapshot: Option<Snapshot>,
}

#[derive(Clone)]
enum Snapshot {
    Missing,
    File(Stamp),
}

#[derive(Clone, PartialEq, Eq)]
struct Stamp {
    modified: SystemTime,
    size: u64,
    #[cfg(windows)]
    created: Option<SystemTime>,
    #[cfg(unix)]
    identity: UnixStamp,
}

#[cfg(unix)]
#[derive(Clone, PartialEq, Eq)]
struct UnixStamp {
    device: u64,
    inode: u64,
    changed_at: (i64, i64),
}

impl Stamp {
    fn read(metadata: &Metadata) -> io::Result<Self> {
        #[cfg(unix)]
        use cap_std::fs::MetadataExt;

        Ok(Self {
            modified: metadata.modified()?,
            size: metadata.len(),
            #[cfg(windows)]
            created: metadata.created().ok(),
            #[cfg(unix)]
            identity: UnixStamp {
                device: metadata.dev(),
                inode: metadata.ino(),
                changed_at: (metadata.ctime(), metadata.ctime_nsec()),
            },
        })
    }
}

fn snapshot(directory: Dir, path: &str) -> io::Result<Snapshot> {
    workspace_path::validate(path)
        .map_err(|reason| io::Error::new(io::ErrorKind::InvalidInput, reason))?;
    let result = workspace_path::open_parent(directory, path)
        .and_then(|(directory, name)| directory.symlink_metadata(name));
    match result {
        Ok(metadata) if metadata.is_file() => Ok(Snapshot::File(Stamp::read(&metadata)?)),
        Ok(_) => Err(io::ErrorKind::InvalidInput.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Snapshot::Missing),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::sync::Mutex;

    use super::*;

    struct ValidationBarrier {
        workspace: PathBuf,
        entered: oneshot::Sender<()>,
        release: oneshot::Receiver<()>,
    }

    // A stalled test must release the barrier well before the validation timeout.
    const BARRIER_TIMEOUT: Duration = Duration::from_millis(1500);
    static BARRIER: Mutex<Option<ValidationBarrier>> = Mutex::new(None);

    /// Pause the next validation for the test's workspace before it acquires the permit.
    pub(crate) fn pause_validation(
        workspace: PathBuf,
    ) -> (oneshot::Receiver<()>, oneshot::Sender<()>) {
        let (entered, reached) = oneshot::channel();
        let (resume, release) = oneshot::channel();
        *BARRIER.lock().expect("validation barrier lock poisoned") = Some(ValidationBarrier {
            workspace,
            entered,
            release,
        });
        (reached, resume)
    }

    pub(super) async fn wait_at_validation_barrier(workspace: &Path) {
        let barrier = {
            let mut active = BARRIER.lock().expect("validation barrier lock poisoned");
            if active
                .as_ref()
                .is_some_and(|barrier| barrier.workspace == workspace)
            {
                active.take()
            } else {
                None
            }
        };
        if let Some(barrier) = barrier {
            let _ = barrier.entered.send(());
            let _ = tokio::time::timeout(BARRIER_TIMEOUT, barrier.release).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::store::scheduled_tasks::events::EventTrigger;

    fn registration(path: &str) -> Registration {
        Registration {
            bot: Uuid::new_v4(),
            task: Uuid::new_v4(),
            revision: Uuid::new_v4(),
            trigger: EventTrigger::FileChange {
                path: path.to_owned(),
            },
        }
    }

    #[test]
    fn samples_report_create_replace_and_remove_once() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let path = "nested/watched.txt";
        let mut baselines = Baselines::default();
        let watch = Watch {
            registration: registration(path),
            initial: None,
        };
        let mut observe = || {
            let state = snapshot(open_absolute_dir(&workspace).unwrap(), path).unwrap();
            baselines.observe(watch.clone(), Some(state)).map(|event| {
                let EventData::FileChange {
                    path: observed,
                    change,
                } = event.data
                else {
                    panic!("expected a file-change event");
                };
                assert_eq!(observed, path);
                change
            })
        };
        assert_eq!(observe(), None);
        fs::create_dir(workspace.join("nested")).unwrap();
        fs::write(workspace.join(path), b"original").unwrap();
        assert_eq!(observe(), Some(FileChange::Created));
        fs::write(workspace.join("replacement"), b"replacement").unwrap();
        fs::rename(workspace.join("replacement"), workspace.join(path)).unwrap();
        assert_eq!(observe(), Some(FileChange::Modified));
        assert_eq!(observe(), None);
        fs::remove_file(workspace.join(path)).unwrap();
        assert_eq!(observe(), Some(FileChange::Removed));
        assert_eq!(observe(), None);
    }

    #[test]
    fn rearming_and_unsafe_samples_require_a_fresh_baseline() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let path = "watched.txt";
        let sample = || snapshot(open_absolute_dir(&workspace).unwrap(), path).unwrap();
        let mut baselines = Baselines::default();
        let mut watch = Watch {
            registration: registration(path),
            initial: None,
        };
        assert!(baselines.observe(watch.clone(), Some(sample())).is_none());
        fs::write(workspace.join(path), b"created while disabled").unwrap();
        watch.registration.revision = Uuid::new_v4();
        baselines.retain(&HashMap::from([(watch.registration.task, watch.clone())]));
        assert!(baselines.observe(watch.clone(), Some(sample())).is_none());
        assert!(baselines.observe(watch.clone(), None).is_none());
        assert!(baselines.observe(watch, Some(sample())).is_none());
    }

    #[tokio::test]
    async fn the_configured_baseline_catches_changes_before_the_first_watcher_sample() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let (turns, mut pending) = mpsc::unbounded_channel();
        let watches = Watches::new(Some(workspace.clone()), turns, Wake::default());
        let path = "created.txt";
        let registration = registration(path);
        let initial = validate(Some(workspace.clone()), path.to_owned())
            .await
            .unwrap();
        fs::write(workspace.join(path), b"new").unwrap();
        watches.set(registration.task, Some(registration.clone()), Some(initial));
        let command = tokio::time::timeout(Duration::from_secs(5), pending.recv())
            .await
            .unwrap();
        let Some(AgentCommand::ScheduledEvents { events, observed }) = command else {
            panic!("the watcher should route a Scheduled Task event");
        };
        let [event] = events.as_slice() else {
            panic!("one file change should emit one event");
        };
        assert_eq!(event.registration, registration);
        let EventData::FileChange {
            path: observed_path,
            change,
        } = &event.data
        else {
            panic!("expected a file-change event");
        };
        assert_eq!(observed_path, path);
        assert_eq!(*change, FileChange::Created);
        observed.send(()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn samples_refuse_symlinks_and_non_files() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        fs::write(outside.path().join("private.txt"), b"private").unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("private.txt"),
            workspace.join("file-link"),
        )
        .unwrap();
        std::os::unix::fs::symlink(outside.path(), workspace.join("directory-link")).unwrap();
        fs::create_dir(workspace.join("directory")).unwrap();
        for path in [
            "file-link",
            "directory-link/private.txt",
            "directory",
            "../private.txt",
        ] {
            assert!(snapshot(open_absolute_dir(&workspace).unwrap(), path).is_err());
        }
        let moved = workspace.with_extension("moved");
        fs::rename(&workspace, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &workspace).unwrap();
        assert!(open_absolute_dir(&workspace).is_err());
        assert!(open_absolute_dir(&workspace.join("directory")).is_err());
        fs::remove_file(&workspace).unwrap();
        fs::rename(moved, &workspace).unwrap();
    }
}
