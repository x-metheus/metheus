//! The main message transaction owns each original from commit onwards. Publish
//! its Library links under the same Store lease, or replay them before cleanup.

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use super::{Asset, AssetOrigin, BotLibrary, Format, insert_document};
use crate::attachments::{self, Stored, Submission};
use crate::store::knowledge::commit;
use crate::store::library::Library;

impl Library {
    pub(in crate::store) fn resolve_submissions(
        &mut self,
        main: &Connection,
        bot: Uuid,
        submissions: Vec<Submission>,
    ) -> Result<Option<Vec<Stored>>> {
        if submissions.is_empty() {
            return Ok(Some(Vec::new()));
        }
        self.access(main, bot, |db, _, _| {
            let mut resolved = Vec::with_capacity(submissions.len());
            for Submission::Reference { id } in submissions {
                if let Some(asset) = Asset::find(main, db, bot, id)? {
                    resolved.push(Stored {
                        metadata: asset.metadata,
                        content: None,
                    });
                } else if let Some(reply) =
                    attachments::for_bot(main, bot, id)?.filter(|item| item.content.is_some())
                {
                    resolved.push(reply);
                } else {
                    return Ok(None);
                }
            }
            Ok(Some(resolved))
        })
    }
}

impl BotLibrary {
    /// Never turn a committed message into a failed admission. The intent survives
    /// both a failed projection and a failed acknowledgement for the next replay.
    pub(in crate::store) fn publish_submissions(&self, main: &Connection, library: &mut Library) {
        match library.access(main, self.bot, |db, _, _| project(main, db, self)) {
            Ok(ids) if !ids.is_empty() => self.dispatch_private(ids),
            Ok(_) => {}
            Err(error) => crate::logging::failure(
                "library_submission_failed",
                "Could not publish message attachments",
                &error,
            ),
        }
    }

    pub(super) async fn recover_submissions(&self) -> Result<()> {
        let index = self.clone();
        self.store
            .with_library_state(self.bot, move |main, db, _, _| {
                // Startup dispatches all pending documents after sweeping.
                project(main, db, &index).map(drop)
            })
            .await
    }
}

fn project(main: &Connection, db: &mut Connection, index: &BotLibrary) -> Result<Vec<Uuid>> {
    let bot = index.bot;
    let pending = main
        .prepare(
            "SELECT p.message_id, p.asset_id, m.created_at FROM pending_library_submissions p
         JOIN messages m ON m.bot_id = p.bot_id AND m.id = p.message_id
         WHERE p.bot_id = ?1 ORDER BY p.message_id",
        )?
        .query_map([bot.as_bytes()], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                Uuid::from_bytes(row.get(1)?),
                row.get::<_, i64>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut created = Vec::new();
    if pending.is_empty() {
        return Ok(created);
    }
    let tx = db.transaction()?;
    let mut changed = false;
    for (message, asset, attached_at) in pending {
        // Include removed documents: historical reuse adds provenance without
        // republishing, reindexing, or changing the original document's origin.
        let existing = tx
            .query_row(
                "SELECT document_id FROM documents WHERE bot_id = ?1 AND asset_id = ?2",
                params![bot.as_bytes(), asset.as_bytes()],
                |row| row.get(0).map(Uuid::from_bytes),
            )
            .optional()?;
        let document = if let Some(id) = existing {
            id
        } else {
            let metadata = Asset::find(main, &tx, bot, asset)?
                .context("missing submitted asset")?
                .metadata;
            let format = Format::for_file(&metadata.name, Some(&metadata.media_type))?;
            let id = Uuid::new_v4();
            insert_document(
                &tx,
                bot,
                format.document(id, asset, metadata.name, AssetOrigin::ChatUpload),
            )?;
            created.push(id);
            id
        };
        changed |= tx.execute(
            "INSERT INTO document_messages(document_id, message_id, attached_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(document_id, message_id) DO NOTHING",
            params![document.as_bytes(), message, attached_at],
        )? != 0;
    }
    if changed {
        commit(tx, bot, &index.store.library_events)?;
    } else {
        tx.commit()?;
    }
    // No concurrent admission can append another intent while we hold the lease.
    main.execute(
        "DELETE FROM pending_library_submissions WHERE bot_id = ?1",
        [bot.as_bytes()],
    )?;
    Ok(created)
}
