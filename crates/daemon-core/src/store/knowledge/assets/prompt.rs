//! Bound the originating turn, including resumed work combining several messages.
//! Indexed binary documents contribute at most an excerpt of their first chunk.

use anyhow::{Context, Result};
use cap_std::fs::Dir;
use metheus_protocol::library::MAX_IMAGE_BYTES;
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use super::{Asset, Format, read_original};
use crate::attachments::{Metadata, PromptAttachment, PromptContent, image_format};
use crate::store::knowledge::{TEXT_PARSER_VERSION, markdown::decode_text};
use crate::store::library::Library;

const INLINE_TEXT_BYTES: usize = 16 * 1024;
const EXCERPT_CHARS: usize = 512;

struct Budget {
    text_left: usize,
    images_left: usize,
}

impl Library {
    pub(in crate::store) fn prompt_attachments(
        &mut self,
        main: &Connection,
        bot: Uuid,
        items: Vec<Metadata>,
    ) -> Vec<PromptAttachment> {
        let mut budget = Budget {
            text_left: 32 * 1024,
            images_left: MAX_IMAGE_BYTES,
        };
        items
            .into_iter()
            .map(|metadata| {
                let id = metadata.id;
                let (content, inline_document_id) = self
                    .access(main, bot, |db, directory, _| {
                        let asset =
                            Asset::find(main, db, bot, id)?.context("missing attachment")?;
                        budget.prepare(db, bot, asset, directory)
                    })
                    .unwrap_or_else(|error| {
                        crate::logging::failure(
                            "attachment_read_failed",
                            "Could not load message attachment",
                            &error,
                        );
                        (PromptContent::Unavailable, None)
                    });
                PromptAttachment {
                    id,
                    inline_document_id,
                    name: metadata.name,
                    content,
                }
            })
            .collect()
    }
}

impl Budget {
    fn prepare(
        &mut self,
        db: &Connection,
        bot: Uuid,
        asset: Asset,
        directory: &dyn Fn() -> std::io::Result<Dir>,
    ) -> Result<(PromptContent, Option<Uuid>)> {
        let metadata = &asset.metadata;
        let asset_id = metadata.id;
        let inline = |content| {
            let id = db.query_row(
                "SELECT document_id FROM documents WHERE bot_id = ?1 AND asset_id = ?2 AND removed_from_library = 0",
                params![bot.as_bytes(), asset_id.as_bytes()],
                |row| row.get(0).map(Uuid::from_bytes),
            ).optional()?;
            Ok((content, id))
        };
        let format = Format::for_file(&metadata.name, Some(&metadata.media_type))?;
        if format.parser == TEXT_PARSER_VERSION {
            let bytes = read_original(directory()?, metadata.id, asset.size, &asset.hash)?;
            let text = decode_text(&bytes)?;
            if text.len() > INLINE_TEXT_BYTES.min(self.text_left) {
                return Ok((summary(db, bot, &asset, Some(&text))?, None));
            }
            self.text_left -= text.len();
            return inline(PromptContent::Text(text.into_owned()));
        }
        if image_format(format.media_type).is_some() && asset.size <= self.images_left as u64 {
            let bytes = read_original(directory()?, metadata.id, asset.size, &asset.hash)?;
            self.images_left -= bytes.len();
            return inline(PromptContent::Image {
                media_type: asset.metadata.media_type,
                bytes,
            });
        }
        Ok((summary(db, bot, &asset, None)?, None))
    }
}

fn summary(db: &Connection, bot: Uuid, asset: &Asset, text: Option<&str>) -> Result<PromptContent> {
    let metadata = &asset.metadata;
    // Keep visual evidence on the Library tool path, which supplies its
    // provenance, citation and verification warning together with the text.
    let document = db.query_row(
        "SELECT document_id, CASE WHEN removed_from_library THEN 'removed' ELSE parse_status END,
                (SELECT CASE WHEN extraction_method <> 'vlm' THEN substr(text, 1, ?3) END
                 FROM document_chunks WHERE document_id = d.document_id
                 AND d.removed_from_library = 0 ORDER BY chunk_index LIMIT 1)
         FROM documents d WHERE bot_id = ?1 AND asset_id = ?2",
        params![bot.as_bytes(), metadata.id.as_bytes(), EXCERPT_CHARS],
        |row| Ok((Uuid::from_bytes(row.get(0)?), row.get::<_, String>(1)?, row.get::<_, Option<String>>(2)?)),
    ).optional()?;
    let (id, status, chunk) = match document {
        Some((id, status, chunk)) => (Some(id), status, chunk),
        None => (None, "pending".into(), None),
    };
    let excerpt = text
        .or(chunk.as_deref())
        .map(|value| value.chars().take(EXCERPT_CHARS).collect::<String>());
    Ok(PromptContent::Text(
        serde_json::json!({
            "document_id": id, "filename": metadata.name, "media_type": metadata.media_type,
            "byte_size": asset.size, "parse_status": status, "excerpt": excerpt,
        })
        .to_string(),
    ))
}
