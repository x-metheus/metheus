//! Read committed surfaces through the same Conversation boundary as exact Recall.

use metheus_daemon_core::cards::{
    AuthorizationScope, CardPart, catalog_version, decisions::ResponseRule,
};
use metheus_daemon_core::recall::{CardRead, Recall, RecallScope};
use metheus_protocol::bot_card::{BotCardComponent, BotCardMessages};
use rig_harness::prelude::*;
use serde_json::Value;
use uuid::Uuid;

use super::{ComponentInput, ComponentReference, ShowCard, StagedReply, SurfaceUpdate, stage};

// Revision conflicts require an exact read. They are not invalid presentations
// and must leave Recall available to the model.
pub(super) enum ChangeError {
    Read(&'static str),
    Invalid(&'static str),
}

impl From<&'static str> for ChangeError {
    fn from(message: &'static str) -> Self {
        Self::Invalid(message)
    }
}

pub(super) enum Change {
    Refresh(Box<Refresh>),
    Withdraw(Box<CardPart>),
}

pub(super) struct Refresh {
    id: Uuid,
    input: ShowCard,
    current: Revision,
}

struct Revision {
    revision: u32,
    summary: String,
    messages: Box<BotCardMessages>,
    responses: Vec<ResponseRule>,
    authorization_scope: Option<AuthorizationScope>,
}

pub(super) async fn read_card(
    recall: &Recall,
    scope: RecallScope,
    id: Uuid,
    revision: Option<u32>,
) -> Result<CardPart, ChangeError> {
    let evidence = recall
        .card(scope, id, revision, CardRead::Refresh)
        .await
        .map_err(|_| ChangeError::Read("Could not read this Bot Card."))?
        .ok_or(ChangeError::Read(
            "Bot Card revision unavailable in this Conversation.",
        ))?;
    if evidence.reread_required {
        return Err(ChangeError::Read(
            "Use recall with card_id to reread the current revision before retrying.",
        ));
    }
    Ok(evidence.card)
}

pub(super) async fn conflict(recall: &Recall, scope: RecallScope, id: Uuid) -> ChangeError {
    ChangeError::Read(match recall.require_reread(scope, id).await {
        Ok(()) => "Revision conflict. Use recall with card_id to reread the current revision.",
        Err(_) => "Could not record this Bot Card conflict.",
    })
}

async fn read(
    recall: &Recall,
    scope: RecallScope,
    id: Uuid,
    revision: Option<u32>,
) -> Result<Revision, ChangeError> {
    match read_card(recall, scope, id, revision).await? {
        CardPart::BotCard {
            revision,
            catalog_version: version,
            summary,
            messages,
            responses,
            authorization_scope,
            ..
        } if version == catalog_version() => Ok(Revision {
            revision,
            summary,
            messages,
            responses,
            authorization_scope,
        }),
        _ => Err("Only current catalog Bot Cards can be refreshed.".into()),
    }
}

impl ShowCard {
    // A patch carries the entire summary even when only a data path changed.
    // Keep the newer summary unless the writer independently changed it too.
    fn merge_summary(&mut self, base: &str, current: &str) -> bool {
        if self.summary.trim() == base {
            current.clone_into(&mut self.summary);
            return true;
        }
        current == base || self.summary.trim() == current
    }

