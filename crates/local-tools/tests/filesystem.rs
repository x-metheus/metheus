use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use metheus_local_tools::{
    Access, AccessPoint, EditArgs, Error, FileTools, ImageMime, MAX_IMAGE_BYTES, MAX_TEXT_BYTES,
    MAX_TEXT_FILE_BYTES, MAX_TEXT_LINES, Operation, ReadArgs, ReadContent, Replacement, Scrubber,
    Seen, Target, WriteArgs,
};
use tempfile::TempDir;

struct Workspace {
    root: PathBuf,
    overlay: Option<PathBuf>,
}

impl Workspace {
    fn new(temp: &TempDir) -> Self {
        Self {
            root: temp.path().canonicalize().unwrap(),
            overlay: None,
        }
    }
}

impl Access for Workspace {
    fn resolve(&self, requested: &Path, _operation: Operation) -> io::Result<Target> {
        if requested.as_os_str().is_empty()
            || !requested
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let canonical = self.root.join(requested);
        Ok(match &self.overlay {
            Some(overlay) => Target::overlay(canonical, overlay.join(requested)),
            None => Target::new(canonical),
        })
    }

    fn recheck(
        &self,
        requested: &Path,
        operation: Operation,
        target: &Target,
        _point: AccessPoint,
    ) -> io::Result<()> {
        if self.resolve(requested, operation)? != *target {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }
}

struct Checked<'a, F>(&'a Workspace, F);

impl<F: Fn(AccessPoint) -> io::Result<()>> Access for Checked<'_, F> {
    fn resolve(&self, requested: &Path, operation: Operation) -> io::Result<Target> {
        self.0.resolve(requested, operation)
    }

    fn recheck(
        &self,
        requested: &Path,
        operation: Operation,
        target: &Target,
        point: AccessPoint,
    ) -> io::Result<()> {
        self.0.recheck(requested, operation, target, point)?;
        self.1(point)
    }
}

fn read_args(path: &str) -> ReadArgs {
    ReadArgs {
        path: path.into(),
        offset: None,
        limit: None,
    }
}

fn write_args(path: &str, content: &str) -> WriteArgs {
    WriteArgs {
        path: path.into(),
        content: content.into(),
    }
}

fn edit_args(path: &str, old_text: &str, new_text: &str) -> EditArgs {
    EditArgs {
        path: path.into(),
        edits: vec![Replacement {
            old_text: old_text.into(),
            new_text: new_text.into(),
            replace_all: false,
        }],
    }
}

#[test]
fn read_reports_one_based_excerpt_and_hashes_the_whole_file() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::new(&temp);
    fs::write(temp.path().join("notes"), "one\ntwo\nthree\n").unwrap();
    let seen = Seen::default();
    let tools = FileTools::new(&workspace, &seen);
    let result = tools
        .read(ReadArgs {
            path: "notes".into(),
            offset: Some(2),
            limit: Some(1),
        })
        .unwrap();
    let ReadContent::Text(text) = result.content else {
        panic!("expected a text excerpt");
    };
    assert_eq!(text.text, "two\n");
    assert_eq!(
        (text.first_line, text.lines_returned, text.total_lines),
        (2, 1, 3)
    );
    assert_eq!(text.next_offset, Some(3));
    assert_eq!(
        result.hash.to_string(),
        "b6285c57e8797db5d4c51c80d6f11938afda9b11c6a003549709189e9b4b92a2"
    );
}

#[test]
fn write_refuses_unseen_files_and_detects_a_change_outside_the_read_excerpt() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::new(&temp);
    let file = temp.path().join("notes");
    let seen = Seen::default();
    let tools = FileTools::new(&workspace, &seen);
    let write = || {
        tools.write(WriteArgs {
            path: "notes".into(),
            content: "replacement\n".into(),
        })
    };
    fs::write(&file, "one\ntwo\n").unwrap();
    assert!(matches!(write(), Err(Error::UnseenFile)));

    let read = || {
        tools
            .read(ReadArgs {
                path: "notes".into(),
                offset: None,
                limit: Some(1),
            })
            .unwrap()
    };
    let previous = read();
    fs::write(&file, "one\nsix\n").unwrap();
    assert!(matches!(write(), Err(Error::Conflict)));
    assert_eq!(fs::read_to_string(&file).unwrap(), "one\nsix\n");
    assert_eq!(seen.hash(&previous.path), Some(previous.hash));

    let refreshed = read();
    let written = write().unwrap();
    assert_eq!(written.before, Some(refreshed.hash));
    assert_eq!(written.after, read().hash);
}

