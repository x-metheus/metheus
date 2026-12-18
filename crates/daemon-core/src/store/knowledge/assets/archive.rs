//! Shared package admission for uploads and Office parsers. Never extract paths to disk.

use std::io::{self, Cursor, Read};

use anyhow::{Result, ensure};
use metheus_protocol::library::MAX_DOCUMENT_BYTES;
use zip::{ZipArchive, unstable::read::ZipIterable};

const MAX_ENTRIES: usize = 2048;
const MAX_EXPANDED: u64 = 64 * 1024 * 1024;
const MAX_PART: u64 = 32 * 1024 * 1024;

/// Return a seekable archive only after checking declared AND actual expansion,
/// including parts a particular parser might otherwise skip. The borrowed input
/// cannot change between verification and the parser's subsequent reads.
pub fn checked_archive(bytes: &[u8]) -> Result<ZipArchive<Cursor<&[u8]>>> {
    ensure!(
        bytes.len() <= MAX_DOCUMENT_BYTES && bytes.starts_with(b"PK\x03\x04"),
        "invalid package"
    );
    // Check the raw count (including duplicate names) before ZipArchive builds
    // its per-entry directory, including for ZIP64 packages.
    ensure!(
        ZipIterable::try_new(Cursor::new(bytes), zip::read::Config::default())?.len()
            <= MAX_ENTRIES,
        "too many package parts"
    );
    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    ensure!(
        archive.offset() == 0
            && archive.len() <= MAX_ENTRIES
            && !archive.has_duplicate_names()
            && !archive.has_overlapping_entries()?,
        "invalid package directory"
    );
    archive.validate_header_consistency()?;
    let mut remaining = MAX_EXPANDED;
    for index in 0..archive.len() {
        let file = archive.by_index(index)?;
        let name = file.name()?;
        let path = name.strip_suffix('/').unwrap_or(&name);
        ensure!(
            !file.encrypted()
                && !file.is_symlink()
                && file.enclosed_name().is_some()
                && !path.contains([':', '\\', '\0'])
                && !path.split('/').any(|part| matches!(part, "" | "." | "..")),
            "unsafe package part"
        );
        let expected = file.size();
        ensure!(
            expected <= remaining.min(MAX_PART),
            "package exceeds expansion limit"
        );
        let actual = io::copy(&mut file.take(expected + 1), &mut io::sink())?;
        ensure!(actual == expected, "incorrect package part size");
        remaining -= actual;
    }
    Ok(archive)
}

pub(super) const DOCX: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document";
pub(in crate::store::knowledge) const PPTX: &str =
    "application/vnd.openxmlformats-officedocument.presentationml.presentation";
pub(in crate::store::knowledge) const XLSX: &str =
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";
pub(in crate::store::knowledge) const ODS: &str = "application/vnd.oasis.opendocument.spreadsheet";
pub(in crate::store::knowledge) const XLS: &str = "application/vnd.ms-excel";

pub(super) fn verify_office(media_type: &str, bytes: &[u8]) -> Result<()> {
    if media_type == XLS {
        let file = cfb::CompoundFile::open(Cursor::new(bytes))?;
        ensure!(
            file.is_stream("/Workbook") || file.is_stream("/Book"),
            "missing workbook"
        );
        return Ok(());
    }
    checked_office_archive(media_type, bytes).map(drop)
}

pub(in crate::store::knowledge) fn checked_office_archive<'a>(
    media_type: &str,
    bytes: &'a [u8],
) -> Result<ZipArchive<Cursor<&'a [u8]>>> {
    let mut archive = checked_archive(bytes)?;
    let primary = match media_type {
        DOCX => "word/document.xml",
        PPTX => "ppt/presentation.xml",
        XLSX => "xl/workbook.xml",
        ODS => {
            let mut mime = String::new();
            archive
                .by_name("mimetype")?
                .take(128)
                .read_to_string(&mut mime)?;
            ensure!(mime == ODS, "invalid ODS type");
            "content.xml"
        }
        _ => anyhow::bail!("unknown package format"),
    };
    if media_type != ODS {
        ensure!(
            archive.by_name("[Content_Types].xml")?.size() > 0,
            "missing package types"
        );
    }
    ensure!(archive.by_name(primary)?.size() > 0, "empty package");
    Ok(archive)
}
