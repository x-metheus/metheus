//! The main message transaction owns each original from commit onwards. Publish
//! its Library links under the same Store lease, or replay them before cleanup.

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use super::{Asset, AssetOrigin, BotLibrary, Format};
use crate::attachments::{Metadata, Submission};
use crate::store::Role;
use crate::store::knowledge::{commit, index_metadata, insert_document_at};
use crate::store::library::Library;

impl Library {
    pub(in crate::store) fn resolve_submissions(
        &mut self,
        main: &Connection,
        bot: Uuid,
        submissions: Vec<Submission>,
    ) -> Result<Option<Vec<Metadata>>> {
        if submissions.is_empty() {
            return Ok(Some(Vec::new()));
        }
        self.access(main, bot, |db, _, _| {
            let mut resolved = Vec::with_capacity(submissions.len());
            for Submission::Reference { id } in submissions {
                let Some(asset) = Asset::find(main, db, bot, id)? else {
                    return Ok(None);
                };
                resolved.push(asset.metadata);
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
            "SELECT p.message_id, p.asset_id, m.created_at, m.role, m.text FROM pending_library_submissions p
         JOIN messages m ON m.bot_id = p.bot_id AND m.id = p.message_id
         WHERE p.bot_id = ?1 ORDER BY p.message_id",
        )?
        .query_map([bot.as_bytes()], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                Uuid::from_bytes(row.get(1)?),
                row.get::<_, i64>(2)?,
                row.get::<_, Role>(3)?,
                row.get::<_, String>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut created = Vec::new();
    if pending.is_empty() {
        return Ok(created);
    }
    let tx = db.transaction()?;
    let mut changed = false;
    for (message, asset, attached_at, role, text) in pending {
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
            let origin = match role {
                Role::Assistant => AssetOrigin::BotReply,
                Role::User => AssetOrigin::ChatUpload,
            };
            insert_document_at(
                &tx,
                index,
                format.document(id, asset, metadata.name, origin),
                attached_at,
            )?;
            created.push(id);
            id
        };
        let inserted = tx.execute(
            "INSERT INTO document_messages(document_id, message_id, attached_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(document_id, message_id) DO NOTHING",
            params![document.as_bytes(), message, attached_at],
        )? != 0;
        if inserted {
            changed = true;
            let caption = (role == Role::User && !text.trim().is_empty()).then_some(text.as_str());
            let row = tx.query_row(
                "UPDATE documents SET caption = coalesce(caption, ?2) WHERE document_id = ?1 AND removed_from_library = 0 RETURNING id",
                params![document.as_bytes(), caption], |row| row.get(0),
            ).optional()?;
            if let Some(row) = row {
                index_metadata(&tx, row, index, Some(main))?;
            }
        }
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
