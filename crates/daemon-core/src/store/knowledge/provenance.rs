//! Source-Bot discovery never uses the content index, including for ranking.
//! Even a match or a change in order could disclose an excerpt or private caption.

use anyhow::Result;
use metheus_protocol::library::{LibraryFilter, SourceLink};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use uuid::Uuid;

use super::evidence::Competition;
use super::{LibraryEvidence, ReplyReference, Store, VISIBLE_DOCUMENTS, media_filter};
use crate::recall::RecallScope;
use crate::store::library::Library;

const HIT_LIMIT: usize = 6;
const SEND_LIMIT: usize = 16;

// Match only what we can show, including when the user renamed the document.
pub(in crate::store) fn source_title(raw: &str) -> String {
    if raw.contains("://") || raw.contains("[[cite:") || raw.contains("[[source:") {
        return String::new();
    }
    raw.rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .chars()
        .take(255)
        .collect()
}

// Prefer the current title on ties. Both exact matches outrank newer partial hits.
fn matched_title<'a>(
    query: &str,
    title: &'a str,
    upload: Option<&'a str>,
) -> Option<(&'a str, bool)> {
    let current = title.to_lowercase();
    if current == query {
        return Some((title, true));
    }
    if let Some(original) = upload.filter(|name| *name != title) {
        let folded = original.to_lowercase();
        if folded == query {
            return Some((original, true));
        }
        if !current.contains(query) && folded.contains(query) {
            return Some((original, false));
        }
    }
    current.contains(query).then_some((title, false))
}

struct Provenance {
    owner: Uuid,
    document: Uuid,
    title: String,
    locator: String,
    kind: String,
    created_at: i64,
    revision: i64,
    messages: Vec<(i64, i64)>,
    competition: Competition,
}

impl Store {
    /// Search titles of other live Bots. Admission, ranking and revalidation
    /// share a Store lease so no document can be removed between those steps.
    pub async fn search_library_provenance(
        &self,
        scope: RecallScope,
        query: &str,
        filter: LibraryFilter,
        evidence: &LibraryEvidence,
    ) -> Result<Value> {
        let query = query.trim().to_lowercase();
        let time = self.library_local_time();
        let evidence = evidence.clone();
        self.run(move |db| {
            let main = &db.connection;
            if query.is_empty() || !Library::is_live(main, scope.bot_id)? {
                return Ok(json!({"hits": []}));
            }
            // Group identical names so even an owner with no ranked hits
            // participates without retaining an unbounded set of candidates.
            let mut owners = main.prepare(
                "SELECT id, name FROM bots WHERE id <> ?1 AND NOT EXISTS
                 (SELECT 1 FROM pending_library_deletions WHERE bot_id = bots.id)
                 ORDER BY name COLLATE BINARY",
            )?;
            let mut last_matching_name = None;
            let mut ranked = Vec::new();
            let mut rows = owners.query([scope.bot_id.as_bytes()])?;
            while let Some(row) = rows.next()? {
                let owner = Uuid::from_bytes(row.get(0)?);
                let name = row.get::<_, String>(1)?;
                let mut eligible = 0;
                db.library.access(main, owner, |library, _, _| {
                    let mut documents = library.prepare_cached(&format!(
                        "SELECT d.document_id, d.title, substr(d.kind, 1, 32), d.created_at,
                                d.origin IN ('chat_upload', 'bot_reply'), d.document_revision, d.upload_title
                         FROM documents d LEFT JOIN library_assets a
                           ON a.bot_id = d.bot_id AND a.asset_id = d.asset_id
                         {VISIBLE_DOCUMENTS} AND d.source_status = 'available' AND d.authorization_revoked = 0
                         ORDER BY d.created_at DESC, d.id DESC"
                    ))?;
                    let mut docs = documents.query(params![owner.as_bytes(), media_filter(filter)])?;
                    while let Some(doc) = docs.next()? {
                        let title = source_title(doc.get_ref(1)?.as_str()?);
                        let upload = doc.get::<_, Option<String>>(6)?;
                        let Some((matched, exact)) = matched_title(&query, &title, upload.as_deref()) else {
                            continue;
                        };
                        let document = Uuid::from_bytes(doc.get(0)?);
                        let created_at = doc.get(3)?;
                        let rank = (exact, exact && matched == title, created_at, document);
                        let pos = ranked.partition_point(|(key, _, _)| *key > rank);
                        // Two eligible documents already rule out live selection
                        // for this owner. Only ranked hits still need send dates.
                        if pos >= HIT_LIMIT && eligible >= 2 {
                            continue;
                        }
                        let requires_send = doc.get::<_, bool>(4)?;
                        let messages = if pos < HIT_LIMIT || requires_send {
                            source_messages(main, library, owner, document, scope.through)?
                        } else {
                            Vec::new()
                        };
                        if messages.is_empty() && requires_send {
                            continue;
                        }
                        let revision = doc.get(5)?;
                        eligible += 1;
                        if eligible <= 2 {
                            evidence.observe_source(owner, &name, document, revision);
                        }
                        if pos >= HIT_LIMIT {
                            continue;
                        }
                        let locator = matched.chars().take(80).collect();
                        let hit = Provenance { owner, document, title, locator, kind: doc.get(2)?, created_at, revision, messages, competition: Competition::Unique };
                        ranked.insert(pos, (rank, hit, name.clone()));
                        ranked.truncate(HIT_LIMIT);
                    }
                    Ok(())
                })?;
                if eligible == 0 {
                    continue;
                }
                for (_, hit, bot_name) in &mut ranked {
                    if hit.owner == owner && eligible > 1 {
                        hit.competition = Competition::SameOwner;
                    } else if *bot_name == name && last_matching_name.as_ref() == Some(&name) {
                        hit.competition = hit.competition.max(Competition::SameName);
                    }
                }
                last_matching_name = Some(name);
            }
            let mut hits = Vec::new();
            if Library::is_live(main, scope.bot_id)? {
                for (_, hit, name) in ranked {
                    if Library::is_live(main, hit.owner)? {
                        hits.push((hit, name));
                    }
                }
            }
            // Issue under the same Store lease as observation and selection.
            // A concurrent search cannot interleave half a batch of markers.
            provenance_hits(hits, scope.bot_id, &evidence, time)
        }).await
    }
}

