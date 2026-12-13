//! Chromium writes GUIDs in private staging. Only completed, bounded files
//! become visible in the Workspace, including while Takeover owns the UI.
use super::{Result, Value, field};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};
use tempfile::{NamedTempFile, TempDir};
use uuid::Uuid;

const MAX_DOWNLOAD: u64 = 1024 * 1024;

struct Ticket {
    cancelled: Arc<AtomicBool>,
    receipt: Option<mpsc::Sender<String>>,
    guid: Option<Uuid>,
}

#[derive(Default)]
pub(super) struct Pending {
    // Chromium reports the final URL after redirects. The initiating frame is
    // stable, and a cancelled ticket must survive until a terminal GUID event.
    tickets: Mutex<HashMap<String, Ticket>>,
}

impl Pending {
    pub fn expect(
        &self,
        frame: String,
        cancelled: Arc<AtomicBool>,
    ) -> Result<mpsc::Receiver<String>> {
        let mut tickets = self.tickets.lock().expect("download tickets");
        if tickets.contains_key(&frame) {
            return Err("previous download has not settled".into());
        }
        let (receipt, rx) = mpsc::channel();
        tickets.insert(
            frame,
            Ticket {
                cancelled,
                receipt: Some(receipt),
                guid: None,
            },
        );
        Ok(rx)
    }

    // Only one worker can dispatch an action. Other entries are revoked
    // downloads still awaiting Chromium's first or last event.
    pub fn cancel(&self) -> Option<Cancellation> {
        let mut tickets = self.tickets.lock().expect("download tickets");
        let ticket = tickets.values_mut().find(|t| t.receipt.is_some())?;
        ticket.receipt = None;
        Some(Cancellation { guid: ticket.guid })
    }
}

pub(super) struct Cancellation {
    pub guid: Option<Uuid>,
}

pub(super) struct Downloads {
    bot: Uuid,
    directory: File,
    pub staging: TempDir,
    pub pending: Arc<Pending>,
    active: HashMap<Uuid, (String, Option<String>)>,
}

impl Downloads {
    pub fn new(bot: Uuid, profile: &Path, directory: File) -> Result<Self> {
        Ok(Self {
            bot,
            directory,
            staging: tempfile::tempdir_in(profile)?,
            pending: Arc::default(),
            active: HashMap::new(),
        })
    }

    // Cancel oversized files and late arrivals even while the worker is idle.
    pub fn event(&mut self, method: &str, params: &Value) -> Option<Uuid> {
        let guid = field(params, "guid").ok()?.parse::<Uuid>().ok()?;
        if method == "Browser.downloadWillBegin" {
            let Ok(frame) = field(params, "frameId") else {
                return Some(guid);
            };
            let mut tickets = self.pending.tickets.lock().expect("download tickets");
            let mut cancel = false;
            let owner = if let Some(ticket) = tickets.get_mut(frame) {
                if ticket.guid.is_some() {
                    return Some(guid);
                }
                ticket.guid = Some(guid);
                cancel = ticket.receipt.is_none() || ticket.cancelled.load(Ordering::Acquire);
                Some(frame.to_owned())
            } else {
                None
            };
            let name = field(params, "suggestedFilename").unwrap_or("download");
            self.active.insert(guid, (sanitize(name), owner));
            return cancel.then_some(guid);
        }
        let oversized = ["totalBytes", "receivedBytes"].iter().any(|k| {
            params[*k]
                .as_f64()
                .is_some_and(|size| size > MAX_DOWNLOAD as f64)
        });
        if params["state"] == "inProgress" && !oversized {
            return None;
        }
        let source = self.staging.path().join(guid.to_string());
        let active = self.active.remove(&guid);
        // Leave the ticket revocable while copying the file. No filesystem I/O
        // may hold the ticket lock or delay cancellation of a different frame.
        let staged = if active.is_some() && params["state"] == "completed" && !oversized {
            self.stage(&source).ok()
        } else {
            None
        };
        let ticket = active.as_ref().and_then(|(_, frame)| {
            let frame = frame.as_ref()?;
            self.pending
                .tickets
                .lock()
                .expect("download tickets")
                .remove(frame)
        });
        let receipt = ticket
            .filter(|t| !t.cancelled.load(Ordering::Acquire))
            .and_then(|t| t.receipt);
        if let Some((name, owner)) = &active
            && (owner.is_none() || receipt.is_some())
            && let Some(temp) = staged
            && let Ok(path) = self.publish(temp, name, guid)
            && let Some(receipt) = receipt
        {
            let _ = receipt.send(path);
        }
        let _ = fs::remove_file(source);
        (oversized && active.is_some() && params["state"] == "inProgress").then_some(guid)
    }

    fn stage(&self, source: &Path) -> Result<NamedTempFile> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
            .open(source)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.nlink() != 1 || meta.len() > MAX_DOWNLOAD {
            return Err("invalid download".into());
        }
        // Pin the directory prepared at launch even if a Workspace path is replaced.
        let dir = PathBuf::from(format!("/proc/self/fd/{}", self.directory.as_raw_fd()));
        let mut temp = NamedTempFile::new_in(&dir)?;
        if io::copy(&mut file.take(MAX_DOWNLOAD + 1), &mut temp)? != meta.len() {
            return Err("download changed".into());
        }
        Ok(temp)
    }

    fn publish(&self, temp: NamedTempFile, name: &str, guid: Uuid) -> Result<String> {
        let dir = temp
            .path()
            .parent()
            .ok_or("missing staging directory")?
            .to_path_buf();
        let published = match temp.persist_noclobber(dir.join(name)) {
            Ok(_) => name.to_owned(),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {
                let unique = format!("{guid}-{name}");
                e.file.persist_noclobber(dir.join(&unique))?;
                unique
            }
            Err(e) => return Err(e.into()),
        };
        Ok(format!("Downloads/{}/{published}", self.bot))
    }
}

#[test]
fn cancelled_guid_cannot_publish_even_if_chromium_reports_completion() {
    use serde_json::json;
    let profile = tempfile::tempdir().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let mut downloads = Downloads::new(
        Uuid::new_v4(),
        profile.path(),
        File::open(directory.path()).unwrap(),
    )
    .unwrap();
    let receipt = downloads
        .pending
        .expect("tab".into(), Arc::default())
        .unwrap();
    assert!(downloads.pending.cancel().unwrap().guid.is_none());
    assert!(
        downloads
            .pending
            .expect("tab".into(), Arc::default())
            .is_err()
    );
    let guid = Uuid::new_v4();
    let begin = json!({"frameId":"tab", "guid":guid, "url":"https://example.org/redirected", "suggestedFilename":"late.csv"});
    assert_eq!(
        downloads.event("Browser.downloadWillBegin", &begin),
        Some(guid)
    );
    let source = downloads.staging.path().join(guid.to_string());
    fs::write(&source, "a,b").unwrap();
    downloads.event(
        "Browser.downloadProgress",
        &json!({"guid":guid, "state":"completed"}),
    );
    assert!(!source.exists());
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 0);
    assert!(receipt.recv().is_err());
    assert!(
        downloads
            .pending
            .expect("tab".into(), Arc::default())
            .is_ok()
    );
}

fn sanitize(name: &str) -> String {
    let safe: String = name
        .trim_start_matches('.')
        .chars()
        .take(180)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if safe.is_empty() {
        "download".into()
    } else {
        safe
    }
}
