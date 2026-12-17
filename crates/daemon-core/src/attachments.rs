//! Conversation attachment validation and storage.

use std::io::Cursor;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use image::codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder};
use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_ATTACHMENTS: u32 = 8;
const MAX_TEXT_BYTES: usize = 64 * 1024;
pub const MAX_IMAGE_BYTES: usize = 1024 * 1024;
const MAX_IMAGE_DIMENSION: u32 = 2048;

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Input {
    Inline {
        name: String,
        #[serde(rename = "mediaType")]
        media_type: String,
        content: Option<String>,
    },
    Reference {
        id: Uuid,
    },
}

impl Input {
    pub fn valid_metadata(&self) -> bool {
        match self {
            Self::Inline {
                name, media_type, ..
            } => {
                !name.trim().is_empty()
                    && name.len() <= 255
                    && !name.contains(['/', '\\'])
                    && !name.chars().any(char::is_control)
                    && media_type.len() <= 127
                    && media_type.split_once('/').is_some_and(|(kind, subtype)| {
                        !kind.is_empty()
                            && !subtype.is_empty()
                            && [kind, subtype].into_iter().all(|part| {
                                part.bytes().all(|byte| {
                                    byte.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&byte)
                                })
                            })
                    })
            }
            Self::Reference { .. } => true,
        }
    }

    pub fn prepare(self) -> Submission {
        match self {
            Self::Reference { id } => Submission::Reference(id),
            Self::Inline {
                name,
                media_type,
                content,
            } => {
                let content = content.and_then(|content| validated_content(&media_type, content));
                Submission::Inline(Stored {
                    metadata: Metadata {
                        id: Uuid::new_v4(),
                        name,
                        media_type,
                        available: content.is_some(),
                    },
                    content,
                })
            }
        }
    }
}

pub enum Submission {
    Inline(Stored),
    Reference(Uuid),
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

pub struct Stored {
    pub metadata: Metadata,
    pub content: Option<Vec<u8>>,
}

impl Stored {
    /// Validate a Workspace attachment before staging it for a reply.
    pub fn reply_file(name: &str, bytes: Vec<u8>) -> Option<Self> {
        // Short magic prefixes such as BM and P1 are also common in CSV headers.
        let media_type = if let Ok(format) = image::guess_format(&bytes)
            && image_format(format.to_mime_type()).is_some()
            && valid_image(format, &bytes)
        {
            format.to_mime_type()
        } else {
            // A corrupt image or an ASCII-only PDF must not fall back to plain text.
            let extension = name
                .rsplit_once('.')
                .map(|(_, ext)| ext.to_ascii_lowercase());
            let text = std::str::from_utf8(&bytes).ok()?;
            if matches!(
                extension.as_deref(),
                Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "pdf")
            ) || text.trim_start().starts_with("%PDF-")
                || !valid_text(text)
            {
                return None;
            }
            "text/plain"
        };
        Some(Self {
            metadata: Metadata {
                id: Uuid::new_v4(),
                name: name.to_owned(),
                media_type: media_type.to_owned(),
                available: true,
            },
            content: Some(bytes),
        })
    }
}

pub(crate) fn insert(db: &Connection, attachment: &Stored) -> rusqlite::Result<()> {
    let metadata = &attachment.metadata;
    db.execute(
        "INSERT INTO attachments (id, name, media_type, content) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(id) DO NOTHING",
        params![
            metadata.id.as_bytes(),
            metadata.name,
            metadata.media_type,
            attachment.content
        ],
    )?;
    Ok(())
}

