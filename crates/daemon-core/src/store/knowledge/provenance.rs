//! Source-Bot discovery never uses the content index, including for ranking.
//! Even a match or a change in order could disclose an excerpt or private caption.

use anyhow::Result;
use metheus_protocol::library::LibraryFilter;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Store, VISIBLE_DOCUMENTS, media_filter};
use crate::recall::RecallScope;
use crate::store::library::Library;

const HIT_LIMIT: usize = 6;
const SEND_LIMIT: usize = 16;

// Match only what we can show, including when the user renamed the document.
pub(in crate::store) fn source_title(raw: &str) -> String {
    if raw.contains("://") || raw.contains("[[cite:") {
        return String::new();
    }
    raw.rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .chars()
        .take(255)
        .collect()
}

struct Provenance {
    owner: Uuid,
    document: Uuid,
    title: String,
    kind: String,
    created_at: i64,
    messages: Vec<(i64, i64)>,
}

impl Store {
    /// Search titles of other live Bots. Admission, ranking and revalidation
    /// share a Store lease so no document can be removed between those steps.
    pub async fn search_library_provenance(
        &self,
        scope: RecallScope,
        query: &str,
        filter: LibraryFilter,
    ) -> Result<Value> {
        let query = query.trim().to_lowercase();
        let time = self.library_local_time();
        let matches = self.run(move |db| {
            let main = &db.connection;
            if query.is_empty() || !Library::is_live(main, scope.bot_id)? {
                return Ok(Vec::new());
            }
            let mut owners = main.prepare(
                "SELECT id, name FROM bots WHERE id <> ?1 AND NOT EXISTS
                 (SELECT 1 FROM pending_library_deletions WHERE bot_id = bots.id)",
            )?;
            let mut ranked = Vec::new();
            let mut rows = owners.query([scope.bot_id.as_bytes()])?;
            while let Some(row) = rows.next()? {
                let owner = Uuid::from_bytes(row.get(0)?);
                db.library.access(main, owner, |library, _, _| {
                    let mut documents = library.prepare_cached(&format!(
                        "SELECT d.document_id, d.title, substr(d.kind, 1, 32), d.created_at,
                                d.origin IN ('chat_upload', 'bot_reply')
                         FROM documents d LEFT JOIN library_assets a
                           ON a.bot_id = d.bot_id AND a.asset_id = d.asset_id
                         {VISIBLE_DOCUMENTS} AND d.source_status = 'available' AND d.authorization_revoked = 0
                         ORDER BY d.created_at DESC, d.id DESC"
                    ))?;
                    let mut docs = documents.query(params![owner.as_bytes(), media_filter(filter)])?;
                    while let Some(doc) = docs.next()? {
                        let title = source_title(doc.get_ref(1)?.as_str()?);
                        let folded = title.to_lowercase();
                        if !folded.contains(&query) {
                            continue;
                        }
                        let document = Uuid::from_bytes(doc.get(0)?);
                        let created_at = doc.get(3)?;
                        let rank = (folded == query, created_at, document);
                        let pos = ranked.partition_point(|(key, _, _)| *key > rank);
                        if pos >= HIT_LIMIT {
                            continue;
                        }
                        let messages = source_messages(main, library, owner, document, scope.through)?;
                        if messages.is_empty() && doc.get::<_, bool>(4)? {
                            continue;
                        }
                        let hit = Provenance { owner, document, title, kind: doc.get(2)?, created_at, messages };
                        ranked.insert(pos, (rank, hit, row.get::<_, String>(1)?));
                        ranked.truncate(HIT_LIMIT);
                    }
                    Ok(())
                })?;
            }
            let mut hits = Vec::new();
            if Library::is_live(main, scope.bot_id)? {
                for (_, hit, name) in ranked {
                    if Library::is_live(main, hit.owner)? {
                        hits.push((hit, name));
                    }
                }
            }
            Ok(hits)
        }).await?;
        let mut hits = Vec::new();
        for (hit, name) in matches {
            let mut ids = Vec::new();
            let mut dates = Vec::new();
            for (id, at) in hit.messages {
                ids.push(id);
                dates.push(time(at)?);
            }
            hits.push(json!({
                "bot_id": hit.owner, "bot_name": name, "document_id": hit.document,
                "title": hit.title, "kind": hit.kind, "created_at": time(hit.created_at)?,
                "locator": hit.title.chars().take(80).collect::<String>(),
                "source_message_ids": ids, "source_message_created_at": dates,
            }));
        }
        Ok(json!({"hits": hits}))
    }
}

fn source_messages(
    main: &Connection,
    library: &Connection,
    owner: Uuid,
    document: Uuid,
    through: i64,
) -> Result<Vec<(i64, i64)>> {
    let mut links = library.prepare_cached(
        "SELECT message_id FROM document_messages WHERE document_id = ?1 AND message_id <= ?2
         ORDER BY message_id DESC",
    )?;
    let mut message = main.prepare_cached(
        "SELECT created_at FROM conversation_messages WHERE id = ?1 AND bot_id = ?2",
    )?;
    let mut messages = Vec::new();
    let mut ids = links.query(params![document.as_bytes(), through])?;
    while let Some(link) = ids.next()? {
        let id: i64 = link.get(0)?;
        // A stale link, another Bot's ID or a hidden report is not a send.
        if let Some(at) = message
            .query_row(params![id, owner.as_bytes()], |r| r.get(0))
            .optional()?
        {
            messages.push((id, at));
            if messages.len() == SEND_LIMIT {
                break;
            }
        }
    }
    Ok(messages)
}