    pub(super) async fn change(
        mut self,
        recall: Recall,
        scope: RecallScope,
    ) -> Result<Change, ChangeError> {
        let (Some(id), Some(base)) = (self.card_id, self.base_revision) else {
            return Err("Provide both card_id and base_revision.".into());
        };
        if self.withdraw_reason.is_some() {
            return super::withdrawal::load(self, recall, scope, id, base)
                .await
                .map(|card| Change::Withdraw(Box::new(card)));
        }
        if self.has_initial_surface() || self.updates.is_empty() {
            return Err("Provide updates without initial components or data.".into());
        }
        let current = read(&recall, scope, id, None).await?;
        if self.authorization_scope.is_none() {
            self.authorization_scope = current.authorization_scope.clone();
        }
        if base != current.revision {
            let previous = read(&recall, scope, id, Some(base)).await?;
            if !self.merge_summary(&previous.summary, &current.summary)
                || (self.responses.is_some() && previous.responses != current.responses)
                || (self.authorization_scope != previous.authorization_scope
                    && self.authorization_scope != current.authorization_scope)
                || self
                    .updates
                    .iter()
                    .any(|change| change.conflicts(&previous.messages, &current.messages))
            {
                return Err(conflict(&recall, scope, id).await);
            }
        }
        Ok(Change::Refresh(Box::new(Refresh {
            id,
            input: self,
            current,
        })))
    }
}

fn keyed_collection(component: &BotCardComponent) -> Option<(&str, &str)> {
    let path = match component.component.as_str() {
        "Table" => &component.property("rows")["@path"],
        "List" => &component.property("children")["path"],
        _ => return None,
    };
    Some((path.as_str()?, component.property("rowKey").as_str()?))
}

// List bindings can be relative and the renderer ignores empty path segments.
fn same_collection(binding: &str, path: &str) -> bool {
    binding
        .split('/')
        .filter(|s| !s.is_empty())
        .eq(path.split('/').filter(|s| !s.is_empty()))
}

impl SurfaceUpdate {
    // Replacing the collection can add, remove or reorder records. A positional
    // patch addresses an existing record and must preserve its declared key.
    pub(super) fn check_keys(&self, surface: &BotCardMessages) -> Result<(), &'static str> {
        for component in surface.components() {
            let Some((binding, field)) = keyed_collection(component) else {
                continue;
            };
            let changed = match self {
                Self::Components { components } => components.iter().any(|input| {
                    input.id == component.id.as_str()
                        && input.properties.get("rowKey").and_then(Value::as_str) != Some(field)
                }),
                Self::Data { path, value } => {
                    let Some((parent, leaf)) = path.rsplit_once('/') else {
                        continue;
                    };
                    if same_collection(binding, parent) {
                        surface.data().pointer(path).and_then(|row| row.get(field))
                            != value.get(field)
                    } else if let Some((collection, _)) = parent.rsplit_once('/') {
                        same_collection(binding, collection)
                            && leaf.replace("~1", "/").replace("~0", "~") == field
                            && surface.data().pointer(path) != Some(value)
                    } else {
                        false
                    }
                }
            };
            if changed {
                return Err(
                    "Keep rowKey and each record's key stable. Replace the collection to add or remove records.",
                );
            }
        }
        Ok(())
    }

    // A whole component or subtree is the unit replaced by A2UI. Compare the
    // same unit in the two snapshots, including missing values and deletions.
    fn conflicts(&self, base: &BotCardMessages, current: &BotCardMessages) -> bool {
        match self {
            Self::Components { components } => components.iter().any(|input| {
                let matches = |item: &&BotCardComponent| item.id.as_str() == input.id;
                base.components().iter().find(matches) != current.components().iter().find(matches)
            }),
            Self::Data { path, .. } => {
                let path = if path == "/" { "" } else { path };
                base.data().pointer(path) != current.data().pointer(path)
                    || path.match_indices('/').any(|(offset, _)| {
                        let parent = &path[..offset];
                        let old = base.data().pointer(parent);
                        let new = current.data().pointer(parent);
                        if !old.is_some_and(Value::is_array) && !new.is_some_and(Value::is_array) {
                            return false;
                        }
                        let index = path[offset + 1..].split('/').next().unwrap_or_default();
                        match (
                            row_identity(base, parent, index),
                            row_identity(current, parent, index),
                        ) {
                            // A changed unkeyed array cannot prove which row the writer saw.
                            (None, None) => old != new,
                            (before, after) => before != after,
                        }
                    })
            }
        }
    }
}

// Array offsets are not identities. Require an unambiguous declaration and
// unique key at each changed enclosing array, even for a nested scalar patch.
fn row_identity<'a>(
    surface: &'a BotCardMessages,
    path: &str,
    index: &str,
) -> Option<(&'a str, &'a str)> {
    let rows = surface.data().pointer(path)?.as_array()?;
    let mut keys = surface.components().iter().filter_map(|component| {
        let (binding, field) = keyed_collection(component)?;
        same_collection(binding, path).then_some(field)
    });
    let field = keys.next()?;
    if keys.any(|other| field != other) {
        return None;
    }
    let key = rows
        .get(index.parse::<usize>().ok()?)?
        .get(field)?
        .as_str()?;
    (!key.is_empty()
        && rows
            .iter()
            .filter(|row| row.get(field).and_then(Value::as_str) == Some(key))
            .count()
            == 1)
        .then_some((field, key))
}

