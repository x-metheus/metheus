use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, Read};
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::Utc;
use metheus_private_fs::create_private_dir_all;
use metheus_protocol::diagnostics::{DiagnosticError, DiagnosticPanic};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::LookupSpan;

use crate::validation::{self, ERROR_LIMIT, INVALID};

const LAST_PANIC_FILE: &str = "last-panic.json";
const MAX_PANIC_BYTES: u64 = 4096;

/// Process-local errors and the optional on-disk last panic record.
#[derive(Clone, Debug, Default)]
pub struct Diagnostics {
    errors: Arc<Mutex<VecDeque<DiagnosticError>>>,
    panic_file: Option<PathBuf>,
}

impl Diagnostics {
    /// Use the process's data directory for `last-panic.json` when it is available.
    pub fn new(directory: Option<&Path>) -> Self {
        Self {
            panic_file: directory.map(|directory| directory.join(LAST_PANIC_FILE)),
            ..Self::default()
        }
    }

    /// Install the safe process panic hook with persistence for this build version.
    ///
    /// # Panics
    ///
    /// Panics if the calling thread is already panicking.
    pub fn install_panic_hook(&self, version: &str) {
        let file = self.panic_file.clone();
        let version = validation::diagnostic_version(version).to_owned();
        crate::set_panic_hook(move |panic| {
            if let Some(file) = &file {
                let _ = write_panic(file, &version, panic);
            }
        });
    }

    /// Record ERROR events in this process, independently of the log output filters.
    pub fn error_layer<S>(&self) -> impl Layer<S> + use<S>
    where
        S: Subscriber + for<'span> LookupSpan<'span>,
    {
        RecentErrors(Arc::clone(&self.errors)).with_filter(LevelFilter::ERROR)
    }

    /// Return up to 50 events in capture order, oldest first.
    ///
    /// # Panics
    ///
    /// Panics if the recent error buffer is poisoned.
    pub fn recent_errors(&self) -> Vec<DiagnosticError> {
        self.errors
            .lock()
            .expect("recent error buffer poisoned")
            .iter()
            .cloned()
            .collect()
    }

    /// Read the latest validated panic, if a usable record exists.
    pub fn last_panic(&self) -> Option<DiagnosticPanic> {
        let path = self.panic_file.as_deref()?;
        if !fs::symlink_metadata(path.parent()?).ok()?.is_dir() {
            return None;
        }
        let metadata = fs::symlink_metadata(path).ok()?;
        if !metadata.is_file() || metadata.len() > MAX_PANIC_BYTES {
            return None;
        }
        let mut bytes = Vec::new();
        File::open(path)
            .ok()?
            .take(MAX_PANIC_BYTES + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() as u64 > MAX_PANIC_BYTES {
            return None;
        }
        validation::validate_panic(serde_json::from_slice(&bytes).ok()?)
    }
}

fn write_panic(path: &Path, version: &str, panic: &PanicHookInfo<'_>) -> io::Result<()> {
    let location = panic.location().map_or_else(
        || "redacted".into(),
        |location| validation::panic_location(&format!("{}:{}", location.file(), location.line())),
    );
    let record = DiagnosticPanic {
        timestamp: validation::utc_timestamp(Utc::now()),
        version: version.into(),
        location,
    };
    let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    create_private_dir_all(directory)?;
    if !fs::symlink_metadata(directory)?.is_dir() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut staged = tempfile::NamedTempFile::new_in(directory)?;
    serde_json::to_writer(&mut staged, &record)?;
    staged.persist(path)?;
    Ok(())
}

struct RecentErrors(Arc<Mutex<VecDeque<DiagnosticError>>>);

impl<S: Subscriber> Layer<S> for RecentErrors {
    fn on_event(&self, event: &Event<'_>, _: Context<'_, S>) {
        let mut code = ErrorCode(INVALID.into());
        event.record(&mut code);
        let target = validation::target(event.metadata().target()).into();
        let mut errors = self.0.lock().expect("recent error buffer poisoned");
        if errors.len() == ERROR_LIMIT {
            errors.pop_front();
        }
        errors.push_back(DiagnosticError {
            error_code: code.0,
            target,
            timestamp: validation::utc_timestamp(Utc::now()),
        });
    }
}

struct ErrorCode(String);

impl Visit for ErrorCode {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "error_code" {
            self.0 = validation::error_code(value).into();
        }
    }

    fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}
}
