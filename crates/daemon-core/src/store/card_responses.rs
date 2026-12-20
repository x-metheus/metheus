//! Admission and persistence for Card Responses.

use metheus_protocol::Problem;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use super::{Receipt, Role, Store};
use crate::cards::decisions::ActionLifetime;
use crate::cards::response::ValidationError;
use crate::cards::{
    AuthorizationContext, AuthorizedOperation, CardAuthorizationSource, CardLink, CardPart,
    CardResponse, QuestionAnswer, SingleSelection, actions,
};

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
    pub async fn record_card_operation(
        &self,
        response_message_id: i64,
        operation: AuthorizedOperation,
        executed: bool,
    ) -> anyhow::Result<()> {
        self.run(move |db| {
            let Some(context) = db
                .connection
                .query_row(
                    "SELECT context FROM card_authorization_contexts WHERE message_id = ?1",
                    [response_message_id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .map(|data| serde_json::from_str::<AuthorizationContext>(&data))
                .transpose()?
            else {
                return Ok(());
            };
            if !context.has_scope() {
                return Ok(());
            }
            db.connection.execute(
                "INSERT INTO card_authorization_operations
                    (response_message_id, operation, resource, state)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(response_message_id, operation, resource)
                 DO UPDATE SET state = excluded.state",
                params![
                    response_message_id,
                    operation.operation,
                    operation.resource.unwrap_or_default(),
                    if executed { "executed" } else { "pending" },
                ],
            )?;
            Ok(())
        })
        .await
    }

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
) -> rusqlite::Result<Option<(Receipt, Option<[u8; 32]>)>> {
    db.prepare_cached(
        "SELECT c.message_id, c.response, c.request_fingerprint, a.context
         FROM card_responses c
         LEFT JOIN card_authorization_contexts a ON a.message_id = c.message_id
         WHERE c.bot_id = ?1 AND c.request_id = ?2",
    )?
    .query_row(params![bot.as_bytes(), request_id.as_bytes()], |row| {
        let response = read_json(row, 1)?.ok_or(rusqlite::Error::InvalidQuery)?;
        let context =
            read_json::<AuthorizationContext>(row, 3)?.ok_or(rusqlite::Error::InvalidQuery)?;
        if context.version != crate::cards::AUTHORIZATION_CONTEXT_VERSION {
            return Err(rusqlite::Error::InvalidQuery);
        }
        Ok((
            Receipt::from_card_response(row.get(0)?, response),
            row.get(2)?,
        ))
    })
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

fn current_card(db: &Connection, bot: Uuid, link: CardLink) -> rusqlite::Result<Option<CardPart>> {
    let cards = db
        .prepare_cached(
            "SELECT c.cards FROM message_cards c JOIN messages m ON m.id = c.message_id
             WHERE m.bot_id = ?1 AND m.id = ?2 AND m.role = ?3",
        )?
        .query_row(
            params![bot.as_bytes(), link.message_id, Role::Assistant as i64,],
            |row| read_cards(row, 0, link.message_id),
        )
        .optional()?;
    Ok(cards
        .flatten()
        .and_then(|cards| cards.into_iter().find(|card| card.id() == link.card_id)))
}

/// An accepted answer is already settled. Recheck its meaning, never its
/// eligibility to be submitted again. Recovery can assign work to a new Turn.
pub(super) fn work_is_current(db: &Connection, bot: Uuid, turn: Uuid) -> anyhow::Result<bool> {
    let mut inputs = db.prepare_cached(
        "SELECT r.response, r.displayed_revision FROM conversation_work w
         JOIN card_responses r ON r.message_id = w.message_id
         WHERE r.bot_id = ?1 AND w.turn_id = ?2 AND w.status IN ('running','waiting')
         AND r.displayed_revision IS NOT NULL",
    )?;
    let mut rows = inputs.query(params![bot.as_bytes(), turn.as_bytes()])?;
    while let Some(row) = rows.next()? {
        let Some(response) = read_json::<CardResponse>(row, 0)? else {
            return Ok(false);
        };
        let displayed: u32 = row.get(1)?;
        let Some(current @ CardPart::BotCard { revision, .. }) =
            current_card(db, bot, response.card)?
        else {
            return Ok(false);
        };
        let crate::cards::Selection::Action(action) = response.selection else {
            return Ok(false);
        };
        if revision != displayed
            && displayed_card(
                db,
                &current,
                displayed,
                action.component_id.as_str(),
                action.item_key.as_deref(),
            )?
            .is_err()
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) struct Resolved {
    pub response: CardResponse,
    pub authorization_scope: Option<crate::cards::AuthorizationScope>,
    pub card_revision: u32,
    // A group-wide choice can still carry a selected record in the receipt.
    pub request_key: Option<String>,
}

pub(super) fn authorization_context(
    db: &Connection,
    bot: Uuid,
    request_id: Uuid,
    message_id: i64,
    resolved: &Resolved,
) -> rusqlite::Result<AuthorizationContext> {
    let authorization_revision = db.query_row(
        "SELECT coalesce((SELECT revision FROM bot_approval_settings WHERE singleton = 1), 0)",
        [],
        |row| row.get(0),
    )?;
    let source = CardAuthorizationSource {
        card_id: resolved.response.card.card_id,
        card_revision: resolved.card_revision,
        response_id: request_id,
        source_message_id: resolved.response.card.message_id,
    };
    Ok(AuthorizationContext::from_scope(
        resolved.authorization_scope.as_ref(),
        bot,
        message_id,
        source,
        authorization_revision,
    ))
}

pub(super) fn resolve(
    db: &Connection,
    bot: Uuid,
    submitted: Submission,
) -> rusqlite::Result<Result<Resolved, Rejection>> {
    let Some(mut card) = current_card(db, bot, submitted.card)? else {
        return Ok(Err(Rejection::NotFound));
    };
    let authorization_scope = match card.authorization_scope() {
        Some(scope) => {
            if let Err(reason) = scope.validate() {
                return Ok(Err(Rejection::InvalidSelection(ValidationError::new(
                    Problem::CardDefinitionInvalid,
                    reason,
                ))));
            }
            Some(scope.clone())
        }
        None => None,
    };
    let card_revision = card.authorization_revision();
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
    let (rule, request_key) = match &card {
        CardPart::Withdrawn { .. } => return Ok(Err(Rejection::Closed)),
        CardPart::Question { .. } => (None, None),
        CardPart::BotCard { responses, .. } => {
            let offered = card.requests();
            if offered.is_empty() {
                return Ok(Err(Rejection::NotFound));
            }
            let action = submitted.action.as_deref();
            let component = action.map(actions::ActionSubmission::component_id);
            let Some(rule) = responses
                .iter()
                .find(|rule| Some(rule.component_id.as_str()) == component)
            else {
                return Ok(Err(Rejection::InvalidSelection(ValidationError::new(
                    Problem::CardActionUnavailable,
                    "Provide the action offered by the Bot Card.",
                ))));
            };
            // A single-use alternative may select a row while settling the whole
            // group. Missing keys on keyed groups must never select an old receipt.
            let key = match rule.lifetime {
                ActionLifetime::SingleUse => None,
                _ => action.and_then(actions::ActionSubmission::item_key),
            };
            let Some(request) = offered.iter().find(|request| {
                request.group_id == Some(rule.group_id.as_str()) && request.item_key == key
            }) else {
                return Ok(Err(
                    Rejection::InvalidSelection(actions::unavailable_item()),
                ));
            };
            (Some(rule.clone()), request.item_key.map(str::to_owned))
        }
    };
    // Admission serializes this check with settling the selected request and recording work.
    let available: Option<bool> = db
        .prepare_cached(
            "SELECT skipped = 0 AND (response_id IS NULL OR repeatable = 1)
             FROM card_requests WHERE message_id = ?1 AND card_id = ?2
             AND group_id = ?3 AND item_key = ?4",
        )?
        .query_row(
            params![
                submitted.card.message_id,
                submitted.card.card_id.as_bytes(),
                rule.as_ref().map_or("", |rule| rule.group_id.as_str()),
                request_key.as_deref().unwrap_or_default()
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
        (CardPart::BotCard { .. } | CardPart::Withdrawn { .. }, ..) => Err(ValidationError::new(
            Problem::CardActionUnavailable,
            "Provide the action offered by the Bot Card.",
        )),
    };
    Ok(response
        .map(|response| Resolved {
            response,
            authorization_scope,
            card_revision,
            request_key,
        })
        .map_err(Rejection::InvalidSelection))
}
