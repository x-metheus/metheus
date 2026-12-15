use std::sync::LazyLock;

use anyhow::Result;
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use regex::Regex;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::Store;

const HISTORY_PAGE_SIZE: usize = 50;
const LINK_PAGE_SIZE: usize = 5;
const BATCH_SIZE: usize = 64;

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchKind {
    #[default]
    Messages,
    Links,
}

struct Candidate {
    position: i64,
    bot: Uuid,
    message_id: i64,
    text: String,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct MessageSearchPage {
    pub items: Vec<MessageMatch>,
    pub next_before: Option<String>,
}

#[derive(Debug, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct MessageMatch {
    pub bot: Uuid,
    #[cfg_attr(feature = "specta", specta(type = specta_typescript::Number))]
    pub message_id: i64,
    pub snippet: String,
}

impl Store {
    /// Search visible conversation text, newest first. Raw history also contains private reports.
    pub async fn search_messages(
        &self,
        query: String,
        before: Option<i64>,
        kind: SearchKind,
    ) -> Result<MessageSearchPage> {
        self.search_messages_with(query, before, kind, || {}).await
    }

    async fn search_messages_with(
        &self,
        query: String,
        before: Option<i64>,
        kind: SearchKind,
        before_matching: impl FnOnce() + Send + 'static,
    ) -> Result<MessageSearchPage> {
        let page_size = match kind {
            SearchKind::Links => LINK_PAGE_SIZE,
            SearchKind::Messages => HISTORY_PAGE_SIZE,
        };
        let mut cursor = before.unwrap_or(i64::MAX);
        let mut items = Vec::new();
        let mut last_position = None;
        let mut hook = Some(before_matching);
        let pattern = regex::RegexBuilder::new(&regex::escape(&query))
            .case_insensitive(true)
            .build()?;
        loop {
            // Only hold the Store lease for one batch. Dropping this future stops further reads.
            let candidates = self
                .run(move |db| {
                    let mut statement = db.connection.prepare_cached(
                        "SELECT t.bot_id, m.id, t.position, m.text
                     FROM conversation_timeline t JOIN messages m ON m.id = t.message_id
                     WHERE t.position < ?1 AND t.kind = 'message' AND m.text <> ''
                       AND NOT EXISTS (SELECT 1 FROM card_responses r WHERE r.message_id = m.id)
                     ORDER BY t.position DESC LIMIT ?2",
                    )?;
                    let rows =
                        statement.query_map(rusqlite::params![cursor, BATCH_SIZE], |row| {
                            Ok(Candidate {
                                bot: Uuid::from_bytes(row.get(0)?),
                                message_id: row.get(1)?,
                                position: row.get(2)?,
                                text: row.get(3)?,
                            })
                        })?;
                    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
                })
                .await?;
            let Some(last) = candidates.last() else { break };
            cursor = last.position;
            let done = candidates.len() < BATCH_SIZE;
            let pattern = pattern.clone();
            let before_matching = hook.take();
            let hits = tokio::task::spawn_blocking(move || {
                if let Some(start) = before_matching {
                    start();
                }
                candidates
                    .into_iter()
                    .filter_map(|candidate| {
                        let snippet = match kind {
                            SearchKind::Links => matching_links(&candidate.text, &pattern)?,
                            SearchKind::Messages => {
                                let found = pattern.find(&candidate.text)?;
                                let start = candidate.text[..found.start()]
                                    .char_indices()
                                    .rev()
                                    .nth(31)
                                    .map_or(0, |(i, _)| i);
                                candidate.text[start..].chars().take(160).collect()
                            }
                        };
                        Some((
                            candidate.position,
                            MessageMatch {
                                bot: candidate.bot,
                                message_id: candidate.message_id,
                                snippet,
                            },
                        ))
                    })
                    .collect::<Vec<_>>()
            })
            .await?;
            for (position, hit) in hits {
                if items.len() == page_size {
                    return Ok(MessageSearchPage {
                        items,
                        next_before: last_position,
                    });
                }
                last_position = Some(position.to_string());
                items.push(hit);
            }
            if done {
                break;
            }
        }
        Ok(MessageSearchPage {
            items,
            next_before: None,
        })
    }
}