impl Refresh {
    fn apply(
        mut self,
        staged: Option<&CardPart>,
        references: &mut ComponentReference,
    ) -> Result<(CardPart, usize), String> {
        let revision = self
            .current
            .revision
            .checked_add(1)
            .ok_or("Bot Card revision limit reached.")?;
        let mut surface = &self.current.messages;
        let mut rules = &self.current.responses;
        if let Some(CardPart::BotCard {
            messages,
            summary,
            revision: pending,
            responses,
            ..
        }) = staged
        {
            if *pending != revision
                || !self.input.merge_summary(&self.current.summary, summary)
                || (self.input.responses.is_some() && *responses != self.current.responses)
                || self
                    .input
                    .updates
                    .iter()
                    .any(|change| change.conflicts(surface, messages))
            {
                return Err(
                    "This change conflicts with another staged change in this reply.".into(),
                );
            }
            surface = messages;
            rules = responses;
        }
        self.input.responses.get_or_insert_with(|| rules.clone());
        self.input.components = Some(
            surface
                .components()
                .iter()
                .map(|component| {
                    let mut properties = component.properties.clone();
                    properties.remove("@catalogId");
                    properties.values_mut().for_each(remove_function_catalog);
                    ComponentInput {
                        id: component.id.as_str().into(),
                        component: component.component.clone(),
                        properties,
                    }
                })
                .collect(),
        );
        self.input.data = Some(
            surface
                .data()
                .as_object()
                .ok_or("Invalid Bot Card data.")?
                .clone(),
        );
        self.input.build(self.id, revision, references)
    }
}

// Undo only the catalog routing added by the daemon before revalidating the
// entire surface with its new data and graph placements.
fn remove_function_catalog(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            if fields.contains_key("@call") {
                fields.remove("catalogId");
            }
            fields.values_mut().for_each(remove_function_catalog);
        }
        Value::Array(items) => items.iter_mut().for_each(remove_function_catalog),
        _ => {}
    }
}

type Loaded = Done<Result<Change, ChangeError>>;

pub(super) fn stage_refresh(
    ready: On<Add<Loaded>>,
    mut calls: Query<(&ForAgent, &CallOf, &mut Loaded), Without<Outcome>>,
    turns: Query<&Turn, Without<TurnOutcome>>,
    mut commands: Commands,
) {
    let call = ready.entity;
    let Ok((&ForAgent(agent), &CallOf(turn), mut refresh)) = calls.get_mut(call) else {
        return;
    };
    let Ok(active) = turns.get(turn) else { return };
    let index = active.index;
    let result = std::mem::replace(&mut refresh.0, Err(ChangeError::Read("Already loaded.")));
    commands.queue(move |world: &mut World| {
        if world.get_entity(call).is_err()
            || world.get::<Outcome>(call).is_some()
            || world.get::<TurnOutcome>(turn).is_some()
        {
            return;
        }
        let mut references = ComponentReference::default();
        let result = match result {
            Err(ChangeError::Read(message)) => {
                let error = ToolExecutionError::new(rig_core::tool::ToolErrorKind::Other, message)
                    .with_model_feedback(message);
                world
                    .entity_mut(call)
                    .insert(Outcome::from(ToolResult::failed(error)));
                return;
            }
            Err(ChangeError::Invalid(message)) => Err(message.to_owned()),
            Ok(change) => Ok(change),
        };
        let result = result.and_then(|change| {
            let card = match change {
                Change::Refresh(change) => {
                    let staged = StagedReply::update(world, agent, index, change.id);
                    change.apply(staged, &mut references)?
                }
                Change::Withdraw(card) => {
                    let size = super::serialized_size(&card);
                    (*card, size)
                }
            };
            stage(world, turn, agent, index, card)
        });
        world.entity_mut(call).insert(references.outcome(result));
    });
}
