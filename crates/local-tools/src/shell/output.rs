use std::borrow::Cow;
use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tempfile::TempPath;
use tokio::fs::{self, File};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader, BufWriter};

use super::{ShellError, ShellOutputLimit, ShellSpill, ShellStream, ShellTruncation};

// Holding whole lines lets the filter match across pipe reads. Drop an entire
// oversized line so a secret split at this bound cannot reach any output sink.
const MAX_RAW_LINE_BYTES: usize = 1024 * 1024;

type LineFilter = Arc<dyn Fn(&str) -> String + Send + Sync>;
type LiveOutput = Arc<dyn Fn(ShellStream, &str) + Send + Sync>;

#[derive(Clone)]
pub(super) struct OutputSettings {
    pub(super) filter: Option<LineFilter>,
    pub(super) live: Option<LiveOutput>,
    pub(super) spill_directory: Option<PathBuf>,
    pub(super) limit: Option<ShellOutputLimit>,
}

impl Default for OutputSettings {
    fn default() -> Self {
        Self {
            filter: None,
            live: None,
            spill_directory: None,
            limit: Some(ShellOutputLimit::default()),
        }
    }
}

pub(super) struct Capture<'a> {
    settings: &'a OutputSettings,
    excerpt: Excerpt,
    oversized_lines: usize,
    spill: Option<Result<SpillFile, io::ErrorKind>>,
}

impl<'a> Capture<'a> {
    pub(super) fn new(settings: &'a OutputSettings) -> Self {
        Self {
            settings,
            excerpt: Excerpt::default(),
            oversized_lines: 0,
            spill: None,
        }
    }

    pub(super) async fn read(
        &mut self,
        stdout: impl AsyncRead + Unpin,
        stderr: impl AsyncRead + Unpin,
    ) -> Result<(), ShellError> {
        let mut stdout = Pipe::new(stdout);
        let mut stderr = Pipe::new(stderr);
        while stdout.open || stderr.open {
            let (stream, line) = tokio::select! {
                line = stdout.next_line(), if stdout.open => (ShellStream::Stdout, line),
                line = stderr.next_line(), if stderr.open => (ShellStream::Stderr, line),
            };
            match line.map_err(ShellError::Read)? {
                Some(Line::Bytes(bytes)) => self.line(stream, &bytes).await,
                Some(Line::Oversized) => self.oversized_lines += 1,
                None => {}
            }
        }
        Ok(())
    }

    async fn line(&mut self, stream: ShellStream, bytes: &[u8]) {
        let decoded = String::from_utf8_lossy(bytes);
        let plain = plain_text(&decoded);
        let body = plain.strip_suffix('\n').unwrap_or(&plain);
        let body = body.strip_suffix('\r').unwrap_or(body);
        let mut line = String::with_capacity(body.len() + 1);
        line.push_str(body);
        line.push('\n');
        if let Some(filter) = &self.settings.filter {
            line = filter(&line);
            if line.is_empty() {
                return;
            }
            if !line.ends_with('\n') {
                line.push('\n');
            }
        }

        if let Some(live) = &self.settings.live {
            live(stream, &line);
        }
        if let Some(limit) = self.settings.limit
            && self.excerpt.would_cut(&line, limit)
            && let Some(directory) = &self.settings.spill_directory
        {
            self.spill = Some(
                SpillFile::new(directory, &self.excerpt.tail)
                    .await
                    .map_err(|err| err.kind()),
            );
        }
        if let Some(Ok(spill)) = &mut self.spill
            && let Err(error) = spill.writer.write_all(line.as_bytes()).await
        {
            self.spill = Some(Err(error.kind()));
        }
        self.excerpt.push(line, self.settings.limit);
    }

    pub(super) async fn finish(self, incomplete: bool) -> (String, Option<ShellTruncation>) {
        let spill = match self.spill {
            Some(Ok(file)) => match file.finish().await {
                Ok(path) => ShellSpill::Saved(path),
                Err(error) => ShellSpill::Failed(error.kind()),
            },
            Some(Err(kind)) => ShellSpill::Failed(kind),
            None => ShellSpill::Disabled,
        };
        let omitted_lines = self.excerpt.omitted + self.oversized_lines;
        let truncation = (omitted_lines > 0 || incomplete).then_some(ShellTruncation {
            omitted_lines,
            oversized_lines: self.oversized_lines,
            incomplete,
            spill,
        });
        (
            self.excerpt
                .head
                .into_iter()
                .chain(self.excerpt.tail)
                .collect(),
            truncation,
        )
    }
}

#[derive(Default)]
struct Excerpt {
    head: Vec<String>,
    head_bytes: usize,
    tail: VecDeque<String>,
    tail_bytes: usize,
    omitted: usize,
}

