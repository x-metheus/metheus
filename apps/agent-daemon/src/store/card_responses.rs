//! Admission and persistence for Card Responses.

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use super::{Message, Role, Store};
use crate::cards::{CardLink, CardPart, CardResponse, QuestionAnswer, SingleSelection, actions};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Submission {
    pub(super) request_id: Uuid,
    card: CardLink,
    selection: Option<SingleSelection>,
    answers: Option<Vec<QuestionAnswer>>,
    action: Option<actions::ActionSubmission>,
}

pub(crate) enum Rejection {
    NotFound,
    Closed,
    InvalidSelection(String),
}

pub(super) fn initialize(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS card_responses (
             message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
             bot_id BLOB NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
             request_id BLOB NOT NULL,
             response TEXT NOT NULL,
             UNIQUE (bot_id, request_id)
         );",
    )
}

pub(super) fn read_json<T: DeserializeOwned>(
    row: &Row<'_>,
    index: usize,
) -> rusqlite::Result<Option<T>> {
    let value = row.get_ref(index)?;
    value
        .as_str_or_null()?
        .map(|json| {
            serde_json::from_str(json).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(index, value.data_type(), Box::new(error))
            })
        })
        .transpose()
}

pub(super) fn read_cards(
    row: &Row<'_>,
    index: usize,
    message_id: i64,
) -> rusqlite::Result<Option<Vec<CardPart>>> {
    match read_json(row, index) {
        Err(error @ rusqlite::Error::FromSqlConversionFailure(..)) => {
            tracing::warn!(message_id, %error, "ignoring unreadable message cards");
            Ok(None)
        }
        result => result,
    }
}

impl Store {
    pub(crate) async fn requires_card_credential_approval(
        &self,
        bot: Uuid,
        source: Option<i64>,
        delegated: Option<String>,
    ) -> anyhow::Result<bool> {
        self.run(move |db| {
            // A root call without an authored source may be continuing a delegated report.
            let mut query = db.connection.prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM card_responses c WHERE c.bot_id = ?1
                   AND (c.message_id = ?2 OR (?2 IS NULL AND EXISTS(
                       SELECT 1 FROM conversation_delegations d
                        WHERE d.bot_id = c.bot_id AND d.message_id = c.message_id
                          AND (?3 IS NULL OR d.agent = ?3)))))",
            )?;
            Ok(query.query_row(params![bot.as_bytes(), source, delegated], |row| row.get(0))?)
        })
        .await
    }
}

pub(super) fn receipt(
    db: &Connection,
    bot: Uuid,
    request_id: Uuid,
) -> rusqlite::Result<Option<Message>> {
    db.prepare_cached(&format!(
        "SELECT {} FROM card_responses r JOIN messages m ON m.id = r.message_id
         WHERE r.bot_id = ?1 AND r.request_id = ?2",
        Message::COLUMNS,
    ))?
    .query_row(
        params![bot.as_bytes(), request_id.as_bytes()],
        Message::read,
    )
    .optional()
}

pub(super) fn resolve(
    db: &Connection,
    bot: Uuid,
    submitted: Submission,
) -> rusqlite::Result<Result<CardResponse, Rejection>> {
    let card = db
        .prepare_cached(
            "SELECT c.cards, t.settled OR EXISTS (
                 SELECT 1 FROM messages u WHERE u.bot_id = m.bot_id AND u.id > m.id AND u.role = ?4
             )
             FROM message_cards c JOIN messages m ON m.id = c.message_id
             JOIN conversation_timeline t ON t.message_id = m.id
             WHERE m.bot_id = ?1 AND m.id = ?2 AND m.role = ?3",
        )?
        .query_row(
            params![
                bot.as_bytes(),
                submitted.card.message_id,
                Role::Assistant as i64,
                Role::User as i64,
            ],
            |row| {
                Ok((
                    read_cards(row, 0, submitted.card.message_id)?.unwrap_or_default(),
                    row.get::<_, bool>(1)?,
                ))
            },
        )
        .optional()?;
    let Some((cards, closed)) = card else {
        return Ok(Err(Rejection::NotFound));
    };
    let Some(card) = cards
        .into_iter()
        .find(|card| card.id() == submitted.card.card_id && card.is_interactive())
    else {
        return Ok(Err(Rejection::NotFound));
    };
    // Admission serializes this check with inserting a user message and closing the Timeline item.
    if closed {
        return Ok(Err(Rejection::Closed));
    }
    let response = match (
        card,
        submitted.selection,
        submitted.answers,
        submitted.action,
    ) {
        (CardPart::Question { form, .. }, Some(selection), None, None) => form
            .respond_to_single(submitted.card, selection)
            .map_err(str::to_owned),
        (CardPart::Question { form, .. }, None, Some(answers), None) => {
            form.respond(submitted.card, answers).map_err(str::to_owned)
        }
        (CardPart::BotCard { messages, .. }, None, None, Some(action)) => {
            actions::respond(submitted.card, action, &messages)
        }
        _ => Err("Provide the response offered by the card.".into()),
    };
    Ok(response.map_err(Rejection::InvalidSelection))
}
