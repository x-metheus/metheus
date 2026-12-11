use std::{fmt, io};

/// A failed publication whose staging file could not be removed.
#[derive(Debug)]
pub(super) struct StagingCleanupError {
    name: String,
    publication: io::Error,
    cleanup: io::Error,
}

impl StagingCleanupError {
    pub(super) fn from_io_error(error: &io::Error) -> Option<&Self> {
        error.get_ref()?.downcast_ref()
    }

    pub(super) fn log(&self, error_code: &str, remedy: &str) {
        tracing::error!(
            error_code,
            staging_file = self.name,
            publication_error = ?self.publication.kind(),
            cleanup_error = ?self.cleanup.kind(),
            remedy,
            "Vault key publication failed and a private staging file may remain"
        );
    }
}

impl fmt::Display for StagingCleanupError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            output,
            "A private Vault key staging file may remain. In the original destination directory, remove only {} without opening it before retrying.",
            self.name
        )
    }
}

impl std::error::Error for StagingCleanupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cleanup)
    }
}

pub(super) fn finish_publication(
    publication: io::Result<()>,
    staging_name: String,
    remove_staging: impl FnOnce(&str) -> io::Result<()>,
) -> io::Result<()> {
    let Err(publication) = publication else {
        return Ok(());
    };
    match remove_staging(&staging_name) {
        Ok(()) => Err(publication),
        Err(cleanup) => Err(io::Error::other(StagingCleanupError {
            name: staging_name,
            publication,
            cleanup,
        })),
    }
}
