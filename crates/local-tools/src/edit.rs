use std::borrow::Cow;
use std::ops::Range;
use std::path::PathBuf;

use crate::file::{Location, as_text};
use crate::{
    AccessPoint, Error, FileChange, FileTools, Fingerprint, MAX_TEXT_FILE_BYTES, Newlines,
    Operation,
};

/// Arguments for editing a UTF-8 text file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EditArgs {
    /// File path as supplied to the caller's access policy.
    pub path: PathBuf,
    /// Replacements applied in order to one file snapshot.
    pub edits: Vec<Replacement>,
}

impl EditArgs {
    /// Check the whole batch without reading the target file.
    ///
    /// # Errors
    ///
    /// Returns an error for an empty batch, an empty match or a replacement
    /// that cannot change the text after line ending normalization.
    pub fn validate_replacements(&self) -> Result<(), Error> {
        if self.edits.is_empty() {
            return Err(Error::EmptyEdits);
        }
        for (index, replacement) in (1..).zip(&self.edits) {
            replacement.text(index)?;
        }
        Ok(())
    }
}

/// One replacement in an edit batch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Replacement {
    /// Existing nonempty text to match.
    pub old_text: String,
    /// Text to substitute, or an empty string to remove the match.
    pub new_text: String,
    /// Replace every exact match. Otherwise the match must be unique.
    pub replace_all: bool,
}

impl Replacement {
    fn text(&self, index: usize) -> Result<(Cow<'_, str>, Cow<'_, str>), Error> {
        let old = lf(&self.old_text);
        let new = lf(&self.new_text);
        if old.is_empty() || old == new {
            return Err(Error::InvalidReplacement { index });
        }
        Ok((old, new))
    }
}

/// Result of a committed edit batch.
#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub struct EditResult {
    /// Canonical path and whole-file hashes before and after the edit.
    pub change: FileChange,
    /// Total number of replacements across the batch.
    pub replacements: usize,
}

impl FileTools<'_> {
    /// Applies all replacements against current text, then publishes the
    /// result atomically if the whole-file baseline still matches. Preserves
    /// a UTF-8 BOM and CRLF line endings.
    ///
    /// # Errors
    ///
    /// Returns an error for denied access, invalid or ambiguous replacements,
    /// unsupported text, a changed baseline, or I/O failures.
    pub fn edit(&self, args: EditArgs) -> Result<EditResult, Error> {
        if args.edits.is_empty() {
            return Err(Error::EmptyEdits);
        }
        let operation = Operation::Edit;
        let target = self.resolve(&args.path, operation)?;
        self.check(&args.path, operation, &target, AccessPoint::BeforeRead)?;
        let location = Location::open(target.backing())?;
        let bytes = location.read()?;
        self.check(&args.path, operation, &target, AccessPoint::AfterRead)?;
        let raw = as_text(&bytes)?;
        let expected = Fingerprint::of(&bytes);
        let (text, replacements) = apply(raw, &args.edits)?;
        self.check(&args.path, operation, &target, AccessPoint::BeforeStaging)?;
        let change = self.publish(
            &args.path,
            operation,
            &target,
            &location,
            text.as_bytes(),
            Some(expected),
        )?;
        Ok(EditResult {
            change,
            replacements,
        })
    }
}

fn apply(raw: &str, edits: &[Replacement]) -> Result<(String, usize), Error> {
    let body = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let had_bom = body.len() != raw.len();
    let crlf = Newlines::of(body) == Newlines::Crlf;
    let mut text = if crlf { lf(body) } else { Cow::Borrowed(body) };
    let mut replacements = 0;
    for (index, replacement) in (1..).zip(edits) {
        let (old, new) = replacement.text(index)?;
        let count = replace(&mut text, &old, &new, replacement.replace_all, index)?;
        replacements += count;
    }
    let mut encoded = if crlf {
        check_size(text.len().saturating_add(text.matches('\n').count()))?;
        text.replace('\n', "\r\n")
    } else {
        text.into_owned()
    };
    if had_bom {
        check_size(encoded.len().saturating_add('\u{feff}'.len_utf8()))?;
        encoded.insert(0, '\u{feff}');
    }
    if encoded == raw {
        return Err(Error::UnchangedEdit);
    }
    Ok((encoded, replacements))
}

fn lf(text: &str) -> Cow<'_, str> {
    if text.contains("\r\n") {
        Cow::Owned(text.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(text)
    }
}

