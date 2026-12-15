//! Exact evidence shares the Conversation boundary with Recall search, never its ranking.

use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;
use uuid::Uuid;

use super::{Role, Store};
use crate::cards::{CardPart, CardResponse};
use crate::recall::{ActionEvidence, CardEvidence, CardRead, Outcome, RecallScope};

/// Compare again under the writer transaction. A revision staged by an earlier
/// Turn cannot replace a newer surface, even if both read the same head.
pub(super) fn replace(tx: &Transaction<'_>, bot: Uuid, card: &CardPart) -> Result<()> {
    let (id, revision, withdrawing) = match card {
        CardPart::BotCard { id, revision, .. } => (id, revision, false),
        CardPart::Withdrawn { id, revision, .. } => (id, revision, true),
        CardPart::Question { .. } => anyhow::bail!("Only Bot Cards can be refreshed"),
    };
    ensure!(*revision > 1);
    let (message_id, index): (i64, i64) = tx.prepare_cached(
        "SELECT s.message_id, c.key FROM bot_card_sources s
         JOIN conversation_timeline t ON t.message_id = s.message_id
         JOIN message_cards m ON m.message_id = s.message_id, json_each(m.cards) c
         WHERE s.card_id = ?1 AND t.bot_id = ?2 AND c.value ->> 'id' = s.card_id
           AND c.value ->> 'kind' = 'bot_card' AND c.value ->> 'revision' = ?3 AND s.reread_required = 0"
    )?.query_row(params![id.to_string(), bot.as_bytes(), revision - 1], |row| {
        Ok((row.get(0)?, row.get(1)?))
    })?;
    // The archive trigger must see the old surface and all of its requests.
    tx.execute(
        "UPDATE message_cards SET cards = json_set(cards, ?1, json(?2)) WHERE message_id = ?3",
        params![
            format!("$[{index}]"),
            serde_json::to_string(card)?,
            message_id
        ],
    )?;
    // Preserve receipts and skipped keys across removal and reappearance.
    // A repeatable receipt can become final, but a settled key cannot reopen.
    tx.execute(
        "DELETE FROM card_requests WHERE message_id = ?1 AND card_id = ?2
         AND (?3 OR (skipped = 0 AND response_id IS NULL))",
        params![message_id, id.as_bytes(), withdrawing],
    )?;
    let mut insert = tx.prepare_cached(
        "INSERT INTO card_requests (message_id, card_id, group_id, item_key, blocking, repeatable)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(message_id, card_id, group_id, item_key) DO UPDATE SET
             blocking = excluded.blocking, repeatable = excluded.repeatable
         WHERE card_requests.repeatable = 1 AND card_requests.skipped = 0",
    )?;
    for request in card.requests() {
        insert.execute(params![
            message_id,
            id.as_bytes(),
            request.group_id.unwrap_or_default(),
            request.item_key.unwrap_or_default(),
            request.blocking,
            request.repeatable
        ])?;
    }
    super::timeline::publish_card_states(tx, bot, message_id)
}

#[derive(Deserialize)]
struct Request {
    group_id: String,
    item_key: Option<String>,
    repeatable: i64,
    blocking: i64,
    skipped: i64,
    response_id: Option<i64>,
}

impl Store {
    pub(crate) async fn require_card_reread(
        &self,
        scope: RecallScope,
        card_id: Uuid,
    ) -> Result<()> {
        self.with_connection(move |db| {
            let changed = db.execute(
                "UPDATE bot_card_sources SET reread_required = 1 WHERE card_id = ?1
                 AND EXISTS (SELECT 1 FROM conversation_messages m WHERE m.id = bot_card_sources.message_id
                 AND m.bot_id = ?2 AND m.id <= ?3 AND m.role = ?4)",
                params![card_id.to_string(), scope.bot_id.as_bytes(), scope.through, Role::Assistant as i64],
            )?;
            ensure!(changed == 1);
            Ok(())
        }).await
    }

