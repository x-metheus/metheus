use anyhow::{Result, ensure};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use super::{MarkdownSection, PhysicalCell, StructuredEvidence};

/// Offline budget independent of whether a local embedding model is installed.
#[derive(Debug, Clone, Copy)]
pub struct ChunkBudget {
    pub max_tokens: usize,
    pub overlap: usize,
}

impl Default for ChunkBudget {
    fn default() -> Self {
        Self {
            max_tokens: 384,
            overlap: 50,
        }
    }
}

impl ChunkBudget {
    /// Never combine text across a change of source location or extraction method.
    pub fn split(
        self,
        sections: impl IntoIterator<Item = MarkdownSection>,
    ) -> Result<Vec<MarkdownSection>> {
        ensure!(self.max_tokens > self.overlap, "invalid chunk overlap");
        let mut chunks = Vec::new();
        for mut section in sections {
            let source = std::mem::take(&mut section.markdown);
            let mut writer = Writer {
                budget: self,
                chunks: &mut chunks,
                section,
                used: 0,
                last_paragraph: None,
            };
            writer.parse(&source)?;
        }
        ensure!(!chunks.is_empty(), "no text to index");
        Ok(chunks)
    }
}

// Model-free estimate. Count each Unicode scalar and punctuation mark, grouping
// ASCII words in runs of up to four and charging for long whitespace runs too.
// Yield byte offsets so an oversized word can always be split without data loss.
fn token_ends(text: &str) -> impl Iterator<Item = usize> + '_ {
    let mut chars = text.char_indices().peekable();
    std::iter::from_fn(move || {
        let (_, mut ch) = chars.next()?;
        if ch == ' '
            && let Some((_, next)) = chars.next_if(|(_, c)| c.is_ascii_alphanumeric())
        {
            ch = next;
        }
        if ch.is_ascii_alphanumeric() || ch == ' ' {
            for _ in 1..4 {
                if chars
                    .next_if(|(_, c)| {
                        if ch == ' ' {
                            *c == ' '
                        } else {
                            c.is_ascii_alphanumeric()
                        }
                    })
                    .is_none()
                {
                    break;
                }
            }
        }
        Some(chars.peek().map_or(text.len(), |(offset, _)| *offset))
    })
}

struct Writer<'a> {
    budget: ChunkBudget,
    chunks: &'a mut Vec<MarkdownSection>,
    section: MarkdownSection,
    used: usize,
    last_paragraph: Option<(usize, usize)>,
}

