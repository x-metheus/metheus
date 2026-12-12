//! Exact evidence shares the Conversation boundary with Recall search, never its ranking.

use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;
use uuid::Uuid;

use super::{Role, Store};
use crate::cards::{CardPart, CardResponse};
use crate::recall::{ActionEvidence, CardEvidence, Outcome, RecallScope};

#[derive(Deserialize)]
struct Request {
    blocking: i64,
    skipped: i64,
    response_id: Option<i64>,
}

impl Store {
    pub(crate) async fn recall_card(
        &self,
        scope: RecallScope,
        card_id: Uuid,
        revision: Option<u32>,
    ) -> Result<Option<CardEvidence>> {
        self.with_connection(move |db| {
            let bot = scope.bot_id.as_bytes();
            let found = db
                .prepare_cached(
                    "WITH source AS (
                    SELECT s.message_id, s.card_id FROM bot_card_sources s
                    JOIN conversation_messages m ON m.id = s.message_id
                    WHERE s.card_id = ?1 AND m.bot_id = ?2 AND m.id <= ?3 AND m.role = ?4
                 )
                 SELECT s.message_id, c.value, coalesce((
                     SELECT actions FROM bot_card_actions WHERE message_id = s.message_id
                         AND card_key = replace(s.card_id, '-', '')
                 ), '[]') FROM source s JOIN message_cards m ON s.message_id = m.message_id,
                     json_each(m.cards) c
                 WHERE c.value ->> 'id' = s.card_id AND (?5 IS NULL OR c.value ->> 'revision' = ?5)
                 UNION ALL
                 SELECT s.message_id, r.card, r.actions FROM source s
                 JOIN bot_card_revisions r ON r.card_id = s.card_id WHERE r.revision = ?5",
                )?
                .query_row(
                    params![
                        card_id.to_string(),
                        bot,
                        scope.through,
                        Role::Assistant as i64,
                        revision
                    ],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    },
                )
                .optional()?;
            let Some((message_id, content, actions)) = found else {
                return Ok(None);
            };
            let card: CardPart = serde_json::from_str(&content)?;
            ensure!(
                matches!(&card, CardPart::BotCard { id, revision: actual, .. }
                if *id == card_id && revision.is_none_or(|requested| requested == *actual))
            );
            let mut evidence = Vec::new();
            for request in serde_json::from_str::<Vec<Request>>(&actions)? {
                let outcome = if let Some(id) =
                    request.response_id.filter(|id| *id <= scope.through)
                {
                    let json: String = db.prepare_cached(
                        "SELECT response FROM card_responses WHERE message_id = ?1 AND bot_id = ?2",
                    )?.query_row(params![id, bot], |row| row.get(0))?;
                    let response: CardResponse = serde_json::from_str(&json)?;
                    ensure!(
                        response.card.message_id == message_id && response.card.card_id == card_id
                    );
                    Outcome::Accepted {
                        message_id: id,
                        response: Box::new(response),
                    }
                } else if request.skipped != 0 {
                    Outcome::Skipped
                } else {
                    Outcome::Pending
                };
                evidence.push(ActionEvidence {
                    blocking: request.blocking != 0,
                    outcome,
                });
            }
            Ok(Some(CardEvidence {
                bot_id: scope.bot_id,
                message_id,
                card,
                actions: evidence,
            }))
        })
        .await
    }
}
