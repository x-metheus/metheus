use std::sync::LazyLock;

use anyhow::Result;
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use regex::Regex;
use serde::Serialize;
use uuid::Uuid;

use super::Store;

const HISTORY_PAGE_SIZE: usize = 50;
const LINK_PAGE_SIZE: usize = 5;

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
        links_only: bool,
    ) -> Result<MessageSearchPage> {
        self.run(move |db| {
            let mut statement = db.connection.prepare_cached(
                "SELECT t.bot_id, m.id, t.position,
                        CASE WHEN ?3 THEN m.text ELSE
                            substr(m.text, max(1, instr(lower(m.text), lower(?1)) - 32), 160) END
                 FROM conversation_timeline t JOIN messages m ON m.id = t.message_id
                 WHERE t.position < ?2 AND t.kind = 'message' AND m.text <> ''
                   AND instr(lower(m.text), lower(?1)) > 0
                   AND (NOT ?3 OR instr(lower(m.text), 'http') > 0)
                   AND NOT EXISTS (SELECT 1 FROM card_responses r WHERE r.message_id = m.id)
                 ORDER BY t.position DESC",
            )?;
            let mut rows = statement.query(rusqlite::params![
                query,
                before.unwrap_or(i64::MAX),
                links_only
            ])?;
            let page_size = if links_only {
                LINK_PAGE_SIZE
            } else {
                HISTORY_PAGE_SIZE
            };
            let mut items = Vec::new();
            let mut last_position = None;
            while let Some(row) = rows.next()? {
                let text = row.get_ref(3)?.as_str()?;
                let snippet = if links_only {
                    let Some(link) = matching_link(text, &query) else {
                        continue;
                    };
                    link.chars().take(240).collect()
                } else {
                    text.to_owned()
                };
                // Look ahead one matching message. Nonmatching links never consume a slot.
                if items.len() == page_size {
                    return Ok(MessageSearchPage {
                        items,
                        next_before: last_position,
                    });
                }
                last_position = Some(row.get::<_, i64>(2)?.to_string());
                items.push(MessageMatch {
                    bot: Uuid::from_bytes(row.get(0)?),
                    message_id: row.get(1)?,
                    snippet,
                });
            }
            Ok(MessageSearchPage {
                items,
                next_before: None,
            })
        })
        .await
    }
}

/// One result per source message. Prefer the matching link over surrounding prose.
fn matching_link(text: &str, query: &str) -> Option<String> {
    static BARE: LazyLock<Regex> = LazyLock::new(|| {
        // Chinese and Japanese prose often has no space before a URL.
        Regex::new(r#"(?i)(?-u:\b)https?://[^\s<>"'`，。！？、；（）「」]+"#)
            .expect("web link pattern")
    });
    let term = query.to_ascii_lowercase();
    let matches = |address: &str, label: &str| {
        (address.to_ascii_lowercase().contains(&term) || label.to_ascii_lowercase().contains(&term))
            && url::Url::parse(address).is_ok_and(|url| {
                matches!(url.scheme(), "http" | "https")
                    && url.has_host()
                    && url.username().is_empty()
                    && url.password().is_none()
            })
    };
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
                    return Some(if label.is_empty() || label == dest_url.as_ref() {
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
                        return Some(address.to_owned());
                    }
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Role, insert_message, timeline};

    #[test]
    fn links_match_the_address_or_label_and_ignore_unrelated_prose() {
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
        let first = store.search_messages("report".into(), None, true).await?;
        assert_eq!(first.items.len(), LINK_PAGE_SIZE);
        let before = first.next_before.unwrap().parse()?;
        store.run(add(1)).await?;
        let last = store
            .search_messages("report".into(), Some(before), true)
            .await?;
        assert_eq!(last.items.len(), 1);
        assert!(last.items[0].message_id < first.items.last().unwrap().message_id);
        assert_eq!(last.next_before, None);

        store.run(add(HISTORY_PAGE_SIZE / 2)).await?;
        let history = store.search_messages("report".into(), None, false).await?;
        assert_eq!(history.items.len(), HISTORY_PAGE_SIZE);
        let rest = store
            .search_messages(
                "report".into(),
                Some(history.next_before.unwrap().parse()?),
                false,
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
            .search_messages("查找 50%_done".into(), None, false)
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
