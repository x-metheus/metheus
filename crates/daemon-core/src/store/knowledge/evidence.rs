//! Only this turn's Library operations can issue a citation. The model selects
//! a marker and its position, never the identity or location behind it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::chunks::{ChunkHit, EvidenceKind};
use super::markdown::{ExtractionMethod, PhysicalCell};
use anyhow::Result;
use metheus_protocol::collaboration::CollaborationExtraction;
use metheus_protocol::library::{LibraryCitation, LibraryFilter, LibraryLocator, SourceLink};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use url::Url;
use uuid::Uuid;

use super::{BotLibrary, Document, ReadTarget, read::readable_document};
use crate::store::library::Library;

const MARKER: &str = "[[cite:";
const SOURCE: &str = "[[source:";
const MAX_EVIDENCE: usize = 256;

/// Evidence classification carried from Knowledge into collaboration validation.
///
/// `TrustedCells` is the only structured form admitted to complete-table and
/// complete-column checks. `Unverifiable` fails closed at every collaboration
/// settlement stage when the passage is cited.
pub(in crate::store) enum PassageEvidence {
    Plain,
    Unverifiable,
    TrustedCells {
        document_id: Uuid,
        document_revision: i64,
        cells: Vec<PhysicalCell>,
    },
}

/// One admitted passage with its source-owned evidence classification.
pub(in crate::store) struct Passage {
    pub text: String,
    pub evidence: PassageEvidence,
}

impl ChunkHit {
    pub(in crate::store) fn into_passage(self, document: &Document) -> Passage {
        let evidence = match self.evidence_kind {
            EvidenceKind::Plain => PassageEvidence::Plain,
            EvidenceKind::Unverifiable => PassageEvidence::Unverifiable,
            EvidenceKind::TrustedCells if self.cells.is_empty() => PassageEvidence::Unverifiable,
            EvidenceKind::TrustedCells
                if self
                    .cells
                    .iter()
                    .all(|cell| cell.source_span.end <= self.text.len()) =>
            {
                PassageEvidence::TrustedCells {
                    document_id: self.document_id,
                    document_revision: document.document_revision,
                    cells: self.cells,
                }
            }
            EvidenceKind::TrustedCells => PassageEvidence::Unverifiable,
        };
        Passage {
            text: self.text,
            evidence,
        }
    }
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub(in crate::store) enum ReplyReference {
    Citation(LibraryCitation),
    Source {
        link: SourceLink,
        reader: Uuid,
        document: Uuid,
        revision: i64,
    },
}

/// Only live selection needs competition data. Published links keep their
/// existing wire and storage shape and identify the exact saved observation.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Competition {
    #[default]
    Unique,
    SameName,
    SameOwner,
}

struct Retrieved {
    reference: ReplyReference,
    competition: Competition,
}

impl Retrieved {
    /// Repeated observations of one revision retain any previously seen tie.
    fn competition_with(&self, owner: Uuid, name: &str, id: Uuid, rev: i64) -> Competition {
        let ReplyReference::Source {
            link,
            document,
            revision,
            ..
        } = &self.reference
        else {
            return Competition::Unique;
        };
        if link.bot_id == owner {
            if (*document, *revision) == (id, rev) {
                self.competition
            } else {
                Competition::SameOwner
            }
        } else if link.bot_name == name {
            Competition::SameName
        } else {
            Competition::Unique
        }
    }
}

/// Clones share the retrieved passages of one root turn, including concurrent
/// tool calls. No bodies or credentials are retained in this registry.
#[derive(Clone, Default)]
pub struct LibraryEvidence {
    retrieved: Arc<Mutex<HashMap<Uuid, Retrieved>>>,
    pub(in crate::store) bound: Vec<ReplyReference>,
}

impl BotLibrary {
    pub async fn search_evidence(
        &self,
        query: &str,
        filter: LibraryFilter,
        evidence: &LibraryEvidence,
    ) -> Result<Value> {
        let page = self.search_filtered_hits(query, filter, 6).await?;
        let hits = page
            .hits
            .into_iter()
            .map(|hit| {
                let mut item = metadata(&hit.document);
                if let Some(chunk) = hit.chunk {
                    let snippet: String = chunk.text.chars().take(480).collect();
                    evidence.describe(&mut item, self.bot, &hit.document, &chunk);
                    item["snippet"] = json!(snippet);
                    item["truncated"] = json!(snippet.len() < chunk.text.len());
                } else {
                    item["chunk_index"] = Value::Null;
                    item["section_path"] = Value::Null;
                    item["extraction_method"] = Value::Null;
                    item["snippet"] = Value::Null;
                }
                item
            })
            .collect::<Vec<_>>();
        Ok(json!({"mode": page.mode, "note": page.note, "hits": hits}))
    }