impl Writer<'_> {
    fn parse(&mut self, source: &str) -> Result<()> {
        let mut headings = Vec::<(u8, String)>::new();
        let base = self.section.section_path.clone();
        let mut depth = 0;
        let mut heading = None;
        let mut cursor = 0;
        for (event, span) in Parser::new_ext(source, Options::ENABLE_TABLES).into_offset_iter() {
            match event {
                Event::Start(tag) => {
                    if depth == 0 && matches!(tag, Tag::Heading { .. }) {
                        heading = Some(String::new());
                    }
                    depth += 1;
                }
                Event::Text(text) | Event::Code(text) => {
                    if let Some(title) = &mut heading {
                        title.push_str(&text);
                    }
                }
                Event::End(tag) => {
                    depth -= 1;
                    if depth != 0 {
                        continue;
                    }
                    // Preserve source outside parsed blocks, e.g. link definitions.
                    self.block(&source[cursor..span.start], TagEnd::Paragraph, cursor)?;
                    if let TagEnd::Heading(level) = tag {
                        self.flush();
                        headings.retain(|(n, _)| *n < level as u8);
                        // The original heading remains in the text. Bound the
                        // breadcrumb copied into every subsequent chunk.
                        let mut title = heading.take().unwrap_or_default();
                        if let Some((end, _)) = title.char_indices().nth(self.budget.max_tokens) {
                            title.truncate(end);
                        }
                        headings.push((level as u8, title));
                        self.section.section_path = Some(
                            base.iter()
                                .chain(headings.iter().map(|(_, title)| title))
                                .map(String::as_str)
                                .collect::<Vec<_>>()
                                .join(" > "),
                        );
                    }
                    cursor = span.end;
                    let source_offset = span.start;
                    self.block(&source[span], tag, source_offset)?;
                }
                _ => {}
            }
        }
        self.block(&source[cursor..], TagEnd::Paragraph, cursor)?;
        self.flush();
        Ok(())
    }

    fn flush(&mut self) {
        let markdown = std::mem::take(&mut self.section.markdown);
        if !markdown.trim().is_empty() {
            self.chunks.push(MarkdownSection {
                markdown,
                ..self.section.clone()
            });
        }
        self.used = 0;
        self.last_paragraph = None;
    }

    fn block(&mut self, text: &str, tag: TagEnd, source_offset: usize) -> Result<()> {
        let leading_newlines = text.len() - text.trim_start_matches('\n').len();
        let text = text.trim_matches('\n');
        let source_offset = source_offset + leading_newlines;
        if text.trim().is_empty() {
            return Ok(());
        }
        let cost = token_ends(text).count();
        if self.used + 2 + cost > self.budget.max_tokens {
            // Repeat a whole short paragraph only where it leaves room for the
            // next one. Never carry a partial list, table or fence across blocks.
            let carry = self.last_paragraph.take().filter(|&(_, tokens)| {
                tag == TagEnd::Paragraph && tokens + 2 + cost <= self.budget.max_tokens
            });
            self.flush();
            if let Some((start, tokens)) = carry
                && let Some(last) = self.chunks.last()
            {
                self.section.markdown.push_str(&last.markdown[start..]);
                self.used = tokens;
            }
        }
        if cost <= self.budget.max_tokens {
            if self.used != 0 {
                self.section.markdown.push_str("\n\n");
                self.used += 2;
            }
            self.last_paragraph = (tag == TagEnd::Paragraph && cost <= self.budget.overlap)
                .then_some((self.section.markdown.len(), cost));
            self.section.markdown.push_str(text);
            self.used += cost;
            return Ok(());
        }
        match tag {
            TagEnd::Table => {
                // Very wide tables can have an entire chunk's worth of headers.
                // Keep those lines once instead of crowding out every data row.
                if let Some((header, rows)) = table_parts(text)
                    && token_ends(header).count() <= self.budget.max_tokens / 2
                {
                    self.windows(rows, header, "", 0, source_offset + header.len())
                } else {
                    self.windows(text, "", "", 0, source_offset)
                }
            }
            TagEnd::CodeBlock
                if let Some((opening, body)) = text.split_once('\n')
                    && let Some(marker @ ('`' | '~')) = opening.trim_start().chars().next() =>
            {
                let fence: String = opening
                    .trim_start()
                    .chars()
                    .take_while(|&c| c == marker)
                    .collect();
                let body = body
                    .rsplit_once('\n')
                    .filter(|(_, last)| {
                        last.trim().starts_with(&fence) && last.trim().chars().all(|c| c == marker)
                    })
                    .map_or(body, |(code, _)| code);
                self.windows(
                    body,
                    &format!("{opening}\n"),
                    &format!("\n{fence}"),
                    0,
                    source_offset + opening.len() + 1,
                )
            }
            _ => self.windows(text, "", "", self.budget.overlap, source_offset),
        }
    }

    fn windows(
        &mut self,
        mut text: &str,
        prefix: &str,
        suffix: &str,
        overlap: usize,
        mut body_offset: usize,
    ) -> Result<()> {
        let evidence = self.section.structured_evidence.clone();
        let prefix_offset = body_offset - prefix.len();
        let framing = token_ends(prefix).count() + token_ends(suffix).count();
        ensure!(
            framing < self.budget.max_tokens,
            "chunk framing exceeds token budget"
        );
        let limit = self.budget.max_tokens - framing;
        let mut ends = Vec::new();
        while !text.is_empty() {
            ends.clear();
            ends.extend(token_ends(text).take(limit));
            let mut count = ends.len();
            let mut end = ends[count - 1];
            if end < text.len() {
                // Keep rows and code lines whole whenever possible. Avoid a
                // tiny first window when a long prose line follows a short one.
                let minimum = if overlap > 0 {
                    overlap.max(count / 2)
                } else {
                    0
                };
                if let Some(index) = ends[minimum..]
                    .iter()
                    .rposition(|&i| text.as_bytes()[i - 1] == b'\n')
                {
                    count = minimum + index + 1;
                    end = ends[count - 1];
                }
            }
            let body = text[..end].trim_end_matches('\n');
            self.section.structured_evidence = structured_evidence_for_window(
                &evidence,
                prefix_offset,
                prefix.len(),
                body_offset,
                body.len(),
            );
            self.section.markdown = format!("{prefix}{body}{suffix}");
            self.flush();
            if end == text.len() {
                break;
            }
            let next = ends[count - overlap - 1];
            text = &text[next..];
            body_offset += next;
        }
        Ok(())
    }
}

fn table_parts(text: &str) -> Option<(&str, &str)> {
    let (divider, _) = text.match_indices('\n').nth(1)?;
    Some(text.split_at(divider + 1))
}

// Repeat the table header in every window while translating each retained cell span
// into that window's coordinate space. A partial cell keeps the window unverifiable.
fn structured_evidence_for_window(
    evidence: &StructuredEvidence,
    prefix_start: usize,
    prefix_len: usize,
    body_start: usize,
    body_len: usize,
) -> StructuredEvidence {
    let StructuredEvidence::TrustedCells(cells) = evidence else {
        return evidence.clone();
    };

    let prefix_end = prefix_start + prefix_len;
    let body_end = body_start + body_len;
    debug_assert!(
        cells
            .windows(2)
            .all(|pair| { pair[0].source_span.start <= pair[1].source_span.start })
    );
    let mut retained = Vec::new();
    if !append_window_cells(cells, prefix_start, prefix_end, 0, &mut retained)
        || !append_window_cells(cells, body_start, body_end, prefix_len, &mut retained)
    {
        return StructuredEvidence::Unverifiable;
    }
    StructuredEvidence::TrustedCells(retained)
}

fn append_window_cells(
    cells: &[PhysicalCell],
    source_start: usize,
    source_end: usize,
    chunk_start: usize,
    retained: &mut Vec<PhysicalCell>,
) -> bool {
    let first = cells.partition_point(|cell| cell.source_span.end <= source_start);
    for cell in &cells[first..] {
        if cell.source_span.start >= source_end {
            break;
        }
        if cell.source_span.start < source_start || cell.source_span.end > source_end {
            return false;
        }
        let mut cell = cell.clone();
        cell.source_span = (chunk_start + cell.source_span.start - source_start)
            ..(chunk_start + cell.source_span.end - source_start);
        retained.push(cell);
    }
    true
}