fn provenance_hits(
    matches: Vec<(Provenance, String)>,
    reader: Uuid,
    evidence: &LibraryEvidence,
    time: impl Fn(i64) -> Result<String>,
) -> Result<Value> {
    let mut hits = Vec::new();
    for (hit, name) in matches {
        let mut ids = Vec::new();
        let mut dates = Vec::new();
        for (id, at) in hit.messages {
            ids.push(id);
            dates.push(time(at)?);
        }
        let link = SourceLink {
            id: Uuid::new_v4(),
            bot_id: hit.owner,
            bot_name: name.clone(),
            message_id: ids.first().copied(),
        };
        hits.push(json!({
                "source_link": evidence.issue_source(reader, hit.document, hit.revision, link, hit.competition),
                "bot_id": hit.owner, "bot_name": name, "document_id": hit.document,
                "title": hit.title, "kind": hit.kind, "created_at": time(hit.created_at)?,
                "locator": hit.locator,
                "source_message_ids": ids, "source_message_created_at": dates,
            }));
    }
    Ok(json!({"hits": hits}))
}

pub(in crate::store) fn visible_revision(
    db: &Connection,
    owner: Uuid,
    document: Uuid,
    revision: i64,
) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM documents WHERE bot_id = ?1 AND document_id = ?2 AND document_revision = ?3
         AND removed_from_library = 0 AND source_status = 'available' AND authorization_revoked = 0)",
        params![owner.as_bytes(), document.as_bytes(), revision], |row| row.get(0))?)
}

pub(in crate::store) fn current_source(
    main: &Connection,
    library: &mut Library,
    owner: Uuid,
    document: Uuid,
    revision: i64,
) -> Result<bool> {
    let workspace = library.workspace.clone();
    library.access(main, owner, |db, _, _| {
        if let Some(workspace) = workspace {
            workspace.check(db, owner, Some(document))?;
        }
        visible_revision(db, owner, document, revision)
    })
}