    /// Issue a row citation only for the exact private worksheet range returned.
    pub async fn read_sheet_evidence(
        &self,
        id: Uuid,
        revision: Option<i64>,
        sheet: String,
        row_start: u32,
        row_limit: Option<u32>,
        evidence: &LibraryEvidence,
    ) -> Result<Option<Value>> {
        let Some((doc, rows)) = self
            .read_sheet(id, revision, sheet, row_start, row_limit)
            .await?
        else {
            return Ok(None);
        };
        let mut item = serde_json::to_value(&rows)?;
        if let (Value::Object(out), Value::Object(fields)) = (&mut item, metadata(&doc)) {
            out.extend(fields);
        }
        let locator = LibraryLocator {
            sheet: Some(rows.sheet),
            row_start: Some(rows.row_start),
            row_end: Some(rows.row_end),
            cell_range: Some(rows.cell_range),
            ..LibraryLocator::default()
        };
        item["citation"] = json!(evidence.issue(self.bot, &doc, locator));
        Ok(Some(item))
    }

    pub async fn read_evidence(
        &self,
        id: Uuid,
        revision: Option<i64>,
        target: ReadTarget,
        evidence: &LibraryEvidence,
    ) -> Result<Option<Value>> {
        let Some(page) = self.read_chunks(id, revision, target).await? else {
            return Ok(None);
        };
        let mut item = metadata(&page.document);
        item["more"] = json!(page.more);
        item["chunks"] = Value::Array(
            page.chunks
                .iter()
                .map(|chunk| {
                    let mut part = json!({"text": chunk.text});
                    evidence.describe(&mut part, self.bot, &page.document, chunk);
                    part
                })
                .collect(),
        );
        Ok(Some(item))
    }
}

fn title(doc: &Document) -> String {
    doc.title
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .chars()
        .take(256)
        .collect()
}

fn citation(bot_id: Uuid, doc: &Document, locator: LibraryLocator) -> LibraryCitation {
    LibraryCitation {
        after_utf16: 0,
        bot_id,
        document_id: doc.id,
        document_revision: doc.document_revision,
        title: title(doc),
        locator,
    }
}

fn metadata(doc: &Document) -> Value {
    // Even a web URL can contain a signed path, query string or userinfo.
    let origin = doc
        .source_uri
        .as_deref()
        .and_then(|uri| Url::parse(uri).ok())
        .filter(|url| matches!(url.scheme(), "https" | "http"))
        .map(|url| url.origin().ascii_serialization());
    let mut item = json!({
        "document_id": doc.id, "document_revision": doc.document_revision,
        "title": title(doc), "kind": doc.kind,
        "source_uri": origin, "created_at": doc.created_at, "updated_at": doc.updated_at,
        "parse_status": doc.parse_status.as_str(),
    });
    if let Some(capture) = doc.web_capture() {
        item["captured_at"] = json!(capture.timestamp());
    }
    item
}

impl From<ExtractionMethod> for CollaborationExtraction {
    fn from(method: ExtractionMethod) -> Self {
        match method {
            ExtractionMethod::Parser => Self::Parser,
            ExtractionMethod::OsOcr => Self::OsOcr,
            ExtractionMethod::Vlm => Self::Vlm,
        }
    }
}

impl ChunkHit {
    pub(in crate::store) fn citation(&self, bot: Uuid, doc: &Document) -> LibraryCitation {
        citation(bot, doc, self.locator(doc))
    }

    pub(super) fn locator(&self, doc: &Document) -> LibraryLocator {
        // The index stores physical page and presentation slide in one column.
        let slides = doc.media_type.as_deref() == Some(super::assets::PPTX);
        LibraryLocator {
            chunk_index: Some(self.chunk_index),
            // A heading can be arbitrarily long. Keep an exact chunk reference
            // rather than offering a truncated path that cannot round-trip.
            section_path: self
                .section_path
                .as_ref()
                .filter(|path| path.len() <= 4096)
                .cloned(),
            page_number: self.page_number.filter(|_| !slides),
            slide_number: self.page_number.filter(|_| slides),
            sheet: self.sheet.clone(),
            row_start: self.row_start,
            row_end: self.row_end,
            cell_range: None,
        }
    }
}

