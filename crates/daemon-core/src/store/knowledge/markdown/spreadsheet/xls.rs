//! Calamine's XLS cell limit applies when building dense ranges. Check the
//! BIFF streams and shared-string expansion before its eager decoding pass.

use std::collections::HashMap;
use std::io::{Cursor, Read};

use anyhow::{Context, Result, ensure};

use super::{MAX_CELLS, MAX_SHEETS, MAX_TEXT};

// MS-XLS 2.1.4. Every record has a little-endian type and payload length.
fn records(mut bytes: &[u8], mut visit: impl FnMut(u16, &[u8]) -> Result<()>) -> Result<()> {
    let mut depth = 0_u32;
    loop {
        let [a, b, c, d, rest @ ..] = bytes else {
            anyhow::bail!("missing BIFF end record")
        };
        let len = usize::from(u16::from_le_bytes([*c, *d]));
        let (data, next) = rest
            .split_at_checked(len)
            .context("truncated BIFF record")?;
        bytes = next;
        match u16::from_le_bytes([*a, *b]) {
            0x0809 | 0x0409 | 0x0209 | 0x0009 => depth += 1, // BOF (including embedded charts)
            0x000a if depth <= 1 => return Ok(()),
            0x000a => depth -= 1,
            kind => visit(kind, data)?,
        }
    }
}

fn pointer(bytes: &[u8]) -> Result<usize> {
    let value = bytes.first_chunk::<4>().context("short BIFF reference")?;
    Ok(u32::from_le_bytes(*value) as usize)
}

pub(super) fn verify(bytes: &[u8]) -> Result<()> {
    let mut file = cfb::CompoundFile::open(Cursor::new(bytes))?;
    let stream = file
        .open_stream("Workbook")
        .or_else(|_| file.open_stream("Book"))?;
    let mut data = Vec::new();
    stream.take(bytes.len() as u64 + 1).read_to_end(&mut data)?;
    ensure!(data.len() <= bytes.len(), "oversized BIFF stream");
    let mut offsets = Vec::new();
    let mut shared = false;
    let mut table_bytes = 0;
    records(&data, |kind, payload| {
        if kind == 0x0085 {
            // BoundSheet
            ensure!(offsets.len() < MAX_SHEETS, "too many worksheets");
            offsets.push(pointer(payload)?);
        }
        shared = kind == 0x00fc || (shared && kind == 0x003c); // SST and its CONTINUE records
        if shared {
            table_bytes += payload.len();
        }
        Ok(())
    })?;
    offsets.sort_unstable();
    offsets.push(data.len());
    let mut counts = HashMap::new();
    let mut labels = 0;
    for pair in offsets.windows(2) {
        let sheet = data.get(pair[0]..pair[1]).context("invalid sheet offset")?;
        // Require an EOF before the next sheet. Duplicate offsets fail here too.
        records(sheet, |kind, payload| {
            if kind == 0x00fd {
                // LabelSst
                let index = pointer(payload.get(6..).context("invalid LabelSst")?)?;
                let uses = counts.entry(index).or_insert(0_usize);
                *uses += 1;
                labels += 1;
                // A conservative upper bound without decoding BIFF continuations:
                // every byte of the table could belong to the most reused entry.
                ensure!(
                    labels <= MAX_CELLS && table_bytes.saturating_mul(*uses) <= 4 * MAX_TEXT,
                    "excessive shared string expansion"
                );
            }
            Ok(())
        })?;
    }
    Ok(())
}
