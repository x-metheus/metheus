use crate::agent::execution::{HostArgs, parameters};
use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::agent::execution::Handler;
use metheus_local_tools::{
    Access, AccessPoint, Error, FileTools, ImageMime, MAX_TEXT_BYTES, MAX_TEXT_FILE_BYTES,
    Newlines, Operation, ReadContent, ReadResult, Replacement, Seen, Target,
};
use metheus_protocol::operation;
use rig_core::completion::ToolAnnotations;
use rig_core::message::{ImageMediaType, ToolResultContent};
use rig_core::serve::{ErasedHandler, adapters::ToolAdapter};
use rig_core::tool::{
    ContentHash, FileRead, FilesRead, KeptEnd, LinesShown, OutputCut, Scope, Tool, ToolContext,
    ToolExecutionError, ToolOutput, Touches, args_schema, content_hash,
};
use rig_harness::prelude::{CallPlace, PerCallTool};
use rig_harness::rig_tools::fs::io_error;
use rig_harness::rig_tools::workspace::Stat;
use rig_harness::rig_tools::{EditArgs, ReadArgs, WriteArgs};
use serde_json::Value;
use tokio::runtime::Handle;

use super::resolve;
use crate::agent::host_approval::read_workspace::{self, FileGrant};
use metheus_daemon_core::host_tools::{EDIT, READ, WRITE};

#[derive(Clone)]
pub(in crate::agent) struct FileCall {
    runtime: Handle,
    place: Option<CallPlace>,
    seen: Seen,
    grant: FileGrant,
}

impl FileCall {
    pub(super) fn registration(runtime: Handle) -> Self {
        Self {
            runtime,
            place: None,
            seen: Seen::default(),
            grant: FileGrant::default(),
        }
    }

    pub(in crate::agent) fn new(
        runtime: Handle,
        place: CallPlace,
        seen: Seen,
        grant: FileGrant,
    ) -> Self {
        Self {
            runtime,
            place: Some(place),
            seen,
            grant,
        }
    }

    pub(in crate::agent) fn handler(
        runtime: Handle,
        place: CallPlace,
        seen: &Seen,
        grant: FileGrant,
        name: &str,
    ) -> ErasedHandler {
        let seen = if place.overlaid {
            seen.fork()
        } else {
            seen.clone()
        };
        let call = Self::new(runtime, place, seen, grant);
        match name {
            READ => ErasedHandler::new(ToolAdapter::new(Read(call))),
            EDIT => ErasedHandler::new(ToolAdapter::new(Edit(call))),
            WRITE => ErasedHandler::new(ToolAdapter::new(Write(call))),
            _ => unreachable!("only file tool names can bind a file call"),
        }
    }

    fn place(&self) -> Result<&CallPlace, ToolExecutionError> {
        self.place.as_ref().ok_or_else(|| {
            ToolExecutionError::refused("Daemon-host file tools require an Agent Workspace.")
        })
    }

    fn scope(&self, path: &str) -> Scope {
        self.place.as_ref().map_or_else(
            || Scope::Paths(vec![path.into()]),
            |place| Scope::Paths(vec![place.workspace.resolve(Some(&place.base), path)]),
        )
    }