impl LibraryEvidence {
    /// Return only verified cited chunks for local revalidation. Never bind
    /// references to the sender. The caller has checked revision and workspace.
    pub(in crate::store) fn verified_passages(
        main: &Connection,
        library: &mut Library,
        owner: Uuid,
        id: Uuid,
        revision: i64,
        citations: &[LibraryCitation],
        methods: &[CollaborationExtraction],
    ) -> Result<Option<Vec<Passage>>> {
        use super::read::{CHUNK_COLUMNS, read_chunk};
        if citations.len() != methods.len() || citations.len() > super::search::PASSAGES {
            return Ok(None);
        }
        library.access(main, owner, |db, _, _| {
            let Some(document) = readable_document(db, owner, id, Some(revision))? else {
                return Ok(None);
            };
            let mut statement = db.prepare_cached(&format!(
                "SELECT {CHUNK_COLUMNS} FROM document_chunks c WHERE c.document_id=?1 AND c.chunk_index=?2"
            ))?;
            let mut seen = std::collections::HashSet::new();
            let mut passages = Vec::with_capacity(citations.len());
            for (citation, method) in citations.iter().zip(methods) {
                let Some(index) = citation.locator.chunk_index else { return Ok(None) };
                if citation.bot_id != owner || citation.document_id != id
                    || citation.document_revision != revision || !seen.insert(index) {
                    return Ok(None);
                }
                let Some(chunk) = statement.query_row(params![id.as_bytes(), index],
                    |row| read_chunk(row, id, 0.0)).optional()? else { return Ok(None) };
                if chunk.locator(&document) != citation.locator
                    || *method != CollaborationExtraction::from(chunk.extraction_method) {
                    return Ok(None);
                }
                passages.push(chunk.into_passage(&document));
            }
            Ok(Some(passages))
        })
    }

    /// A later search can reveal a competitor for an earlier marker even if
    /// no more markers fit. Compare at most two observations per matching
    /// owner. A second distinct document settles every same-owner conflict.
    pub(super) fn observe_source(&self, owner: Uuid, name: &str, document: Uuid, revision: i64) {
        let Ok(mut items) = self.retrieved.lock() else {
            return;
        };
        for item in items.values_mut() {
            item.competition = item
                .competition
                .max(item.competition_with(owner, name, document, revision));
        }
    }

    /// All hits for the observed name compete unless the user identified the
    /// owner. Even then the marker cannot choose between documents or revisions.
    pub(super) fn unique_source(
        &self,
        marker: Uuid,
        authored_owner: Option<Uuid>,
    ) -> Option<ReplyReference> {
        let items = self.retrieved.lock().ok()?;
        let selected = items.get(&marker)?;
        let ReplyReference::Source {
            link,
            document,
            revision,
            ..
        } = &selected.reference
        else {
            return None;
        };
        let competition = items
            .values()
            .map(|item| item.competition_with(link.bot_id, &link.bot_name, *document, *revision))
            .max()?;
        match competition {
            Competition::SameOwner => None,
            Competition::SameName if authored_owner != Some(link.bot_id) => None,
            _ => Some(selected.reference.clone()),
        }
    }

    fn lookup(&self, id: Uuid) -> Option<ReplyReference> {
        Some(self.retrieved.lock().ok()?.get(&id)?.reference.clone())
    }

    fn describe(&self, item: &mut Value, bot: Uuid, doc: &Document, chunk: &ChunkHit) {
        let locator = chunk.locator(doc);
        item["chunk_index"] = json!(locator.chunk_index);
        item["section_path"] = json!(locator.section_path);
        item["page_number"] = json!(locator.page_number);
        item["slide_number"] = json!(locator.slide_number);
        item["sheet"] = json!(locator.sheet);
        item["row_start"] = json!(locator.row_start);
        item["row_end"] = json!(locator.row_end);
        item["extraction_method"] = json!(chunk.extraction_method.as_str());
        if chunk.extraction_method == super::markdown::ExtractionMethod::Vlm {
            item["verification"] = json!(
                "Visual transcription can misread figures. Verify critical figures against the original image or explicitly warn that they are uncertain."
            );
        }
        item["citation"] = json!(self.issue(bot, doc, locator));
    }

