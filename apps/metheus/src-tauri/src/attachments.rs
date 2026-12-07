use std::io::{self, Write};
use std::path::{Path, PathBuf};

use metheus_protocol::ShellProblem::{ShellDownloadSaveFailed, ShellFilenameInvalid};
use tempfile::NamedTempFile;

use crate::shell_error::ShellError;

pub(super) fn write_attachment(
    directory: &Path,
    filename: &str,
    bytes: &[u8],
) -> Result<PathBuf, ShellError> {
    let file = prepare_attachment(directory, filename, bytes)?;
    persist_attachment(file, directory, filename)
}

pub(super) fn prepare_attachment(
    directory: &Path,
    filename: &str,
    bytes: &[u8],
) -> Result<NamedTempFile, ShellError> {
    if filename.is_empty()
        || filename == "."
        || filename == ".."
        || filename.contains(['<', '>', ':', '"', '/', '\\', '|', '?', '*'])
        || filename.chars().any(char::is_control)
    {
        return Err(
            ShellError::new(ShellFilenameInvalid, "Invalid download filename").field("filename"),
        );
    }
    std::fs::create_dir_all(directory).map_err(|error| {
        ShellError::new(ShellDownloadSaveFailed, "Could not create Downloads").detail(error)
    })?;
    let mut file = NamedTempFile::new_in(directory).map_err(save_failed)?;
    file.write_all(bytes).map_err(save_failed)?;
    Ok(file)
}

pub(super) fn persist_attachment(
    mut file: NamedTempFile,
    directory: &Path,
    filename: &str,
) -> Result<PathBuf, ShellError> {
    let mut target = directory.join(filename);
    for suffix in 1_u64.. {
        match file.persist_noclobber(&target) {
            Ok(_) => return Ok(target),
            Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                file = error.file;
                target = directory.join(format!("{suffix}-{filename}"));
            }
            Err(error) => return Err(save_failed(error.error)),
        }
    }
    unreachable!("there are fewer download files than available collision suffixes")
}

fn save_failed(error: io::Error) -> ShellError {
    ShellError::new(ShellDownloadSaveFailed, "Could not save the download").detail(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_write_failure_keeps_the_os_error_in_output() {
        let fixture = tempfile::NamedTempFile::new().unwrap();
        let directory = fixture.path().join("Downloads");
        let error = std::fs::create_dir_all(&directory).unwrap_err();
        let failed = write_attachment(&directory, "report.txt", b"data").unwrap_err();

        assert_eq!(
            serde_json::to_value(failed).unwrap(),
            serde_json::json!({
                "code": "shell_download_save_failed",
                "message": "Could not create Downloads",
                "output": error.to_string(),
            })
        );
    }

    #[test]
    fn downloads_preserve_bytes_and_filenames_without_overwriting_collisions() {
        let directory = std::env::temp_dir().join(format!("metheus-attachment-test-{}", std::process::id())).join("Downloads");
        std::fs::create_dir_all(&directory).unwrap();
        let result = std::panic::catch_unwind(|| {
            let original = write_attachment(&directory, "report.txt", b"original").unwrap();
            let collision = write_attachment(&directory, "report.txt", b"second").unwrap();
            let next = write_attachment(&directory, "report.txt", b"third").unwrap();
            assert_eq!(original, directory.join("report.txt"));
            assert_eq!(collision, directory.join("1-report.txt"));
            assert_eq!(next, directory.join("2-report.txt"));
            assert_eq!(std::fs::read(original).unwrap(), b"original");
            assert_eq!(std::fs::read(collision).unwrap(), b"second");
            assert_eq!(std::fs::read(next).unwrap(), b"third");
            for filename in ["", ".", "..", "../secret", "a/b", "a\\b", "line\nbreak"] {
                assert!(write_attachment(&directory, filename, b"invalid").is_err());
            }
        });
        std::fs::remove_dir_all(directory.parent().unwrap()).unwrap();
        result.unwrap();
    }
}