    async fn run<T: Send + 'static>(
        &self,
        path: PathBuf,
        operation: Operation,
        work: impl FnOnce(FileTools<'_>) -> Result<T, Error> + Send + 'static,
    ) -> Result<T, Error> {
        let place = self.place().map_err(access_error)?.clone();
        let seen = self.seen.clone();
        let grant = self.grant.clone();
        self.runtime
            .spawn_blocking(move || {
                let canonical = resolve(&place, &path).map_err(access_error)?;
                let mut access = FileAccess {
                    place: &place,
                    canonical,
                    grant: &grant,
                    backing: None,
                };
                access.check(&path)?;
                let overlay;
                let mut baseline = None;
                if place.overlaid {
                    // Rig previews use an in-memory overlay. Give the shared tools a private
                    // backing file, and return mutations to the overlay only after they succeed.
                    let mut builder = tempfile::Builder::new();
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt as _;
                        builder.permissions(fs::Permissions::from_mode(0o700));
                    }
                    overlay = builder.prefix("metheus-overlay-").tempdir()?;
                    let backing = overlay.path().canonicalize()?.join("file");
                    match place.workspace.stat(&access.canonical)? {
                        Stat::Missing => {}
                        Stat::File {
                            size, read_only, ..
                        } => {
                            if size > MAX_TEXT_FILE_BYTES {
                                return Err(Error::TooLarge {
                                    max_bytes: MAX_TEXT_FILE_BYTES,
                                });
                            }
                            if read_only && operation != Operation::Read {
                                return Err(io::Error::from(io::ErrorKind::PermissionDenied).into());
                            }
                            let contents = place
                                .workspace
                                .read(&access.canonical, MAX_TEXT_FILE_BYTES)?;
                            if contents.size > MAX_TEXT_FILE_BYTES {
                                return Err(Error::TooLarge {
                                    max_bytes: MAX_TEXT_FILE_BYTES,
                                });
                            }
                            if operation != Operation::Read {
                                baseline = Some(content_hash(&contents.bytes));
                            }
                            fs::write(&backing, contents.bytes)?;
                        }
                        _ => return Err(Error::NotRegularFile),
                    }
                    access.backing = Some(backing);
                }
                let result = work(FileTools::new(&access, &seen))?;
                if let Some(backing) = &access.backing
                    && operation != Operation::Read
                {
                    access.check(&path)?;
                    let bytes = fs::read(backing)?;
                    if place
                        .workspace
                        .write_if(&access.canonical, &bytes, baseline.as_ref())?
                        .is_some()
                    {
                        return Err(Error::Conflict);
                    }
                }
                Ok(result)
            })
            .await
            .map_err(|error| io::Error::other(format!("host file worker failed: {error}")))?
    }
}

struct FileAccess<'a> {
    place: &'a CallPlace,
    canonical: PathBuf,
    grant: &'a FileGrant,
    backing: Option<PathBuf>,
}

impl FileAccess<'_> {
    fn check(&self, requested: &Path) -> io::Result<()> {
        let canonical = resolve(self.place, requested).map_err(access_io_error)?;
        if canonical != self.canonical
            || self
                .grant
                .get()
                .is_some_and(|grant| canonical != grant.target)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "The Workspace path changed while waiting for approval.",
            ));
        }
        Ok(())
    }
}

impl Access for FileAccess<'_> {
    fn resolve(&self, _: &Path, _: Operation) -> io::Result<Target> {
        Ok(match &self.backing {
            Some(backing) => Target::overlay(self.canonical.clone(), backing.clone()),
            None => Target::new(self.canonical.clone()),
        })
    }

    fn recheck(
        &self,
        requested: &Path,
        _: Operation,
        _: &Target,
        _: AccessPoint,
    ) -> io::Result<()> {
        self.check(requested)
    }
}

fn access_error(error: ToolExecutionError) -> Error {
    Error::Access(access_io_error(error))
}

fn access_io_error(error: ToolExecutionError) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, error.message().to_owned())
}

fn tool_error(path: &str, error: Error) -> ToolExecutionError {
    match error {
        Error::Io(error) | Error::Access(error) => io_error(path, error),
        Error::Conflict | Error::UnseenFile => ToolExecutionError::refused(error.to_string()),
        _ => ToolExecutionError::invalid_args(error.to_string()),
    }
}

#[derive(Clone)]
pub(super) struct Read(pub(super) FileCall);
#[derive(Clone)]
pub(super) struct Edit(pub(super) FileCall);
#[derive(Clone)]
pub(super) struct Write(pub(super) FileCall);

macro_rules! per_call {
    ($($tool:ty),+ $(,)?) => {$(
        impl PerCallTool for $tool {
            fn at(&self, place: CallPlace) -> Self {
                Self(FileCall::new(self.0.runtime.clone(), place, Seen::default(), FileGrant::default()))
            }
        }
    )+};
}
per_call!(Read, Edit, Write);