#[test]
fn edit_is_atomic_and_keeps_bom_and_crlf() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::new(&temp);
    let file = temp.path().join("notes");
    let seen = Seen::default();
    let tools = FileTools::new(&workspace, &seen);
    let original = "\u{feff}one\r\ntwo\r\ntwo\r\n";
    fs::write(&file, original).unwrap();
    let edit = |replace_all| {
        tools.edit(EditArgs {
            path: "notes".into(),
            edits: vec![
                Replacement {
                    old_text: "one\n".into(),
                    new_text: "first\nnext\n".into(),
                    replace_all: false,
                },
                Replacement {
                    old_text: "two".into(),
                    new_text: "second".into(),
                    replace_all,
                },
            ],
        })
    };
    assert!(matches!(
        edit(false),
        Err(Error::AmbiguousMatch {
            first_line: 3,
            second_line: 4,
            ..
        })
    ));
    assert_eq!(fs::read_to_string(&file).unwrap(), original);
    let applied = edit(true).unwrap();
    assert_eq!(applied.replacements, 3);
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "\u{feff}first\r\nnext\r\nsecond\r\nsecond\r\n"
    );
    assert_eq!(seen.hash(&applied.change.path), Some(applied.change.after));
}

#[test]
fn cloned_scopes_share_observations_but_independent_roots_and_forks_stay_isolated() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::new(&temp);
    let seen = Seen::default();
    let tools = FileTools::new(&workspace, &seen);
    let path = "nested/notes";
    let created = tools.write(write_args(path, "one\n")).unwrap();
    assert_eq!(created.before, None);
    let clone = seen.clone();
    let original = FileTools::new(&workspace, &clone)
        .write(write_args(path, "two\n"))
        .unwrap();
    assert_eq!(original.before, Some(created.after));

    let independent = Seen::default();
    assert!(matches!(
        FileTools::new(&workspace, &independent).write(write_args(path, "unseen")),
        Err(Error::UnseenFile)
    ));
    let separate_root = tempfile::tempdir().unwrap();
    fs::create_dir(separate_root.path().join("nested")).unwrap();
    fs::write(separate_root.path().join(path), "two\n").unwrap();
    let separate = Workspace::new(&separate_root);
    assert!(matches!(
        FileTools::new(&separate, &seen).write(write_args(path, "different root")),
        Err(Error::UnseenFile)
    ));

    let overlay = tempfile::tempdir().unwrap();
    fs::create_dir(overlay.path().join("nested")).unwrap();
    fs::copy(temp.path().join(path), overlay.path().join(path)).unwrap();
    let overlay_workspace = Workspace {
        root: workspace.root.clone(),
        overlay: Some(overlay.path().canonicalize().unwrap()),
    };
    let fork = seen.fork();
    let preview = FileTools::new(&overlay_workspace, &fork)
        .write(write_args(path, "preview\n"))
        .unwrap();
    assert_eq!(preview.before, Some(original.after));
    assert_eq!(preview.path, original.path);
    assert_eq!(fork.hash(&original.path), Some(preview.after));
    assert_eq!(seen.hash(&original.path), Some(original.after));
    assert_eq!(
        fs::read_to_string(overlay.path().join(path)).unwrap(),
        "preview\n"
    );
    assert_eq!(fs::read_to_string(temp.path().join(path)).unwrap(), "two\n");
}

#[test]
fn caller_can_refuse_a_commit_when_approval_changes() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::new(&temp);
    let access = Checked(&workspace, |point| {
        if point == AccessPoint::BeforePublish {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "approval changed",
            ));
        }
        Ok(())
    });
    let seen = Seen::default();
    let tools = FileTools::new(&access, &seen);
    let result = tools.write(write_args("notes", "do not publish"));
    assert!(
        matches!(result, Err(Error::Access(error)) if error.kind() == io::ErrorKind::PermissionDenied)
    );
    assert!(fs::read_dir(temp.path()).unwrap().next().is_none());
    assert!(matches!(
        tools.read(read_args("../outside")),
        Err(Error::Access(_))
    ));
}

#[test]
fn edit_checks_for_external_changes_during_publication() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::new(&temp);
    let path = temp.path().join("notes");
    fs::write(&path, "old\nexisting\n").unwrap();
    let access = Checked(&workspace, |point| {
        if point == AccessPoint::BeforePublish {
            fs::write(&path, "old\nexternal\n")?;
        }
        Ok(())
    });
    let seen = Seen::default();
    let tools = FileTools::new(&access, &seen);
    assert!(matches!(
        tools.edit(edit_args("notes", "old", "new")),
        Err(Error::Conflict)
    ));
    assert_eq!(fs::read_to_string(path).unwrap(), "old\nexternal\n");
    assert_eq!(seen.hash(&workspace.root.join("notes")), None);
}

