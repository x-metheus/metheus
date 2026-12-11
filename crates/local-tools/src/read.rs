use std::borrow::Cow;
use std::path::PathBuf;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::file::{Location, as_text};
use crate::{AccessPoint, ContentHash, Error, FileTools, Fingerprint, Operation, Scrubber};

/// Maximum UTF-8 bytes returned in a text excerpt.
pub const MAX_TEXT_BYTES: usize = 50 * 1024;
/// Maximum number of lines returned in one text excerpt.
pub const MAX_TEXT_LINES: usize = 2_000;
/// Maximum raw image size, allowing up to 5 MiB of base64.
pub const MAX_IMAGE_BYTES: u64 = 5 * 1024 * 1024 / 4 * 3;
const MAX_LINE_CHARS: usize = 2_000;
const CUT_MARK: &str = " […]";

/// Arguments for reading a local text file or image.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReadArgs {
    /// File path as supplied to the caller's access policy.
    pub path: PathBuf,
    /// One-based line offset for text, defaulting to 1.
    pub offset: Option<usize>,
    /// Maximum lines to return for text, up to [`MAX_TEXT_LINES`].
    pub limit: Option<usize>,
}

/// Read result with canonical identity and a hash of the original bytes.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct ReadResult {
    /// Canonical workspace path.
    pub path: PathBuf,
    /// Hash of the entire file.
    pub hash: ContentHash,
    /// Text excerpt or base64 image.
    pub content: ReadContent,
}

/// Content returned from a local file read.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReadContent {
    /// Bounded text with line and pagination metadata.
    Text(TextExcerpt),
    /// Base64 image with a MIME type verified from its byte signature.
    Image(Image),
}

/// Bounded UTF-8 text with normalized display line endings.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct TextExcerpt {
    /// Display text with one LF per returned line.
    pub text: String,
    /// First requested line, counted from 1.
    pub first_line: usize,
    /// Number of lines returned, including individually clipped lines.
    pub lines_returned: usize,
    /// Number of lines in the entire file.
    pub total_lines: usize,
    /// Number of returned lines clipped to the per-line bound.
    pub clipped_lines: usize,
    /// One-based offset to continue at when there are more lines.
    pub next_offset: Option<usize>,
    /// Line-ending convention of the original text.
    pub newlines: Newlines,
}

/// Newline convention in the stored file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Newlines {
    /// LF line endings or no line endings.
    Lf,
    /// CRLF line endings only.
    Crlf,
    /// A mixture of LF and CRLF.
    Mixed,
}

impl Newlines {
    pub(super) fn of(text: &str) -> Self {
        let mut crlf = false;
        let mut lf = false;
        for (index, _) in text.match_indices('\n') {
            if index > 0 && text.as_bytes()[index - 1] == b'\r' {
                crlf = true;
            } else {
                lf = true;
            }
            if crlf && lf {
                return Self::Mixed;
            }
        }
        if crlf { Self::Crlf } else { Self::Lf }
    }
}

/// Verified image MIME type and original bytes encoded as base64.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct Image {
    /// Type determined by the bytes, independent of the file name.
    pub mime: ImageMime,
    /// Standard padded base64 without a data URI prefix.
    pub base64: String,
}

/// Supported image MIME types.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageMime {
    /// `image/png`.
    Png,
    /// `image/jpeg`.
    Jpeg,
    /// `image/gif`.
    Gif,
    /// `image/webp`.
    Webp,
}

impl ImageMime {
    /// Returns the MIME type for the image content.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }

    fn sniff(bytes: &[u8]) -> Option<Self> {
        match bytes {
            [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', ..] => Some(Self::Png),
            [0xff, 0xd8, 0xff, ..] => Some(Self::Jpeg),
            [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some(Self::Gif),
            [
                b'R',
                b'I',
                b'F',
                b'F',
                _,
                _,
                _,
                _,
                b'W',
                b'E',
                b'B',
                b'P',
                ..,
            ] => Some(Self::Webp),
            _ => None,
        }
    }
}

impl FileTools<'_> {
    /// Reads a bounded text excerpt or an image. Text reads update Seen with
    /// the hash of the entire file, including when the excerpt is partial.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid ranges, denied access, unsupported files,
    /// size limits, or I/O failures.
    pub fn read(&self, args: ReadArgs) -> Result<ReadResult, Error> {
        let first = args.offset.unwrap_or(1);
        let limit = args.limit.unwrap_or(MAX_TEXT_LINES).min(MAX_TEXT_LINES);
        if first == 0 || limit == 0 {
            return Err(Error::InvalidRange);
        }
        let operation = Operation::Read;
        let target = self.resolve(&args.path, operation)?;
        self.check(&args.path, operation, &target, AccessPoint::BeforeRead)?;
        let location = Location::open(target.backing())?;
        let bytes = location.read()?;
        let content = if let Some(mime) = ImageMime::sniff(&bytes) {
            if bytes.len() as u64 > MAX_IMAGE_BYTES {
                return Err(Error::TooLarge {
                    max_bytes: MAX_IMAGE_BYTES,
                });
            }
            ReadContent::Image(Image {
                mime,
                base64: STANDARD.encode(&bytes),
            })
        } else {
            ReadContent::Text(excerpt(as_text(&bytes)?, first, limit, self.scrubber))
        };
        let fingerprint = Fingerprint::of(&bytes);
        self.check(&args.path, operation, &target, AccessPoint::AfterRead)?;
        location.recheck()?;
        if matches!(content, ReadContent::Text(_)) {
            self.seen.record(target.canonical(), fingerprint);
        }
        Ok(ReadResult {
            path: target.canonical().to_owned(),
            hash: fingerprint.hash,
            content,
        })
    }
}

fn excerpt(text: &str, first: usize, limit: usize, scrubber: Option<&Scrubber>) -> TextExcerpt {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let total_lines = text.lines().count();
    let mut output = String::new();
    let mut lines_returned = 0;
    let mut clipped_lines = 0;
    for line in text.lines().skip(first - 1).take(limit) {
        let line = match scrubber {
            Some(scrubber) => Cow::Owned(scrubber.redact(line)),
            None => Cow::Borrowed(line),
        };
        let clip_at = line
            .char_indices()
            .nth(MAX_LINE_CHARS)
            .map(|(index, _)| index);
        let (kept, mark) = match clip_at {
            Some(index) => (&line[..index], CUT_MARK),
            None => (line.as_ref(), ""),
        };
        if output.len() + kept.len() + mark.len() + 1 > MAX_TEXT_BYTES {
            break;
        }
        output.push_str(kept);
        output.push_str(mark);
        output.push('\n');
        lines_returned += 1;
        clipped_lines += usize::from(clip_at.is_some());
    }
    let next = first.saturating_add(lines_returned);
    TextExcerpt {
        text: output,
        first_line: first,
        lines_returned,
        total_lines,
        clipped_lines,
        next_offset: (next <= total_lines).then_some(next),
        newlines: Newlines::of(text),
    }
}