pub(crate) fn associate(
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

pub(crate) fn for_bot(db: &Connection, bot: Uuid, id: Uuid) -> rusqlite::Result<Option<Stored>> {
    db.prepare_cached(
        "SELECT a.id, a.name, a.media_type, a.content IS NOT NULL, a.content
         FROM attachments a
         WHERE a.id = ?1 AND EXISTS (
             SELECT 1 FROM message_attachments ma JOIN messages m ON m.id = ma.message_id
             WHERE ma.attachment_id = a.id AND m.bot_id = ?2
         )",
    )?
    .query_row(params![id.as_bytes(), bot.as_bytes()], stored)
    .optional()
}

pub(crate) fn for_message(db: &Connection, message: i64) -> rusqlite::Result<Vec<Stored>> {
    db.prepare_cached(
        "SELECT a.id, a.name, a.media_type, a.content IS NOT NULL, a.content
         FROM message_attachments ma JOIN attachments a ON a.id = ma.attachment_id
         WHERE ma.message_id = ?1 ORDER BY ma.position",
    )?
    .query_map([message], stored)?
    .collect()
}

fn stored(row: &Row<'_>) -> rusqlite::Result<Stored> {
    Ok(Stored {
        metadata: metadata(row)?,
        content: row.get(4)?,
    })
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
                "SELECT a.id, a.name, a.media_type, a.content IS NOT NULL, ma.message_id
                 FROM messages m JOIN message_attachments ma ON ma.message_id = m.id
                 JOIN attachments a ON a.id = ma.attachment_id
                 WHERE ma.message_id BETWEEN ?1 AND ?2 AND m.bot_id = ?3
                 ORDER BY ma.message_id, ma.position",
            )?;
            statement.query(params![first, through, bot.as_bytes()])?
        }
        None => {
            statement = db.prepare_cached(
                "SELECT a.id, a.name, a.media_type, a.content IS NOT NULL, ma.message_id
                 FROM message_attachments ma JOIN attachments a ON a.id = ma.attachment_id
                 WHERE ma.message_id BETWEEN ?1 AND ?2 ORDER BY ma.message_id, ma.position",
            )?;
            statement.query(params![first, through])?
        }
    };
    while let Some(row) = rows.next()? {
        visit(row.get(4)?, metadata(row)?);
    }
    Ok(())
}

fn metadata(row: &Row<'_>) -> rusqlite::Result<Metadata> {
    Ok(Metadata {
        id: Uuid::from_bytes(row.get(0)?),
        name: row.get(1)?,
        media_type: row.get(2)?,
        available: row.get(3)?,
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

fn valid_text(content: &str) -> bool {
    content.len() <= MAX_TEXT_BYTES && !content.trim().is_empty() && !content.contains('\0')
}

fn validated_content(media_type: &str, content: String) -> Option<Vec<u8>> {
    if media_type == "text/plain" {
        return valid_text(&content).then(|| content.into_bytes());
    }
    let format = image_format(media_type)?;
    if content.len() > MAX_IMAGE_BYTES.div_ceil(3) * 4 {
        return None;
    }
    let bytes = STANDARD.decode(content).ok()?;
    if image::guess_format(&bytes).ok()? != format {
        return None;
    }
    valid_image(format, &bytes).then_some(bytes)
}

fn valid_image(format: ImageFormat, bytes: &[u8]) -> bool {
    bytes.len() <= MAX_IMAGE_BYTES
        && decode_static_image(format, bytes, MAX_IMAGE_DIMENSION).is_some()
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
    use super::Stored;

    #[test]
    fn workspace_reply_distinguishes_csv_prefixes_from_images() {
        for csv in ["BMI,weight\n22,70", "P1,price\n1,12"] {
            let file = Stored::reply_file("table.csv", csv.as_bytes().to_vec()).unwrap();
            assert_eq!(file.metadata.media_type, "text/plain");
            let section = crate::store::knowledge::markdown::parse_text(
                &file.metadata.name,
                file.content.as_deref().unwrap(),
            )
            .unwrap();
            assert!(section.markdown.contains("| --- | --- |"));
        }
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
            let file = Stored::reply_file("image", buffer.into_inner()).unwrap();
            assert_eq!(file.metadata.media_type, mime);
        }
        assert!(Stored::reply_file("binary.csv", b"%PDF-1.4\n%\xff".to_vec()).is_none());
    }

    #[test]
    fn workspace_reply_accepts_bounded_utf8_and_rejects_binary_files() {
        let csv = "city\n東京\n".as_bytes();
        let file = Stored::reply_file("cities.csv", csv.to_vec()).expect("UTF-8 CSV");
        assert_eq!(file.metadata.media_type, "text/plain");
        assert_eq!(file.content.as_deref(), Some(csv));
        assert!(Stored::reply_file("limit.txt", vec![b'x'; 65536]).is_some());
        for (name, bytes) in [
            ("empty.txt", b" \n".to_vec()),
            ("large.txt", vec![b'x'; 65537]),
            ("data.bin", vec![0xff]),
            ("nul.csv", b"a\0b".to_vec()),
            ("report.pdf", b"%PDF-1.7\n%%EOF".to_vec()),
            ("renamed.txt", b"%PDF-1.4\n".to_vec()),
            ("invalid.png", b"not an image".to_vec()),
        ] {
            assert!(Stored::reply_file(name, bytes).is_none(), "{name}");
        }
    }
}