    pub(crate) async fn recall_card(
        &self,
        scope: RecallScope,
        card_id: Uuid,
        revision: Option<u32>,
        purpose: CardRead,
    ) -> Result<Option<CardEvidence>> {
        let zone = self.message_time_zone();
        self.with_connection(move |db| {
            let bot = scope.bot_id.as_bytes();
            let found = db
                .prepare_cached(
                    "WITH source AS (
                    SELECT s.message_id, s.card_id, s.reread_required, m.created_at FROM bot_card_sources s
                    JOIN conversation_messages m ON m.id = s.message_id
                    WHERE s.card_id = ?1 AND m.bot_id = ?2 AND m.id <= ?3 AND m.role = ?4
                 )
                 SELECT s.message_id, c.value, coalesce((
                     SELECT actions FROM bot_card_actions WHERE message_id = s.message_id
                         AND card_key = replace(s.card_id, '-', '')
                 ), '[]'), s.reread_required, s.created_at FROM source s JOIN message_cards m ON s.message_id = m.message_id,
                     json_each(m.cards) c
                 WHERE c.value ->> 'id' = s.card_id AND (?5 IS NULL OR c.value ->> 'revision' = ?5)
                 UNION ALL
                 SELECT s.message_id, r.card, r.actions, 0, s.created_at FROM source s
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
                            row.get::<_, bool>(3)?,
                            super::message_time(row, 4)?,
                        ))
                    },
                )
                .optional()?;
            let Some((message_id, content, actions, reread_required, created_at)) = found else {
                return Ok(None);
            };
            let card: CardPart = serde_json::from_str(&content)?;
            ensure!(
                matches!(&card, CardPart::BotCard { id, revision: actual, .. }
                | CardPart::Withdrawn { id, revision: actual, .. }
                if *id == card_id && revision.is_none_or(|requested| requested == *actual))
            );
            // Receipts outlive removed actions. Compare against this exact revision,
            // including its original row keys, even when reading an archived card.
            let offered: std::collections::HashSet<_> = card.requests().into_iter()
                .map(|request| (request.group_id, request.item_key)).collect();
            let mut evidence = Vec::new();
            for request in serde_json::from_str::<Vec<Request>>(&actions)? {
                let repeatable = request.repeatable != 0;
                let response_id = match request.response_id {
                    Some(id) if id <= scope.through => Some(id),
                    // A new repeat may have replaced the last feedback in this very turn.
                    Some(_) if repeatable => db
                        .prepare_cached(
                            "SELECT message_id FROM card_responses WHERE bot_id = ?1
                         AND message_id > ?2 AND message_id <= ?3
                         AND json_extract(response, '$.card.cardId') = ?4
                         AND json_extract(response, '$.selection.groupId') = ?5
                         AND json_extract(response, '$.selection.itemKey') IS ?6
                         ORDER BY message_id DESC LIMIT 1",
                        )?
                        .query_row(
                            params![
                                bot,
                                message_id,
                                scope.through,
                                card_id.to_string(),
                                request.group_id,
                                request.item_key
                            ],
                            |row| row.get(0),
                        )
                        .optional()?,
                    _ => None,
                };
                let outcome = if let Some(id) = response_id {
                    let json: String = db.prepare_cached(
                        "SELECT response FROM card_responses WHERE message_id = ?1 AND bot_id = ?2",
                    )?.query_row(params![id, bot], |row| row.get(0))?;
                    let response: CardResponse = serde_json::from_str(&json)?;
                    ensure!(
                        response.card.message_id == message_id
                            && response.card.card_id == card_id
                            && response.group_id() == Some(request.group_id.as_str())
                            && request
                                .item_key
                                .as_deref()
                                .is_none_or(|key| response.item_key() == Some(key))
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
                let available = request.skipped == 0 && (repeatable || response_id.is_none())
                    && offered.contains(&(Some(request.group_id.as_str()), request.item_key.as_deref()));
                evidence.push(ActionEvidence {
                    group_id: request.group_id,
                    item_key: request.item_key,
                    blocking: request.blocking != 0,
                    repeatable,
                    available,
                    outcome,
                });
            }
            // Only the live branch of the query can return a set flag. A historical
            // revision or an internal validation read must leave the conflict intact.
            if reread_required && matches!(purpose, CardRead::Recall) {
                db.execute(
                    "UPDATE bot_card_sources SET reread_required = 0 WHERE card_id = ?1",
                    [card_id.to_string()],
                )?;
            }
            Ok(Some(CardEvidence {
                reread_required: reread_required && matches!(purpose, CardRead::Refresh),
                bot_id: scope.bot_id,
                message_id,
                created_at: super::local_time(created_at, zone),
                card,
                actions: evidence,
            }))
        })
        .await
    }
}
