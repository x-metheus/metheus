//! Shared filesystem and shell tools for the Agent Daemon host and Target Device.
//!
//! Filesystem operations perform blocking I/O. Each caller supplies its own access
//! policy and selects the [`Seen`] scope for the call.

mod edit;
mod file;
mod read;
mod shell;
mod write;

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub use metheus_credential_redaction::Scrubber;
use sha2::{Digest, Sha256};

pub use edit::{EditArgs, EditResult, Replacement};
pub use read::{
    Image, ImageMime, MAX_IMAGE_BYTES, MAX_TEXT_BYTES, MAX_TEXT_LINES, Newlines, ReadArgs,
    ReadContent, ReadResult, TextExcerpt,
};
pub use shell::{
    Shell, ShellArgs, ShellError, ShellExit, ShellOutputLimit, ShellRun, ShellSpill, ShellStream,
    ShellTruncation,
};
pub use write::{FileChange, WriteArgs};

/// Maximum size of a source text file for Read and Edit.
pub const MAX_TEXT_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Operation to authorize for a requested path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operation {
    /// Read text or an image.
    Read,
    /// Apply replacements to existing text.
    Edit,
    /// Create a file or overwrite previously observed content.
    Write,
}

/// Point at which the caller revalidates access to a target.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AccessPoint {
    /// Before reading the file, including the baseline for an edit.
    BeforeRead,
    /// After reading, before using or returning the bytes.
    AfterRead,
    /// Before staging a write or creating missing parent directories.
    BeforeStaging,
    /// Immediately before checking the baseline and publishing the staged file.
    BeforePublish,
}

/// The approved canonical path and, for overlays, its backing file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Target {
    canonical: PathBuf,
    backing: Option<PathBuf>,
}

impl Target {
    /// Uses the canonical path for both scope identity and filesystem I/O.
    #[must_use]
    pub fn new(canonical: PathBuf) -> Self {
        Self {
            canonical,
            backing: None,
        }
    }

    /// Uses an overlay's canonical backing path for I/O, keeping the logical
    /// path as the key in the caller's fork of [`Seen`].
    #[must_use]
    pub fn overlay(canonical: PathBuf, backing: PathBuf) -> Self {
        Self {
            canonical,
            backing: Some(backing),
        }
    }

    /// Absolute canonical identity in the caller's workspace.
    #[must_use]
    pub fn canonical(&self) -> &Path {
        &self.canonical
    }

    /// Absolute path used for I/O. For a new file the tail may be missing.
    #[must_use]
    pub fn backing(&self) -> &Path {
        self.backing.as_deref().unwrap_or(&self.canonical)
    }
}

/// Caller-owned confinement and authorization for filesystem operations.
pub trait Access {
    /// Resolves and checks the requested path for this operation. For new
    /// files, canonicalize the existing prefix and append the missing tail.
    /// Both paths in the returned target must be absolute, with no unresolved
    /// aliases or parent traversal.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when resolution or authorization fails.
    fn resolve(&self, requested: &Path, operation: Operation) -> io::Result<Target>;

    /// Checks that the approved target and approval are still current. The
    /// caller can re-resolve the original request here and check its approval
    /// revision or cancellation state. The publication check runs while the
    /// target's commit is serialized, so it must return without waiting for
    /// another local-tool mutation.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if access has changed or the target no longer
    /// resolves to the approved location.
    fn recheck(
        &self,
        requested: &Path,
        operation: Operation,
        target: &Target,
        point: AccessPoint,
    ) -> io::Result<()>;
}

/// SHA-256 of the entire file as stored on disk, including any UTF-8 BOM.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ContentHash([u8; 32]);

impl ContentHash {
    /// Returns the raw digest bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(formatter, "{byte:02x}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Fingerprint {
    hash: ContentHash,
    bytes: u64,
}

impl Fingerprint {
    fn of(bytes: &[u8]) -> Self {
        Self {
            hash: ContentHash(Sha256::digest(bytes).into()),
            bytes: bytes.len() as u64,
        }
    }
}

/// Last observed file contents for one caller-owned scope.
///
/// Create a fresh instance for each desktop peer session and canonical root,
/// or for each calling Agent on the host. Clones share observations.
#[derive(Clone, Debug, Default)]
pub struct Seen(Arc<Mutex<HashMap<PathBuf, Fingerprint>>>);

impl Seen {
    /// Copies current observations into an independent scope, for example
    /// when previewing changes in an overlay.
    #[must_use]
    pub fn fork(&self) -> Self {
        Self(Arc::new(Mutex::new(self.files().clone())))
    }