/// Keep all matching links together so pagination never splits a source message.
fn matching_links(text: &str, pattern: &Regex) -> Option<String> {
    static WEB: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("(?i)https?://").expect("web scheme"));
    if !WEB.is_match(text) {
        return None;
    }
    static BARE: LazyLock<Regex> = LazyLock::new(|| {
        // Chinese and Japanese prose often has no space before a URL.
        Regex::new(r#"(?i)(?-u:\b)https?://[^\s<>"'`，。！？、；（）「」]+"#)
            .expect("web link pattern")
    });
    let matches = |address: &str, label: &str| {
        (pattern.is_match(address) || pattern.is_match(label))
            && url::Url::parse(address).is_ok_and(|url| {
                matches!(url.scheme(), "http" | "https")
                    && url.has_host()
                    && url.username().is_empty()
                    && url.password().is_none()
            })
    };
    let mut links = Vec::new();
    let mut events = Parser::new(text);
    while let Some(event) = events.next() {
        match event {
            Event::Start(Tag::Link { dest_url, .. }) => {
                let mut label = String::new();
                for part in events.by_ref() {
                    match part {
                        Event::End(TagEnd::Link) => break,
                        Event::Text(value) | Event::Code(value) => label.push_str(&value),
                        _ => {}
                    }
                }
                if matches(&dest_url, &label) {
                    links.push(if label.is_empty() || label == dest_url.as_ref() {
                        dest_url.into_string()
                    } else {
                        format!("{label} · {dest_url}")
                    });
                }
            }
            Event::Text(value) => {
                for found in BARE.find_iter(&value) {
                    let address = found
                        .as_str()
                        .trim_end_matches(['.', ',', '!', '?', ';', ')', ']']);
                    if matches(address, "") {
                        links.push(address.to_owned());
                    }
                }
            }
            _ => {}
        }
    }
    (!links.is_empty()).then(|| links.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Role, insert_message, timeline};

    #[test]
    fn links_match_the_address_or_label_and_ignore_unrelated_prose() {
        let matching_link = |text: &str, query: &str| {
            super::matching_links(text, &Regex::new(&format!("(?i){query}")).unwrap())
        };
        let text = "See https://one.example/notes, then [周报](https://two.example/report).";
        assert_eq!(
            matching_link(text, "ONE").as_deref(),
            Some("https://one.example/notes")
        );
        assert_eq!(
            matching_link(text, "周报").as_deref(),
            Some("周报 · https://two.example/report")
        );
        assert_eq!(matching_link(text, "then"), None);
        assert_eq!(
            matching_link(text, "example").as_deref(),
            Some("https://one.example/notes\n周报 · https://two.example/report")
        );
        assert_eq!(
            matching_link("请看https://example.org/报告。", "报告").as_deref(),
            Some("https://example.org/报告")
        );
        assert_eq!(
            matching_link(
                "[account](https://user:auth@example.org) [local](file:///a)",
                ""
            ),
            None
        );
    }

    #[tokio::test]
    async fn message_commit_can_finish_while_search_matches_formatted_links() -> Result<()> {
        use tokio::{
            sync::oneshot,
            time::{Duration, timeout},
        };
        let file = tempfile::NamedTempFile::new()?;
        let store = Store::open(file.path())?;
        let bot = store.create_bot("Test".into()).await?.id;
        store
            .commit_reply(
                bot,
                Uuid::new_v4(),
                "[Quarterly **budget**](https://example.org)".into(),
                None,
                Default::default(),
            )
            .await?;
        let (started, wait) = oneshot::channel();
        let (resume, paused) = oneshot::channel();
        let search_store = store.clone();
        let search = tokio::spawn(async move {
            search_store
                .search_messages_with(
                    "quarterly budget".into(),
                    None,
                    SearchKind::Links,
                    move || {
                        started.send(()).unwrap();
                        let _ = paused.blocking_recv();
                    },
                )
                .await
        });
        let deadline = Duration::from_secs(5);
        timeout(deadline, wait).await??;
        let write = timeout(
            deadline,
            store.commit_reply(
                bot,
                Uuid::new_v4(),
                "Another reply".into(),
                None,
                Default::default(),
            ),
        )
        .await;
        resume.send(()).unwrap();
        write??;
        let hits = search.await??;
        assert_eq!(hits.items.len(), 1);
        assert_eq!(
            hits.items[0].snippet,
            "Quarterly budget · https://example.org"
        );
        Ok(())
    }

    #[tokio::test]
    async fn search_messages_pages_past_unrelated_links_even_after_new_arrivals() -> Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let store = Store::open(file.path())?;
        let bot = store.create_bot("Test".into()).await?.id;
        let add = move |count| {
            move |db: &mut super::super::Database| {
                let tx = db.connection.transaction()?;
                for _ in 0..count {
                    for text in ["[Report](https://example.org)", "Report https://other.org"] {
                        let id = insert_message(&tx, bot, Role::User, text)?;
                        timeline::insert_message(&tx, bot, id, true)?;
                    }
                }
                tx.commit()?;
                Ok(())
            }
        };
        store.run(add(LINK_PAGE_SIZE + 1)).await?;
        let first = store
            .search_messages("report".into(), None, SearchKind::Links)
            .await?;
        assert_eq!(first.items.len(), LINK_PAGE_SIZE);
        let before = first.next_before.unwrap().parse()?;
        store.run(add(1)).await?;
        let last = store
            .search_messages("report".into(), Some(before), SearchKind::Links)
            .await?;
        assert_eq!(last.items.len(), 1);
        assert!(last.items[0].message_id < first.items.last().unwrap().message_id);
        assert_eq!(last.next_before, None);

        store.run(add(HISTORY_PAGE_SIZE / 2)).await?;
        let history = store
            .search_messages("report".into(), None, SearchKind::Messages)
            .await?;
        assert_eq!(history.items.len(), HISTORY_PAGE_SIZE);
        let rest = store
            .search_messages(
                "report".into(),
                Some(history.next_before.unwrap().parse()?),
                SearchKind::Messages,
            )
            .await?;
        assert_eq!(rest.items.len(), (LINK_PAGE_SIZE + 2) * 2);
        assert_eq!(rest.next_before, None);
        Ok(())
    }

    #[tokio::test]
    async fn search_messages_only_returns_visible_literal_matches_across_bots() -> Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let store = Store::open(file.path())?;
        let a = store.create_bot("A".into()).await?.id;
        let b = store.create_bot("B".into()).await?.id;
        let id = store
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let first = insert_message(&tx, a, Role::User, "查找 50%_Done")?;
                timeline::insert_message(&tx, a, first, true)?;
                let other = insert_message(&tx, a, Role::User, "查找 500 Done")?;
                timeline::insert_message(&tx, a, other, true)?;
                let last = insert_message(
                    &tx,
                    b,
                    Role::Assistant,
                    &format!("{}查找 50%_done", "长".repeat(300)),
                )?;
                timeline::insert_message(&tx, b, last, true)?;
                insert_message(&tx, a, Role::Assistant, "private 查找 50%_done")?;
                tx.commit()?;
                Ok(last)
            })
            .await?;
        let hits = store
            .search_messages("查找 50%_done".into(), None, SearchKind::Messages)
            .await?
            .items;
        assert_eq!(hits.len(), 2);
        assert_eq!((hits[0].bot, hits[0].message_id), (b, id));
        assert!(hits[0].snippet.ends_with("查找 50%_done"));
        assert!(hits[0].snippet.chars().count() <= 160);
        assert_eq!(hits[1].bot, a);
        Ok(())
    }
}
