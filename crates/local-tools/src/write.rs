use std::hash::{BuildHasher as _, BuildHasherDefault, DefaultHasher};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::file::Location;
use crate::{AccessPoint, ContentHash, Error, FileTools, Fingerprint, Operation, Target};

/// Arguments for creating or replacing a local text file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WriteArgs {
    /// File path as supplied to the caller's access policy.
    pub path: PathBuf,
    /// Exact UTF-8 text to write, including any BOM or CRLF sequences supplied.
    pub content: String,
}

/// Canonical identity and whole-file hashes surrounding a committed change.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct FileChange {
    /// Canonical workspace path.
    pub path: PathBuf,
    /// Hash of the prior file, if one existed.
    pub before: Option<ContentHash>,
    /// Hash of the bytes written.
    pub after: ContentHash,
}

// Serialize same-target checks and commits in this process, even across Seen
// scopes. Stage outside these locks so unrelated preparation can run in parallel.
static PUBLISH_LOCKS: [Mutex<()>; 64] = [const { Mutex::new(()) }; 64];

impl FileTools<'_> {
    /// Creates a new file or atomically replaces an existing file that matches
    /// the entire contents last observed in this scope. Content is written
    /// verbatim. New files are installed without replacing an existing entry.
    ///
    /// # Errors
    ///
    /// Returns an error for denied access, a changed or unseen existing file,
    /// or an I/O failure. The filesystem must support a hard link for a new
    /// file. Conflicting changes observed before the final rename are kept.
    pub fn write(&self, args: WriteArgs) -> Result<FileChange, Error> {
        let target = self.resolve(&args.path, Operation::Write)?;
        let expected = self.seen.fingerprint(target.canonical());
        self.check(
            &args.path,
            Operation::Write,
            &target,
            AccessPoint::BeforeStaging,
        )?;
        let location = if expected.is_none() {
            Location::create_parent(target.backing())?
        } else {
            match Location::open(target.backing()) {
                Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Err(Error::Conflict);
                }
                result => result?,
            }
        };
        self.publish(
            &args.path,
            Operation::Write,
            &target,
            &location,
            args.content.as_bytes(),
            expected,
        )
    }

    pub(super) fn publish(
        &self,
        requested: &Path,
        operation: Operation,
        target: &Target,
        location: &Location<'_>,
        bytes: &[u8],
        expected: Option<Fingerprint>,
    ) -> Result<FileChange, Error> {
        let after = Fingerprint::of(bytes);
        let staged = location.stage(bytes)?;
        let hash = BuildHasherDefault::<DefaultHasher>::default().hash_one(target.backing());
        let index = hash as usize % PUBLISH_LOCKS.len();
        let _guard = PUBLISH_LOCKS[index]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.check(requested, operation, target, AccessPoint::BeforePublish)?;
        staged.publish(location, expected)?;
        self.seen.record(target.canonical(), after);
        Ok(FileChange {
            path: target.canonical().to_owned(),
            before: expected.map(|entry| entry.hash),
            after: after.hash,
        })
    }
}