fn replace(
    text: &mut Cow<'_, str>,
    old: &str,
    new: &str,
    replace_all: bool,
    index: usize,
) -> Result<usize, Error> {
    let body = text.as_ref();
    if let Some(start) = body.find(old) {
        if replace_all {
            let count = body.matches(old).count();
            let kept = body.len() - count * old.len();
            check_size(kept.saturating_add(count.saturating_mul(new.len())))?;
            *text = Cow::Owned(body.replace(old, new));
            return Ok(count);
        }
        // Start at the next character so overlapping candidates count as
        // ambiguous for a single replacement.
        let next = body[start..].ceil_char_boundary(1) + start;
        if let Some(second) = body[next..].find(old) {
            return Err(Error::AmbiguousMatch {
                index,
                first_line: line_of(body, start),
                second_line: line_of(body, next + second),
            });
        }
        replace_range(text, start..start + old.len(), new)?;
    } else if !replace_all {
        let range = loose_match(body, old, index)?;
        let new = if Newlines::of(&body[range.clone()]) == Newlines::Crlf {
            check_size(new.len().saturating_add(new.matches('\n').count()))?;
            Cow::Owned(new.replace('\n', "\r\n"))
        } else {
            Cow::Borrowed(new)
        };
        replace_range(text, range, &new)?;
    } else {
        return Err(Error::NoMatch { index });
    }
    Ok(1)
}

fn check_size(bytes: usize) -> Result<(), Error> {
    if bytes as u64 > MAX_TEXT_FILE_BYTES {
        return Err(Error::TooLarge {
            max_bytes: MAX_TEXT_FILE_BYTES,
        });
    }
    Ok(())
}

fn replace_range(text: &mut Cow<'_, str>, range: Range<usize>, new: &str) -> Result<(), Error> {
    check_size((text.len() - range.len()).saturating_add(new.len()))?;
    text.to_mut().replace_range(range, new);
    Ok(())
}

fn line_of(text: &str, offset: usize) -> usize {
    text[..offset].matches('\n').count() + 1
}

// Match complete lines after normalizing trailing whitespace and typography.
// A prefix table allows long multiline candidates to be scanned in one pass.
fn loose_match(text: &str, old: &str, index: usize) -> Result<Range<usize>, Error> {
    if old.trim().is_empty() || old.lines().count() > text.lines().count() {
        return Err(Error::NoMatch { index });
    }
    let wanted: Vec<_> = old.lines().map(str::trim_end).collect();
    let mut prefix = vec![0; wanted.len()];
    let mut matched = 0;
    for (position, line) in wanted.iter().enumerate().skip(1) {
        matched = match_line(&wanted, &prefix, matched, line);
        prefix[position] = matched;
    }
    matched = 0;
    let mut found = None;
    for (line, candidate) in text.lines().enumerate() {
        matched = match_line(&wanted, &prefix, matched, candidate.trim_end());
        if matched == wanted.len() {
            let start = line + 1 - matched;
            if let Some(first) = found {
                return Err(Error::AmbiguousMatch {
                    index,
                    first_line: first + 1,
                    second_line: start + 1,
                });
            }
            found = Some(start);
            matched = prefix[matched - 1];
        }
    }
    let first = found.ok_or(Error::NoMatch { index })?;
    let mut raw_lines = text.split_inclusive('\n');
    let start = raw_lines.by_ref().take(first).map(str::len).sum::<usize>();
    let mut last = "";
    let length = raw_lines
        .take(wanted.len())
        .map(|line| {
            last = line;
            line.len()
        })
        .sum::<usize>();
    let ending = if old.ends_with('\n') {
        0
    } else {
        last.len() - last.lines().next().unwrap_or(last).len()
    };
    Ok(start..start + length - ending)
}

fn match_line(wanted: &[&str], prefix: &[usize], mut matched: usize, line: &str) -> usize {
    loop {
        if wanted[matched]
            .chars()
            .map(plain)
            .eq(line.chars().map(plain))
        {
            return matched + 1;
        }
        if matched == 0 {
            return 0;
        }
        matched = prefix[matched - 1];
    }
}

fn plain(character: char) -> char {
    match character {
        '\u{2018}'..='\u{201b}' => '\'',
        '\u{201c}'..='\u{201f}' => '"',
        '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
        '\u{00a0}' | '\u{2002}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}' => ' ',
        _ => character,
    }
}