#[test]
fn write_never_replaces_a_file_that_appears_during_creation() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::new(&temp);
    let path = temp.path().join("notes");
    let access = Checked(&workspace, |point| {
        if point == AccessPoint::BeforePublish {
            fs::write(&path, "external create")?;
        }
        Ok(())
    });
    let seen = Seen::default();
    let tools = FileTools::new(&access, &seen);
    assert!(matches!(
        tools.write(write_args("notes", "replacement")),
        Err(Error::UnseenFile)
    ));
    assert_eq!(fs::read_to_string(path).unwrap(), "external create");
}

#[test]
fn seen_file_removal_is_a_conflict() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::new(&temp);
    let path = temp.path().join("notes");
    let seen = Seen::default();
    let tools = FileTools::new(&workspace, &seen);
    tools.write(write_args("notes", "first")).unwrap();
    fs::remove_file(&path).unwrap();
    assert!(matches!(
        tools.write(write_args("notes", "second")),
        Err(Error::Conflict)
    ));
    assert!(!path.exists());
}

#[test]
fn read_bounds_lines_bytes_and_source_size() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::new(&temp);
    let seen = Seen::default();
    let tools = FileTools::new(&workspace, &seen);
    let path = temp.path().join("notes");
    fs::write(&path, "a\n".repeat(MAX_TEXT_LINES + 1)).unwrap();
    let ReadContent::Text(short) = tools.read(read_args("notes")).unwrap().content else {
        panic!("expected text");
    };
    assert_eq!(short.lines_returned, MAX_TEXT_LINES);
    assert_eq!(short.next_offset, Some(MAX_TEXT_LINES + 1));

    let long_line = format!("{}\n", "é".repeat(5_000));
    fs::write(&path, long_line.repeat(50)).unwrap();
    let ReadContent::Text(long) = tools.read(read_args("notes")).unwrap().content else {
        panic!("expected text");
    };
    assert!(long.text.len() <= MAX_TEXT_BYTES);
    assert!(long.text.ends_with(" […]\n"));
    assert_eq!(long.clipped_lines, long.lines_returned);
    assert_eq!(long.next_offset, Some(long.lines_returned + 1));

    assert!(matches!(
        tools.read(ReadArgs {
            offset: Some(0),
            ..read_args("notes")
        }),
        Err(Error::InvalidRange)
    ));
    assert!(matches!(
        tools.read(ReadArgs {
            limit: Some(0),
            ..read_args("notes")
        }),
        Err(Error::InvalidRange)
    ));
    let ReadContent::Text(eof) = tools
        .read(ReadArgs {
            offset: Some(usize::MAX),
            ..read_args("notes")
        })
        .unwrap()
        .content
    else {
        panic!("expected text");
    };
    assert_eq!(eof.lines_returned, 0);
    assert_eq!(eof.next_offset, None);

    fs::write(path, "x".repeat(MAX_TEXT_FILE_BYTES as usize + 1)).unwrap();
    assert!(matches!(
        tools.read(read_args("notes")),
        Err(Error::TooLarge {
            max_bytes: MAX_TEXT_FILE_BYTES
        })
    ));
}

#[test]
fn image_mime_comes_from_bytes_and_image_size_is_bounded() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::new(&temp);
    let seen = Seen::default();
    let tools = FileTools::new(&workspace, &seen);
    let encoded = "R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7";
    let gif = STANDARD.decode(encoded).unwrap();
    fs::write(temp.path().join("image.png"), &gif).unwrap();
    let result = tools.read(read_args("image.png")).unwrap();
    let ReadContent::Image(image) = result.content else {
        panic!("expected an image");
    };
    assert_eq!(image.mime, ImageMime::Gif);
    assert_eq!(image.mime.as_str(), "image/gif");
    assert_eq!(image.base64, encoded);
    assert_eq!(seen.hash(&result.path), None);

    fs::write(temp.path().join("plain.png"), "text with an image suffix").unwrap();
    assert!(matches!(
        tools.read(read_args("plain.png")).unwrap().content,
        ReadContent::Text(_)
    ));
    fs::write(temp.path().join("binary"), b"not\0text").unwrap();
    assert!(matches!(
        tools.read(read_args("binary")),
        Err(Error::NotText)
    ));

    let mut oversized = gif;
    oversized.resize(MAX_IMAGE_BYTES as usize + 1, 0);
    fs::write(temp.path().join("image.png"), oversized).unwrap();
    assert!(matches!(
        tools.read(read_args("image.png")),
        Err(Error::TooLarge {
            max_bytes: MAX_IMAGE_BYTES
        })
    ));
}

