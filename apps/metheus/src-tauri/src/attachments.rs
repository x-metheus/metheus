use std::io::Write;

use metheus_protocol::ShellProblem::{ShellDownloadSaveFailed, ShellFilenameInvalid};

use crate::shell_error::ShellError;
use std::path::{Path, PathBuf};

pub fn write_attachment(
    directory: &Path,
    filename: &str,
    bytes: &[u8],
) -> Result<PathBuf, ShellError> {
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
    let mut target = directory.join(filename);
    for suffix in 1.. {
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&target) {
            Ok(mut file) => {
                if let Err(error) = file.write_all(bytes) {
                    drop(file);
                    let _ = std::fs::remove_file(&target);
                    return Err(ShellError::new(
                        ShellDownloadSaveFailed,
                        "Could not save the download",
                    )
                    .detail(error));
                }
                return Ok(target);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                target = directory.join(format!("{suffix}-{filename}"))
            }
            Err(error) => {
                return Err(
                    ShellError::new(ShellDownloadSaveFailed, "Could not save the download")
                        .detail(error),
                )
            }
        }
    }
    unreachable!()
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
