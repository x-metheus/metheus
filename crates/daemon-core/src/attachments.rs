//! Conversation attachment validation and storage.

use std::io::Cursor;

use image::codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder};
use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use rusqlite::{Connection, Row, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_ATTACHMENTS: u32 = 8;
pub const MAX_REPLY_FILES: usize = 20;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Submission {
    Reference { id: Uuid },
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct Metadata {
    pub id: Uuid,
    pub name: String,
    pub media_type: String,
    pub available: bool,
}

/// Only the bounded, originating-turn representation crosses into the model runtime.
pub struct PromptAttachment {
    pub id: Uuid,
    /// Inline bodies need a separate reference. Indexed summaries already carry theirs.
    pub inline_document_id: Option<Uuid>,
    pub name: String,
    pub content: PromptContent,
}

pub enum PromptContent {
    Text(String),
    Image { media_type: String, bytes: Vec<u8> },
    Unavailable,
}

pub struct Stored {
    pub metadata: Metadata,
    pub content: Vec<u8>,
}

pub(crate) fn submit_all(
    db: &Connection,
    bot: Uuid,
    message: i64,
    items: &[Metadata],
) -> rusqlite::Result<()> {
    for (position, item) in items.iter().enumerate() {
        submit(db, bot, message, item)?;
        associate(db, message, position, item.id)?;
    }
    Ok(())
}

/// Record the private original by ID only. Stages become sweep-proof in this transaction.
fn submit(db: &Connection, bot: Uuid, message: i64, metadata: &Metadata) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO attachments (id, name, media_type) VALUES (?1, ?2, ?3) ON CONFLICT(id) DO NOTHING",
        params![metadata.id.as_bytes(), metadata.name, metadata.media_type],
    )?;
    db.execute(
        "INSERT INTO pending_library_submissions (message_id, bot_id, asset_id) VALUES (?1, ?2, ?3)
         ON CONFLICT(message_id, asset_id) DO NOTHING",
        params![message, bot.as_bytes(), metadata.id.as_bytes()],
    )?;
    Ok(())
}

fn associate(
    db: &Connection,
    message: i64,
    position: usize,
    attachment: Uuid,
) -> rusqlite::Result<()> {
    db.execute(
        "INSERT INTO message_attachments (message_id, position, attachment_id) VALUES (?1, ?2, ?3)",
        params![message, position, attachment.as_bytes()],
    )?;
    Ok(())
}

pub(crate) fn for_bot(db: &Connection, bot: Uuid, id: Uuid) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM message_attachments ma JOIN messages m ON m.id = ma.message_id
             WHERE ma.attachment_id = ?1 AND m.bot_id = ?2
         )",
        params![id.as_bytes(), bot.as_bytes()],
        |row| row.get(0),
    )
}

pub(crate) fn for_message(db: &Connection, message: i64) -> rusqlite::Result<Vec<Metadata>> {
    db.prepare_cached(
        "SELECT a.id, a.name, a.media_type
         FROM message_attachments ma JOIN attachments a ON a.id = ma.attachment_id
         WHERE ma.message_id = ?1 ORDER BY ma.position",
    )?
    .query_map([message], metadata)?
    .collect()
}

/// Visit committed attachment metadata in message and attachment order.
pub(crate) fn visit_metadata(
    db: &Connection,
    bot: Option<Uuid>,
    first: i64,
    through: i64,
    mut visit: impl FnMut(i64, Metadata),
) -> rusqlite::Result<()> {
    let mut statement;
    let mut rows = match bot.as_ref() {
        Some(bot) => {
            statement = db.prepare_cached(
                "SELECT a.id, a.name, a.media_type, ma.message_id
                 FROM messages m JOIN message_attachments ma ON ma.message_id = m.id
                 JOIN attachments a ON a.id = ma.attachment_id
                 WHERE ma.message_id BETWEEN ?1 AND ?2 AND m.bot_id = ?3
                 ORDER BY ma.message_id, ma.position",
            )?;
            statement.query(params![first, through, bot.as_bytes()])?
        }
        None => {
            statement = db.prepare_cached(
                "SELECT a.id, a.name, a.media_type, ma.message_id
                 FROM message_attachments ma JOIN attachments a ON a.id = ma.attachment_id
                 WHERE ma.message_id BETWEEN ?1 AND ?2 ORDER BY ma.message_id, ma.position",
            )?;
            statement.query(params![first, through])?
        }
    };
    while let Some(row) = rows.next()? {
        visit(row.get(3)?, metadata(row)?);
    }
    Ok(())
}

fn metadata(row: &Row<'_>) -> rusqlite::Result<Metadata> {
    Ok(Metadata {
        id: Uuid::from_bytes(row.get(0)?),
        name: row.get(1)?,
        media_type: row.get(2)?,
        available: true,
    })
}

pub fn image_format(media_type: &str) -> Option<ImageFormat> {
    match media_type {
        "image/png" => Some(ImageFormat::Png),
        "image/jpeg" => Some(ImageFormat::Jpeg),
        "image/gif" => Some(ImageFormat::Gif),
        "image/webp" => Some(ImageFormat::WebP),
        _ => None,
    }
}

/// Bound decoder allocations and reject animations before using an image as a still.
pub(crate) fn decode_static_image(
    format: ImageFormat,
    bytes: &[u8],
    dimension: u32,
) -> Option<DynamicImage> {
    let input = Cursor::new(bytes);
    let mut limits = Limits::default();
    limits.max_image_width = Some(dimension);
    limits.max_image_height = Some(dimension);
    limits.max_alloc = Some(64 * 1024 * 1024);
    match format {
        ImageFormat::Gif => {
            let mut decoder = GifDecoder::new(input).ok()?;
            decoder.set_limits(limits).ok()?;
            let mut frames = decoder.into_frames();
            let frame = frames.next()?.ok()?;
            frames
                .next()
                .is_none()
                .then(|| DynamicImage::ImageRgba8(frame.into_buffer()))
        }
        ImageFormat::Png => {
            let decoder = PngDecoder::with_limits(input, limits).ok()?;
            if decoder.is_apng().ok()? {
                return None;
            }
            DynamicImage::from_decoder(decoder).ok()
        }
        ImageFormat::WebP => {
            let mut decoder = WebPDecoder::new(input).ok()?;
            if decoder.has_animation() {
                return None;
            }
            decoder.set_limits(limits).ok()?;
            DynamicImage::from_decoder(decoder).ok()
        }
        _ => {
            let mut reader = ImageReader::with_format(input, format);
            reader.limits(limits);
            reader.decode().ok()
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn csv_prefixes_remain_tabular_text() {
        for csv in ["BMI,weight\n22,70", "P1,price\n1,12"] {
            let section =
                crate::store::knowledge::markdown::parse_text("table.csv", csv.as_bytes()).unwrap();
            assert!(section.markdown.contains("| --- | --- |"));
        }
    }

    #[test]
    fn supported_still_images_decode() {
        use image::ImageFormat::{Gif, Jpeg, Png, WebP};
        for (format, mime) in [
            (Png, "image/png"),
            (Jpeg, "image/jpeg"),
            (Gif, "image/gif"),
            (WebP, "image/webp"),
        ] {
            let mut buffer = std::io::Cursor::new(Vec::new());
            image::DynamicImage::new_rgb8(2, 2)
                .write_to(&mut buffer, format)
                .unwrap();
            assert_eq!(super::image_format(mime), Some(format));
            assert!(super::decode_static_image(format, buffer.get_ref(), 2).is_some());
        }
    }
}