    /// Call only with a locator obtained from the admitted read. Structured reads
    /// can supply a sheet and cell range without inventing a chunk index.
    pub(super) fn issue(
        &self,
        bot_id: Uuid,
        doc: &Document,
        locator: LibraryLocator,
    ) -> Option<String> {
        self.register(
            ReplyReference::Citation(citation(bot_id, doc, locator)),
            Competition::Unique,
        )
    }

    pub(super) fn issue_source(
        &self,
        reader: Uuid,
        document: Uuid,
        revision: i64,
        link: SourceLink,
        competition: Competition,
    ) -> Option<String> {
        self.register(
            ReplyReference::Source {
                link,
                reader,
                document,
                revision,
            },
            competition,
        )
    }

    fn register(&self, reference: ReplyReference, competition: Competition) -> Option<String> {
        let (marker, key) = match &reference {
            ReplyReference::Citation(_) => (MARKER, Uuid::new_v4()),
            ReplyReference::Source { link, .. } => (SOURCE, link.id),
        };
        let mut registry = self.retrieved.lock().ok()?;
        if registry.len() >= MAX_EVIDENCE {
            return None;
        }
        registry.insert(
            key,
            Retrieved {
                reference,
                competition,
            },
        );
        Some(format!("{marker}{key}]]"))
    }

    /// Resolve only complete markers, under the same Store lease as message publication.
    /// Unknown, foreign, removed and stale references never become clickable.
    pub(in crate::store) fn bind(
        &mut self,
        text: &mut String,
        bot: Uuid,
        main: &Connection,
        library: &mut Library,
    ) -> Result<()> {
        if !text.contains(MARKER) && !text.contains(SOURCE) {
            return Ok(());
        }
        let mut plain = String::with_capacity(text.len());
        let mut rest = text.as_str();
        let mut offset = 0;
        let mut pending = Vec::new();
        let mut sources = std::collections::HashSet::new();
        while let Some((before, suffix)) = rest.split_once("[[") {
            plain.push_str(before);
            offset += before.encode_utf16().count();
            let Some((marker, tail)) = [MARKER, SOURCE]
                .into_iter()
                .find_map(|marker| suffix.strip_prefix(&marker[2..]).map(|tail| (marker, tail)))
            else {
                plain.push_str("[[");
                offset += 2;
                rest = suffix;
                continue;
            };
            let Some((id, after)) = tail.split_at_checked(36).and_then(|(raw, suffix)| {
                Some((Uuid::parse_str(raw).ok()?, suffix.strip_prefix("]]")?))
            }) else {
                plain.push_str(marker);
                offset += marker.len();
                rest = tail;
                continue;
            };
            rest = after;
            if offset == 0 || pending.len() + self.bound.len() >= MAX_EVIDENCE {
                continue;
            }
            let reference = self.lookup(id);
            match reference {
                Some(ReplyReference::Citation(mut citation))
                    if marker == MARKER && citation.bot_id == bot =>
                {
                    citation.after_utf16 = u32::try_from(offset)?;
                    pending.push(citation);
                }
                Some(reference @ ReplyReference::Source { .. })
                    if marker == SOURCE
                        && sources.insert(id)
                        && reference.verified_source(bot, main, library)?.is_some() =>
                {
                    self.bound.push(reference);
                }
                _ => {}
            }
        }
        plain.push_str(rest);
        *text = plain;
        if !pending.is_empty() {
            let workspace = library.workspace.clone();
            library.access(main, bot, |db, _, _| {
                let mut checked = std::collections::HashSet::new();
                for citation in pending {
                    if let Some(workspace) = &workspace
                        && checked.insert(citation.document_id)
                    {
                        workspace.check(db, bot, Some(citation.document_id))?;
                    }
                    let id = citation.document_id;
                    if readable_document(db, bot, id, Some(citation.document_revision))?.is_none() {
                        continue;
                    }
                    if let Some(index) = citation.locator.chunk_index
                        && !db.query_row(
                            "SELECT EXISTS(SELECT 1 FROM document_chunks
                             WHERE document_id = ?1 AND chunk_index = ?2)",
                            params![id.as_bytes(), index],
                            |row| row.get::<_, bool>(0),
                        )?
                    {
                        continue;
                    }
                    self.bound.push(ReplyReference::Citation(citation));
                }
                Ok(())
            })?;
        }
        Ok(())
    }
}