// Keep Rig's published schemas (including field docs and edit limits) while
// decoding directly into the operation arguments shared with Target Devices.
impl Tool for Read {
    const NAME: &'static str = READ;
    type Args = HostArgs<operation::ReadArgs>;
    type Output = ToolOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Read a text file or a PNG, JPEG, GIF, or WebP image on the selected target. Use \
         `offset` (from 1) and `limit` for a range. Prefer `read` over `cat`, `head`, or `sed`."
            .into()
    }

    fn parameters(&self) -> Value {
        parameters(args_schema::<ReadArgs>())
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default()
            .with_read_only(true)
            .with_open_world(false)
    }

    fn footprint(&self, args: &Self::Args) -> Touches {
        Touches::Reads(self.0.scope(&args.operation.path))
    }

    async fn call(
        &self,
        context: &mut ToolContext,
        args: Self::Args,
    ) -> Result<ToolOutput, ToolExecutionError> {
        Handler::Files(&self.0, context)
            .run(args.place, operation::Operation::Read(args.operation))
            .await
    }
}

impl FileCall {
    pub(in crate::agent) async fn read(
        &self,
        context: &mut ToolContext,
        args: operation::ReadArgs,
    ) -> Result<ToolOutput, ToolExecutionError> {
        let place = self.place()?;
        let path = PathBuf::from(&args.path);
        let lines = |n| {
            usize::try_from(n).map_err(|_| ToolExecutionError::invalid_args("Invalid line number."))
        };
        let offset = args.offset.map(lines).transpose()?;
        let limit = args.limit.map(lines).transpose()?;
        let result = read_workspace::read(&self.grant, place, &path, || {
            let requested = path.clone();
            self.run(path.clone(), Operation::Read, move |files| {
                files.read(metheus_local_tools::ReadArgs {
                    path: requested,
                    offset,
                    limit,
                })
            })
        })
        .await
        .map_err(|error| tool_error(&args.path, error))?;
        publish_read(context, result)
    }
}

fn publish_read(
    context: &mut ToolContext,
    result: ReadResult,
) -> Result<ToolOutput, ToolExecutionError> {
    let path = result.path.display();
    let mut read = FileRead::new(path.to_string(), ContentHash(result.hash.to_string()));
    let output = match result.content {
        ReadContent::Text(excerpt) => {
            let mut text = String::new();
            if excerpt.newlines == Newlines::Crlf {
                text.push_str("[CRLF line endings]\n");
            }
            let mut shown = 0;
            for (line, content) in (excerpt.first_line..).zip(excerpt.text.lines()) {
                let before = text.len();
                let _ = writeln!(text, "{line}: {content}");
                if text.len() > MAX_TEXT_BYTES {
                    text.truncate(before);
                    break;
                }
                shown += 1;
            }
            if excerpt.total_lines == 0 {
                text.push_str("[empty file]");
            } else if excerpt.first_line > excerpt.total_lines {
                let _ = write!(
                    text,
                    "[offset is past the end of the file ({} lines)]",
                    excerpt.total_lines
                );
            }
            let next = excerpt.first_line.saturating_add(shown);
            if next <= excerpt.total_lines {
                let _ = write!(
                    text,
                    "[{} lines total; use offset {next} to continue]",
                    excerpt.total_lines
                );
                context.insert_result(OutputCut {
                    kept: KeptEnd::Start,
                    kept_lines: shown,
                    total_lines: excerpt.total_lines.saturating_sub(excerpt.first_line - 1),
                    spill: None,
                })?;
            }
            read = read.with_lines(LinesShown {
                first: excerpt.first_line,
                count: shown,
                total: excerpt.total_lines,
            });
            ToolOutput::text(text)
        }
        ReadContent::Image(image) => ToolOutput::content(vec![
            ToolResultContent::text(format!("{path}: a {} image", image.mime.as_str())),
            ToolResultContent::image_base64(
                image.base64,
                Some(match image.mime {
                    ImageMime::Png => ImageMediaType::PNG,
                    ImageMime::Jpeg => ImageMediaType::JPEG,
                    ImageMime::Gif => ImageMediaType::GIF,
                    ImageMime::Webp => ImageMediaType::WEBP,
                }),
                None,
            ),
        ])?,
    };
    context.insert_result(FilesRead(vec![read]))?;
    Ok(output)
}

