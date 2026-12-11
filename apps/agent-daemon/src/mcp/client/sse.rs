//! Bounded SSE framing for MCP POST replies.

use std::borrow::Cow;

use super::Error;

#[derive(Default)]
pub(super) struct Framer {
    line: Vec<u8>,
    started: bool,
    after_cr: bool,
    event: Event,
}

#[derive(Default)]
struct Event {
    data: String,
    kind_bytes: usize,
    last_id_bytes: usize,
}

impl Framer {
    /// Yield complete data events in wire order. EOF alone does not dispatch an event.
    pub(super) fn push<'a>(
        &'a mut self,
        mut chunk: &'a [u8],
        limit: usize,
    ) -> impl Iterator<Item = Result<String, Error>> + 'a {
        let mut copied_ids = 0;
        std::iter::from_fn(
            move || match self.next_event(&mut chunk, limit, &mut copied_ids) {
                Ok(data) => data.map(Ok),
                Err(error) => {
                    chunk = &[];
                    Some(Err(error))
                }
            },
        )
    }

    fn next_event(
        &mut self,
        chunk: &mut &[u8],
        limit: usize,
        copied_ids: &mut usize,
    ) -> Result<Option<String>, Error> {
        while !chunk.is_empty() {
            if std::mem::take(&mut self.after_cr) {
                *chunk = chunk.strip_prefix(b"\n").unwrap_or(chunk);
            }
            let remaining = limit
                .checked_sub(self.event.held(*copied_ids))
                .ok_or(Error::ResponseLost)?;
            let end = chunk.iter().position(|&byte| matches!(byte, b'\r' | b'\n'));
            let part = &chunk[..end.unwrap_or(chunk.len())];
            if self.line.len() + part.len() > remaining {
                return Err(Error::ResponseLost);
            }
            self.line.extend_from_slice(part);
            let Some(end) = end else {
                *chunk = &[];
                break;
            };
            self.after_cr = chunk[end] == b'\r';
            *chunk = &chunk[end + 1..];
            let mut line = self.line.as_slice();
            if !std::mem::replace(&mut self.started, true) {
                line = line.strip_prefix(b"\xef\xbb\xbf").unwrap_or(line);
            }
            let line = decode_line(line, remaining)?;
            let data = self.event.line(&line, limit, copied_ids)?;
            self.line.clear();
            if data.is_some() {
                return Ok(data);
            }
        }
        Ok(None)
    }
}

impl Event {
    fn held(&self, copied_ids: usize) -> usize {
        self.data.len() + self.kind_bytes + self.last_id_bytes + copied_ids
    }

    fn line(
        &mut self,
        line: &str,
        limit: usize,
        copied_ids: &mut usize,
    ) -> Result<Option<String>, Error> {
        if line.is_empty() {
            if self.data.pop().is_none() {
                self.kind_bytes = 0;
                return Ok(None);
            }
            // Count the retained ID and each event's inherited ID against the
            // chunk budget. Tracking their lengths is enough for the data-only reply.
            *copied_ids += self.last_id_bytes;
            if self.held(*copied_ids) > limit {
                return Err(Error::ResponseLost);
            }
            self.kind_bytes = 0;
            return Ok(Some(std::mem::take(&mut self.data)));
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "data" => {
                self.data.push_str(value);
                self.data.push('\n');
            }
            "event" => self.kind_bytes = value.len(),
            "id" if !value.contains('\0') => self.last_id_bytes = value.len(),
            _ => {}
        }
        Ok(None)
    }
}

fn decode_line(bytes: &[u8], remaining: usize) -> Result<Cow<'_, str>, Error> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok(text.into());
    }
    let decoded_bytes: usize = bytes
        .utf8_chunks()
        .map(|chunk| chunk.valid().len() + 3 * usize::from(!chunk.invalid().is_empty()))
        .sum();
    if decoded_bytes > remaining {
        return Err(Error::ResponseLost);
    }
    Ok(String::from_utf8_lossy(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inherited_ids_are_charged_for_each_event_in_a_chunk() {
        let prefix = b"id: 1234567890\n\ndata: 1\n\ndata: 2\n\n";
        let suffix = b"data: 3\n\n";
        let limit = 39;
        let mut framer = Framer::default();
        assert_eq!(
            framer
                .push(&[prefix.as_slice(), suffix].concat(), limit)
                .collect::<Vec<_>>(),
            [
                Ok("1".to_owned()),
                Ok("2".to_owned()),
                Err(Error::ResponseLost)
            ]
        );

        let mut framer = Framer::default();
        assert_eq!(framer.push(prefix, limit).count(), 2);
        assert_eq!(
            framer.push(suffix, limit).collect::<Vec<_>>(),
            [Ok("3".to_owned())]
        );
    }
}
