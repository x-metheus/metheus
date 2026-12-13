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
    sync::{Arc, Condvar, Mutex, mpsc},
    time::Duration,
};
use tempfile::{NamedTempFile, TempDir};
use uuid::Uuid;

const MAX_DOWNLOAD: u64 = 1024 * 1024;

struct Ticket {
    frame: String,
    url: String,
    receipt: Option<mpsc::Sender<String>>,
    guid: Option<Uuid>,
}

#[derive(Default)]
pub(super) struct Pending {
    ticket: Mutex<Option<Ticket>>,
    started: Condvar,
}

impl Pending {
    pub fn expect(&self, frame: String, url: String) -> mpsc::Receiver<String> {
        let (receipt, rx) = mpsc::channel();
        *self.ticket.lock().expect("download ticket") = Some(Ticket {
            frame,
            url,
            receipt: Some(receipt),
            guid: None,
        });
        rx
    }

    pub fn cancel(&self) -> Option<Uuid> {
        // The download manager may still be assigning its GUID after the
        // renderer acknowledged stopLoading. Revoke publication first.
        let mut guard = self.ticket.lock().expect("download ticket");
        guard.as_mut()?.receipt = None;
        let (mut guard, _) = self
            .started
            .wait_timeout_while(guard, Duration::from_millis(200), |slot| {
                slot.as_ref().is_some_and(|t| t.guid.is_none())
            })
            .expect("download ticket");
        guard.take()?.guid
    }

    pub fn waiting(&self) -> bool {
        self.ticket.lock().expect("download ticket").is_some()
    }
}

pub(super) struct Downloads {
    bot: Uuid,
    directory: File,
    pub staging: TempDir,
    pub pending: Arc<Pending>,
    active: HashMap<Uuid, (String, bool)>,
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

    // Return the GUID to cancel when Chromium announces an oversized file.
    pub fn event(&mut self, method: &str, params: &Value) -> Option<Uuid> {
        let guid = field(params, "guid").ok()?.parse::<Uuid>().ok()?;
        if method == "Browser.downloadWillBegin" {
            let automated = self
                .pending
                .ticket
                .lock()
                .expect("download ticket")
                .as_mut()
                .is_some_and(|ticket| {
                    if ticket.guid.is_none()
                        && params["frameId"] == ticket.frame
                        && params["url"] == ticket.url
                    {
                        ticket.guid = Some(guid);
                        self.pending.started.notify_one();
                        return true;
                    }
                    false
                });
            let name = field(params, "suggestedFilename").unwrap_or("download");
            self.active.insert(guid, (sanitize(name), automated));
            return None;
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
        let receipt = self
            .pending
            .ticket
            .lock()
            .expect("download ticket")
            .take_if(|t| t.guid == Some(guid))
            .and_then(|ticket| ticket.receipt);
        if let Some((name, automated)) = &active
            && (!automated || receipt.is_some())
            && params["state"] == "completed"
            && !oversized
            && let Ok(path) = self.publish(&source, name, guid)
            && let Some(receipt) = receipt
        {
            let _ = receipt.send(path);
        }
        let _ = fs::remove_file(source);
        (oversized && active.is_some() && params["state"] == "inProgress").then_some(guid)
    }

    fn publish(&self, source: &Path, name: &str, guid: Uuid) -> Result<String> {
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