impl Excerpt {
    fn would_cut(&self, line: &str, limit: ShellOutputLimit) -> bool {
        self.omitted == 0
            && (self.tail.len() >= limit.lines || self.tail_bytes + line.len() > limit.bytes)
    }

    fn push(&mut self, line: String, limit: Option<ShellOutputLimit>) {
        if let Some(limit) = limit {
            if self.would_cut(&line, limit) {
                // Preserve an initial prefix once output begins to overflow.
                while self.head.len() < limit.lines / 2
                    && self
                        .tail
                        .front()
                        .is_some_and(|first| self.head_bytes + first.len() <= limit.bytes / 2)
                {
                    let first = self.tail.pop_front().expect("front line was checked");
                    self.tail_bytes -= first.len();
                    self.head_bytes += first.len();
                    self.head.push(first);
                }
            }
            let bytes = limit.bytes - self.head_bytes;
            let lines = limit.lines - self.head.len();
            if line.len() > bytes || lines == 0 {
                self.omitted += 1;
                return;
            }
            while self.tail.len() >= lines || self.tail_bytes + line.len() > bytes {
                let dropped = self.tail.pop_front().expect("the new line fits by itself");
                self.tail_bytes -= dropped.len();
                self.omitted += 1;
            }
        }
        self.tail_bytes += line.len();
        self.tail.push_back(line);
    }
}

struct SpillFile {
    writer: BufWriter<File>,
    path: TempPath,
}

impl SpillFile {
    async fn new(directory: &Path, lines: &VecDeque<String>) -> io::Result<Self> {
        fs::create_dir_all(directory).await?;
        let directory = directory.to_path_buf();
        let (file, path) = tokio::task::spawn_blocking(move || {
            tempfile::Builder::new()
                .prefix("shell-")
                .suffix(".txt")
                .tempfile_in(directory)
                .map(tempfile::NamedTempFile::into_parts)
        })
        .await??;
        let mut writer = BufWriter::new(File::from_std(file));
        for line in lines {
            writer.write_all(line.as_bytes()).await?;
        }
        Ok(Self { writer, path })
    }

    async fn finish(mut self) -> io::Result<PathBuf> {
        self.writer.flush().await?;
        drop(self.writer);
        self.path.keep().map_err(|error| error.error)
    }
}

struct Pipe<R> {
    reader: BufReader<R>,
    open: bool,
    line: Vec<u8>,
    oversized: bool,
}

enum Line {
    Bytes(Vec<u8>),
    Oversized,
}

impl<R: AsyncRead + Unpin> Pipe<R> {
    fn new(reader: R) -> Self {
        Self {
            reader: BufReader::new(reader),
            open: true,
            line: Vec::new(),
            oversized: false,
        }
    }

    // The partial line belongs to the pipe, so racing the two readers can cancel either read.
    async fn next_line(&mut self) -> io::Result<Option<Line>> {
        loop {
            let buffer = self.reader.fill_buf().await?;
            if buffer.is_empty() {
                self.open = false;
                return Ok(self.finish_line());
            }
            let newline = buffer.iter().position(|&byte| byte == b'\n');
            let take = newline.map_or(buffer.len(), |index| index + 1);
            if !self.oversized {
                if self.line.len() + take > MAX_RAW_LINE_BYTES {
                    self.line.clear();
                    self.oversized = true;
                } else {
                    self.line.extend_from_slice(&buffer[..take]);
                }
            }
            self.reader.consume(take);
            if newline.is_some() {
                return Ok(self.finish_line());
            }
        }
    }

    fn finish_line(&mut self) -> Option<Line> {
        if std::mem::take(&mut self.oversized) {
            Some(Line::Oversized)
        } else if self.line.is_empty() {
            None
        } else {
            Some(Line::Bytes(std::mem::take(&mut self.line)))
        }
    }
}

fn plain_text(line: &str) -> Cow<'_, str> {
    if !line.contains('\x1b') {
        return Cow::Borrowed(line);
    }
    let mut text = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(character) = chars.next() {
        if character != '\x1b' {
            text.push(character);
            continue;
        }
        match chars.next() {
            Some('[') => {
                chars.by_ref().find(|c| ('\x40'..='\x7e').contains(c));
            }
            Some(']' | 'P' | 'X' | '^' | '_') => {
                while let Some(c) = chars.next() {
                    if c == '\x07' || (c == '\x1b' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            Some(' '..='/') => {
                chars.by_ref().find(|c| !(' '..='/').contains(c));
            }
            _ => {}
        }
    }
    Cow::Owned(text)
}