#[test]
fn text_redaction_runs_before_clipping_without_changing_file_identity() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::new(&temp);
    let seen = Seen::default();
    let token = "secret-that-crosses-the-cut";
    fs::write(
        temp.path().join("notes"),
        format!("{}{token}", "x".repeat(1_995)),
    )
    .unwrap();
    let scrubber = Scrubber::for_lines([], [token.to_owned()]);
    let tools = FileTools::new(&workspace, &seen);
    let original = tools.read(read_args("notes")).unwrap();
    let scrubbed = tools
        .with_scrubber(&scrubber)
        .read(read_args("notes"))
        .unwrap();
    assert_eq!(original.hash, scrubbed.hash);
    let ReadContent::Text(text) = scrubbed.content else {
        panic!("expected text");
    };
    assert!(text.text.ends_with("[reda […]\n"));
}

#[test]
fn loose_edit_keeps_unedited_mixed_line_endings() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::new(&temp);
    let seen = Seen::default();
    let tools = FileTools::new(&workspace, &seen);
    let path = temp.path().join("notes");
    fs::write(&path, "“keep”  \r\nexact\nlast\r\n").unwrap();
    assert!(matches!(
        tools.edit(edit_args("notes", "missing", "new")),
        Err(Error::NoMatch { index: 1 })
    ));
    tools
        .edit(edit_args("notes", "\"keep\"\n", "changed\n"))
        .unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "changed\r\nexact\nlast\r\n"
    );
}

#[test]
fn caller_can_refuse_a_read_before_returning_bytes_or_recording_seen() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::new(&temp);
    fs::write(temp.path().join("notes"), "do not disclose").unwrap();
    let access = Checked(&workspace, |point| {
        if point == AccessPoint::AfterRead {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    });
    let seen = Seen::default();
    assert!(matches!(
        FileTools::new(&access, &seen).read(read_args("notes")),
        Err(Error::Access(_))
    ));
    assert_eq!(seen.hash(&workspace.root.join("notes")), None);
}

#[test]
fn concurrent_writes_from_the_same_baseline_commit_only_once() {
    use std::sync::Barrier;
    use std::thread;

    let temp = tempfile::tempdir().unwrap();
    let workspace = Workspace::new(&temp);
    fs::write(temp.path().join("notes"), "original").unwrap();
    let first = Seen::default();
    FileTools::new(&workspace, &first)
        .read(read_args("notes"))
        .unwrap();
    let second = first.fork();
    let barrier = Barrier::new(2);
    let access = Checked(&workspace, |point| {
        if point == AccessPoint::BeforeStaging {
            barrier.wait();
        }
        Ok(())
    });
    let results = thread::scope(|scope| {
        let left =
            scope.spawn(|| FileTools::new(&access, &first).write(write_args("notes", "left")));
        let right =
            scope.spawn(|| FileTools::new(&access, &second).write(write_args("notes", "right")));
        [left.join().unwrap(), right.join().unwrap()]
    });
    let winner = match results {
        [Ok(_), Err(Error::Conflict)] => "left",
        [Err(Error::Conflict), Ok(_)] => "right",
        results => panic!("expected one commit and one conflict, got {results:?}"),
    };
    assert_eq!(
        fs::read_to_string(temp.path().join("notes")).unwrap(),
        winner
    );
}

#[cfg(unix)]
#[test]
fn filesystem_io_does_not_follow_unresolved_aliases() {
    use std::os::unix::fs::symlink;

    let temp = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let workspace = Workspace::new(&temp);
    let seen = Seen::default();
    let tools = FileTools::new(&workspace, &seen);
    let other = outside.path().join("outside");
    fs::write(&other, "external").unwrap();
    symlink(&other, temp.path().join("alias")).unwrap();
    assert!(matches!(
        tools.read(read_args("alias")),
        Err(Error::NotRegularFile)
    ));
    symlink(outside.path(), temp.path().join("escape")).unwrap();
    assert!(tools.write(write_args("escape/created", "no")).is_err());
    assert!(!outside.path().join("created").exists());
    assert_eq!(fs::read_to_string(other).unwrap(), "external");
}
