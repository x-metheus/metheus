//! Admission and persistence for Card Responses.

use metheus_protocol::Problem;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use super::{Message, Role, Store};
use crate::cards::response::ValidationError;
use crate::cards::{CardLink, CardPart, CardResponse, QuestionAnswer, SingleSelection, actions};

#[derive(Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Submission {
    pub(super) request_id: Uuid,
    card: CardLink,
    selection: Option<SingleSelection>,
    answers: Option<Vec<QuestionAnswer>>,
    action: Option<Box<actions::ActionSubmission>>,
}

impl Submission {
    pub(super) fn fingerprint(&self, db: &Connection) -> anyhow::Result<[u8; 32]> {
        super::recovery::card_request_fingerprint(db, serde_json::to_value(self)?)
    }

    pub(super) fn revision(&self) -> Option<u32> {
        self.action
            .as_deref()
            .map(actions::ActionSubmission::revision)
    }
}

pub enum Rejection {
    RequestConflict,
    NotFound,
    Closed,
    InvalidSelection(ValidationError),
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
    pub async fn requires_card_credential_approval(
        &self,
        bot: Uuid,
        source: Option<i64>,
        delegated: Option<super::work::SubagentId>,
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
) -> rusqlite::Result<Option<(Message, Option<[u8; 32]>)>> {
    db.prepare_cached(&format!(
        "SELECT {}, r.request_fingerprint FROM card_responses r JOIN messages m ON m.id = r.message_id
         WHERE r.bot_id = ?1 AND r.request_id = ?2",
        Message::COLUMNS,
    ))?
    .query_row(
        params![bot.as_bytes(), request_id.as_bytes()],
        |row| Ok((Message::read(row)?, row.get("request_fingerprint")?)),
    )
    .optional()
}

fn displayed_card(
    db: &Connection,
    current: &CardPart,
    revision: u32,
    component: &str,
    item_key: Option<&str>,
) -> rusqlite::Result<Result<CardPart, ValidationError>> {
    let archived = db
        .prepare_cached("SELECT card FROM bot_card_revisions WHERE card_id = ?1 AND revision = ?2")?
        .query_row(params![current.id().to_string(), revision], |row| {
            row.get::<_, String>(0)
        })
        .optional()?;
    let Some(displayed) = archived.and_then(|json| serde_json::from_str::<CardPart>(&json).ok())
    else {
        return Ok(Err(actions::changed()));
    };
    if !matches!(&displayed, CardPart::BotCard { id, revision: found, .. } if *id == current.id() && *found == revision)
    {
        return Ok(Err(actions::changed()));
    }
    Ok(actions::revalidate(&displayed, current, component, item_key).map(|()| displayed))
}

pub(super) fn resolve(
    db: &Connection,
    bot: Uuid,
    submitted: Submission,
) -> rusqlite::Result<Result<CardResponse, Rejection>> {
    let card = db
        .prepare_cached(
            "SELECT c.cards FROM message_cards c JOIN messages m ON m.id = c.message_id
             WHERE m.bot_id = ?1 AND m.id = ?2 AND m.role = ?3",
        )?
        .query_row(
            params![
                bot.as_bytes(),
                submitted.card.message_id,
                Role::Assistant as i64,
            ],
            |row| read_cards(row, 0, submitted.card.message_id),
        )
        .optional()?;
    let Some(cards) = card.flatten() else {
        return Ok(Err(Rejection::NotFound));
    };
    let Some(mut card) = cards
        .into_iter()
        .find(|card| card.id() == submitted.card.card_id && card.is_interactive())
    else {
        return Ok(Err(Rejection::NotFound));
    };
    if let (CardPart::BotCard { revision, .. }, Some(action)) = (&card, submitted.action.as_deref())
        && *revision != action.revision()
    {
        card = match displayed_card(
            db,
            &card,
            action.revision(),
            action.component_id(),
            action.item_key(),
        )? {
            Ok(displayed) => displayed,
            Err(error) => return Ok(Err(Rejection::InvalidSelection(error))),
        };
    }
    // The committed button selects the decision. A client cannot nominate another group.
    let rule = match &mut card {
        CardPart::Question { .. } => None,
        CardPart::BotCard { responses, .. } => {
            let component = submitted
                .action
                .as_deref()
                .map(actions::ActionSubmission::component_id);
            let Some(index) = responses
                .iter()
                .position(|rule| Some(rule.component_id.as_str()) == component)
            else {
                return Ok(Err(Rejection::InvalidSelection(ValidationError::new(
                    Problem::CardActionUnavailable,
                    "Provide the action offered by the Bot Card.",
                ))));
            };
            Some(responses.swap_remove(index))
        }
    };
    // Admission serializes this check with settling the selected request and recording work.
    // Single-use groups share the empty scope even when a keyed button is chosen.
    let item_key = submitted
        .action
        .as_deref()
        .and_then(actions::ActionSubmission::item_key);
    let available: Option<bool> = db
        .prepare_cached(
            "SELECT skipped = 0 AND (response_id IS NULL OR repeatable = 1)
             FROM card_requests WHERE message_id = ?1 AND card_id = ?2
             AND group_id = ?3 AND item_key IN ('', ?4)",
        )?
        .query_row(
            params![
                submitted.card.message_id,
                submitted.card.card_id.as_bytes(),
                rule.as_ref().map_or("", |rule| rule.group_id.as_str()),
                item_key
            ],
            |row| row.get(0),
        )
        .optional()?;
    let Some(available) = available else {
        return Ok(Err(
            Rejection::InvalidSelection(actions::unavailable_item()),
        ));
    };
    if !available {
        return Ok(Err(Rejection::Closed));
    }
    let response = match (
        card,
        rule,
        submitted.selection,
        submitted.answers,
        submitted.action,
    ) {
        (CardPart::Question { form, .. }, None, Some(selection), None, None) => {
            form.respond_to_single(submitted.card, selection)
        }
        (CardPart::Question { form, .. }, None, None, Some(answers), None) => {
            form.respond(submitted.card, answers)
        }
        (
            CardPart::BotCard {
                messages, revision, ..
            },
            Some(rule),
            None,
            None,
            Some(action),
        ) => actions::respond(submitted.card, *action, &rule, revision, &messages),
        (CardPart::Question { .. }, ..) => Err(ValidationError::new(
            Problem::QuestionResponseMismatch,
            "Provide an answer in the format offered by the Bot Question.",
        )),
        (CardPart::BotCard { .. }, ..) => Err(ValidationError::new(
            Problem::CardActionUnavailable,
            "Provide the action offered by the Bot Card.",
        )),
    };
    Ok(response.map_err(Rejection::InvalidSelection))
}