impl ReplyReference {
    pub(super) fn verified_source(
        &self,
        bot: Uuid,
        main: &Connection,
        library: &mut Library,
    ) -> Result<Option<SourceLink>> {
        let Self::Source {
            link,
            reader,
            document,
            revision,
        } = self
        else {
            return Ok(None);
        };
        let owner = link.bot_id;
        if bot != *reader
            || bot == owner
            || !Library::is_live(main, bot)?
            || !Library::is_live(main, owner)?
        {
            return Ok(None);
        }
        let workspace = library.workspace.clone();
        library.access(main, owner, |db, _, _| {
            if let Some(workspace) = workspace {
                workspace.check(db, owner, Some(*document))?;
            }
            if !visible_revision(db, owner, *document, *revision)? {
                return Ok(None);
            }
            if let Some(message) = link.message_id
                && source_messages(main, db, owner, *document, message)?
                    .first()
                    .map(|entry| entry.0)
                    != Some(message)
            {
                return Ok(None);
            }
            Ok(Some(link.clone()))
        })
    }
}

/// Require one exact issued marker. Titles and bare document IDs can match
/// multiple observations and cannot select a revision.
pub enum SourceSelection {
    Live {
        evidence: LibraryEvidence,
        link: Uuid,
        /// ID present in the originating user action, independent of the marker.
        authored_owner: Option<Uuid>,
    },
    Published {
        message: i64,
        link: Uuid,
    },
}

/// Evidence of discovery only. Cannot be constructed from model or wire data.
#[derive(Clone)]
pub struct ObservedDocument {
    pub(in crate::store) reader: Uuid,
    pub(in crate::store) owner: Uuid,
    document: Uuid,
    revision: i64,
    title: String,
}

impl ObservedDocument {
    /// Same path-stripped public metadata used for provenance discovery.
    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn document_id(&self) -> Uuid {
        self.document
    }

    pub fn revision(&self) -> i64 {
        self.revision
    }
}