impl Tool for Edit {
    const NAME: &'static str = EDIT;
    type Args = HostArgs<operation::EditArgs>;
    type Output = ToolOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Replace text in one file. Copy each `old_text` from `read` with enough surrounding \
         text to identify one match, or set `replace_all` to replace every exact match. Batch \
         edits to one file in one call so all apply together."
            .into()
    }

    fn parameters(&self) -> Value {
        parameters(args_schema::<EditArgs>())
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default()
            .with_destructive(true)
            .with_idempotent(false)
            .with_open_world(false)
    }

    fn footprint(&self, args: &Self::Args) -> Touches {
        Touches::Writes(self.0.scope(&args.operation.path))
    }

    async fn call(
        &self,
        context: &mut ToolContext,
        args: Self::Args,
    ) -> Result<ToolOutput, ToolExecutionError> {
        Handler::Files(&self.0, context)
            .run(args.place, operation::Operation::Edit(args.operation))
            .await
    }
}

impl FileCall {
    pub(in crate::agent) async fn edit(
        &self,
        context: &mut ToolContext,
        args: operation::EditArgs,
    ) -> Result<String, ToolExecutionError> {
        let edit = metheus_local_tools::EditArgs {
            path: PathBuf::from(&args.path),
            edits: args
                .edits
                .into_iter()
                .map(|edit| Replacement {
                    old_text: edit.old_text,
                    new_text: edit.new_text,
                    replace_all: edit.replace_all,
                })
                .collect(),
        };
        crate::agent::host_approval::run_edit(context, edit, |edit| async move {
            let result = self
                .run(edit.path.clone(), Operation::Edit, move |files| {
                    files.edit(edit)
                })
                .await
                .map_err(|error| tool_error(&args.path, error))?;
            Ok(format!(
                "Edited {} ({} replacements).",
                args.path, result.replacements
            ))
        })
        .await
    }
}

impl Tool for Write {
    const NAME: &'static str = WRITE;
    type Args = HostArgs<operation::WriteArgs>;
    type Output = ToolOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Write a file with the given content, creating parent directories. An existing file is \
         replaced only if you read it and it has not changed since. Use `edit` to change part of a file."
            .into()
    }

    fn parameters(&self) -> Value {
        parameters(args_schema::<WriteArgs>())
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default()
            .with_destructive(true)
            .with_idempotent(true)
            .with_open_world(false)
    }

    fn footprint(&self, args: &Self::Args) -> Touches {
        Touches::Writes(self.0.scope(&args.operation.path))
    }

    async fn call(
        &self,
        context: &mut ToolContext,
        args: Self::Args,
    ) -> Result<ToolOutput, ToolExecutionError> {
        Handler::Files(&self.0, context)
            .run(args.place, operation::Operation::Write(args.operation))
            .await
    }
}

impl FileCall {
    pub(in crate::agent) async fn write(
        &self,
        context: &mut ToolContext,
        args: operation::WriteArgs,
    ) -> Result<String, ToolExecutionError> {
        let write = metheus_local_tools::WriteArgs {
            path: PathBuf::from(&args.path),
            content: args.content,
        };
        crate::agent::host_approval::run_write(context, write, |write| async move {
            self.run(write.path.clone(), Operation::Write, move |files| {
                files.write(write)
            })
            .await
            .map_err(|error| tool_error(&args.path, error))?;
            Ok(format!("Wrote {}.", args.path))
        })
        .await
    }
}