    /// Returns the last observed text hash for a canonical path in this scope.
    #[must_use]
    pub fn hash(&self, canonical: &Path) -> Option<ContentHash> {
        self.fingerprint(canonical).map(|entry| entry.hash)
    }

    fn fingerprint(&self, canonical: &Path) -> Option<Fingerprint> {
        self.files().get(canonical).copied()
    }

    fn record(&self, canonical: &Path, fingerprint: Fingerprint) {
        self.files().insert(canonical.to_owned(), fingerprint);
    }

    fn files(&self) -> std::sync::MutexGuard<'_, HashMap<PathBuf, Fingerprint>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// A refusal or filesystem failure with a machine-readable reason.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The caller's access policy denied the operation or could not resolve it.
    #[error("access check failed: {0}")]
    Access(#[source] io::Error),
    /// The caller supplied a target that cannot identify a canonical file.
    #[error("target must be an absolute file path with no parent traversal")]
    InvalidTarget,
    /// The target is a directory, alias, or other non-regular file.
    #[error("target is not a regular file")]
    NotRegularFile,
    /// Read ranges start at line 1 and must request at least one line.
    #[error("offset and limit must be positive")]
    InvalidRange,
    /// The content exceeds the operation's input bound.
    #[error("file exceeds the {max_bytes}-byte limit")]
    TooLarge {
        /// Maximum accepted input size in bytes.
        max_bytes: u64,
    },
    /// The file is neither UTF-8 text nor a supported image.
    #[error("file is not UTF-8 text")]
    NotText,
    /// Edit requires one or more replacements.
    #[error("provide at least one replacement")]
    EmptyEdits,
    /// A replacement requires nonempty old text distinct from its new text.
    #[error("replacement {index} must specify nonempty old text and different new text")]
    InvalidReplacement {
        /// One-based index in the edit batch.
        index: usize,
    },
    /// The selected replacement did not match the current text.
    #[error("old text for replacement {index} was not found; read the file for current text")]
    NoMatch {
        /// One-based index in the edit batch.
        index: usize,
    },
    /// A replacement meant for a single occurrence matched multiple places.
    #[error(
        "old text for replacement {index} matches multiple places, starting at lines {first_line} and {second_line}"
    )]
    AmbiguousMatch {
        /// One-based index in the edit batch.
        index: usize,
        /// First matching line in the text as earlier replacements left it.
        first_line: usize,
        /// Second matching line in the text as earlier replacements left it.
        second_line: usize,
    },
    /// The complete edit batch leaves the file unchanged.
    #[error("the replacements leave the file unchanged")]
    UnchangedEdit,
    /// Write found an existing file without a baseline in this scope.
    #[error("file already exists; read it before overwriting it")]
    UnseenFile,
    /// A write baseline no longer matches the file on disk.
    #[error("file changed since the baseline was taken; read it and retry")]
    Conflict,
    /// An I/O operation failed after the caller authorized access.
    #[error("file operation failed: {0}")]
    Io(#[from] io::Error),
}

/// Read, Edit, and Write bound to one access policy and observation scope.
pub struct FileTools<'a> {
    access: &'a dyn Access,
    seen: &'a Seen,
    scrubber: Option<&'a Scrubber>,
}

impl fmt::Debug for FileTools<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("FileTools").finish_non_exhaustive()
    }
}

impl<'a> FileTools<'a> {
    /// Uses the caller's access policy and scope for each operation.
    #[must_use]
    pub fn new(access: &'a dyn Access, seen: &'a Seen) -> Self {
        Self {
            access,
            seen,
            scrubber: None,
        }
    }

    /// Scrubs text excerpts before clipping individual lines or the output.
    /// Hashes continue to identify the exact bytes stored on disk.
    #[must_use]
    pub fn with_scrubber(mut self, scrubber: &'a Scrubber) -> Self {
        self.scrubber = Some(scrubber);
        self
    }

    fn resolve(&self, requested: &Path, operation: Operation) -> Result<Target, Error> {
        let target = self
            .access
            .resolve(requested, operation)
            .map_err(Error::Access)?;
        file::validate(target.canonical())?;
        file::validate(target.backing())?;
        Ok(target)
    }

    fn check(
        &self,
        requested: &Path,
        operation: Operation,
        target: &Target,
        point: AccessPoint,
    ) -> Result<(), Error> {
        self.access
            .recheck(requested, operation, target, point)
            .map_err(Error::Access)
    }
}