/// A discovery reply can be the saved input for a later Collaboration. Its
/// message survives deletion of the owner, but its private selection and both
/// public event shapes must lose that link in the deletion transaction.
pub(in crate::store) fn purge_source_links(
    tx: &rusqlite::Transaction<'_>,
    owner: Uuid,
) -> Result<()> {
    let replies = tx
        .prepare(
            "SELECT t.bot_id,t.position,c.message_id,c.citations FROM message_citations c
         JOIN conversation_timeline t ON t.message_id=c.message_id
         WHERE EXISTS (SELECT 1 FROM json_each(c.citations) r
                       WHERE json_extract(r.value,'$.Source.link.botId')=?1)",
        )?
        .query_map([owner.to_string()], |row| {
            Ok((
                Uuid::from_bytes(row.get(0)?),
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (bot, position, message, saved) in replies {
        let mut references: Vec<ReplyReference> = serde_json::from_str(&saved)?;
        references.retain(
            |entry| !matches!(entry, ReplyReference::Source { link, .. } if link.bot_id == owner),
        );
        tx.execute(
            "UPDATE message_citations SET citations=?2 WHERE message_id=?1",
            params![message, serde_json::to_string(&references)?],
        )?;
        let links = references
            .iter()
            .filter_map(|reference| match reference {
                ReplyReference::Source { link, .. } => Some(link),
                ReplyReference::Citation(_) => None,
            })
            .collect::<Vec<_>>();
        tx.execute(
            "UPDATE conversation_events SET data=json_set(data,CASE name WHEN 'committed' THEN '$.sourceLinks'
                ELSE '$.message.sourceLinks' END,json(?3)) WHERE bot_id=?1 AND
                ((name='committed' AND json_extract(data,'$.id')=?2) OR
                 (name='item' AND json_extract(data,'$.message.id')=?2))",
            params![bot.as_bytes(),message,serde_json::to_string(&links)?],
        )?;
        crate::store::timeline::publish_item(tx, bot, position, true)?;
    }
    Ok(())
}

fn published_source(
    main: &Connection,
    bot: Uuid,
    message: i64,
    id: Uuid,
) -> Result<Option<ReplyReference>> {
    let saved: Option<String> = main.query_row(
        "SELECT c.citations FROM message_citations c JOIN conversation_messages m ON m.id = c.message_id
         WHERE m.bot_id = ?1 AND m.id = ?2", params![bot.as_bytes(), message], |row| row.get(0)).optional()?;
    let Some(saved) = saved else {
        return Ok(None);
    };
    let mut sources = serde_json::from_str::<Vec<ReplyReference>>(&saved)?
        .into_iter()
        .filter(
            |reference| matches!(reference, ReplyReference::Source { link, .. } if link.id == id),
        );
    let reference = sources.next();
    Ok(if sources.next().is_none() {
        reference
    } else {
        None
    })
}

impl Store {
    /// Resolve "previous" only against the immediately preceding visible reply.
    /// Never search backwards past a missing link or pick one of several items.
    /// The caller still has to validate the observation with `collaboration_source`.
    pub async fn previous_collaboration_link(
        &self,
        reader: Uuid,
        before: i64,
    ) -> Result<Option<(i64, SourceLink)>> {
        self.run(move |db| {
            let saved: Option<(i64, Option<String>)> = db
                .connection
                .query_row(
                    "SELECT m.id, c.citations FROM conversation_messages m
                 LEFT JOIN message_citations c ON c.message_id=m.id
                 WHERE m.bot_id=?1 AND m.role=1 AND m.id<?2 ORDER BY m.id DESC LIMIT 1",
                    params![reader.as_bytes(), before],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((message, Some(saved))) = saved else {
                return Ok(None);
            };
            let mut links = serde_json::from_str::<Vec<ReplyReference>>(&saved)?
                .into_iter()
                .filter_map(|reference| match reference {
                    ReplyReference::Source { link, .. } => Some(link),
                    ReplyReference::Citation(_) => None,
                });
            Ok(links
                .next()
                .filter(|_| links.next().is_none())
                .map(|link| (message, link)))
        })
        .await
    }

    /// Verify a live or published observation under one Store lease. No document
    /// content or permission to open it crosses this interface.
    pub async fn collaboration_source(
        &self,
        reader: Uuid,
        owner: Uuid,
        selection: SourceSelection,
    ) -> Result<Option<ObservedDocument>> {
        self.run(move |db| {
            let main = &db.connection;
            let reference = match selection {
                SourceSelection::Live { evidence, link, authored_owner } => evidence.unique_source(link, authored_owner),
                SourceSelection::Published { message, link } => {
                    published_source(main, reader, message, link)?
                }
            };
            let Some(reference) = reference else {
                return Ok(None);
            };
            let ReplyReference::Source {
                link,
                document,
                revision,
                ..
            } = &reference
            else {
                return Ok(None);
            };
            let document = *document;
            if link.bot_id != owner
                || reference
                    .verified_source(reader, main, &mut db.library)?
                    .is_none()
            {
                return Ok(None);
            }
            let title = db.library.access(main, owner, |db, _, _| {
                Ok(db.query_row(
                    "SELECT title FROM documents WHERE bot_id=?1 AND document_id=?2 AND document_revision=?3",
                    params![owner.as_bytes(), document.as_bytes(), revision],
                    |row| Ok(source_title(row.get_ref(0)?.as_str()?)),
                )?)
            })?;
            // The verified selection also goes into a tool-free intent review.
            // Omit transfer handles even if a title was renamed to contain one.
            let title = if crate::store::collaboration::safe_label(&title) {
                title
            } else {
                String::new()
            };
            Ok(Some(ObservedDocument {
                title,
                reader,
                owner,
                document,
                revision: *revision,
            }))
        })
        .await
    }

    /// Resolve only a link issued in this visible reply. Never return a foreign document or its body.
    pub async fn resolve_source_link(
        &self,
        bot: Uuid,
        message: i64,
        id: Uuid,
    ) -> Result<Option<SourceLink>> {
        self.run(move |db| {
            let main = &db.connection;
            let Some(reference) = published_source(main, bot, message, id)? else {
                return Ok(None);
            };
            reference.verified_source(bot, main, &mut db.library)
        })
        .await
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
