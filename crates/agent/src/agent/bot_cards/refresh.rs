//! Read committed surfaces through the same Conversation boundary as exact Recall.

use metheus_daemon_core::cards::{CardPart, catalog_version, decisions::ResponseRule};
use metheus_daemon_core::recall::{Recall, RecallScope};
use metheus_protocol::bot_card::BotCardMessages;
use rig_harness::prelude::*;
use serde_json::Value;
use uuid::Uuid;

use super::{
    ComponentInput, RecallResource, ShowCard, StagedReply, SurfaceUpdate, stage, tool_outcome,
};

pub(super) struct Refresh {
    id: Uuid,
    revision: u32,
    input: ShowCard,
    base: Option<Box<BotCardMessages>>,
    current: Box<BotCardMessages>,
    responses: Vec<ResponseRule>,
    rules_conflict: bool,
}

async fn read(
    recall: &Recall,
    scope: RecallScope,
    id: Uuid,
    revision: Option<u32>,
) -> Result<(u32, Box<BotCardMessages>, Vec<ResponseRule>), String> {
    let evidence = recall
        .card(scope, id, revision)
        .await
        .map_err(|_| "Could not read this Bot Card.")?
        .ok_or("Bot Card revision unavailable in this Conversation.")?;
    match evidence.card {
        CardPart::BotCard {
            revision,
            catalog_version: version,
            messages,
            responses,
            ..
        } if version == catalog_version() => Ok((revision, messages, responses)),
        _ => Err("Only current catalog Bot Cards can be refreshed.".into()),
    }
}

impl ShowCard {
    pub(super) async fn refresh(
        self,
        recall: Recall,
        scope: RecallScope,
    ) -> Result<Refresh, String> {
        let (Some(id), Some(base)) = (self.card_id, self.base_revision) else {
            return Err("Refresh needs both card_id and base_revision.".into());
        };
        if !self.components.is_empty() || !self.data.is_empty() || self.updates.is_empty() {
            return Err("Provide updates with components [] and data {}.".into());
        }
        let (revision, current, responses) = read(&recall, scope, id, None).await?;
        let (base, rules_conflict) = if base == revision {
            (None, false)
        } else {
            let (_, messages, rules) = read(&recall, scope, id, Some(base)).await?;
            (
                Some(messages),
                self.responses.is_some() && rules != responses,
            )
        };
        Ok(Refresh {
            id,
            revision,
            input: self,
            base,
            current,
            responses,
            rules_conflict,
        })
    }
}

impl SurfaceUpdate {
    // A whole component or subtree is the unit replaced by A2UI. Compare the
    // same unit in the two snapshots, including missing values and deletions.
    fn conflicts(&self, base: &BotCardMessages, current: &BotCardMessages) -> bool {
        match self {
            Self::Components { components } => components.iter().any(|input| {
                let matches = |item: &&metheus_protocol::bot_card::BotCardComponent| {
                    item.id.as_str() == input.id
                };
                base.components().iter().find(matches) != current.components().iter().find(matches)
            }),
            Self::Data { path, .. } => {
                let path = if path == "/" { "" } else { path };
                base.data().pointer(path) != current.data().pointer(path)
            }
        }
    }
}

impl Refresh {
    fn apply(
        mut self,
        recall: &RecallResource,
        staged: Option<&CardPart>,
    ) -> Result<(CardPart, usize), String> {
        if recall.needs_reread(self.id) {
            return Err(
                "Use recall with card_id to reread the current revision before retrying.".into(),
            );
        }
        if let Some(base) = self.base.as_deref()
            && (self.rules_conflict
                || self
                    .input
                    .updates
                    .iter()
                    .any(|change| change.conflicts(base, &self.current)))
        {
            recall.require_reread(self.id, self.revision);
            return Err(
                "Revision conflict. Use recall with card_id to reread the current revision.".into(),
            );
        }
        let revision = self
            .revision
            .checked_add(1)
            .ok_or("Bot Card revision limit reached.")?;
        let mut surface = &self.current;
        let mut rules = &self.responses;
        if let Some(CardPart::BotCard {
            messages,
            revision: pending,
            responses,
            ..
        }) = staged
        {
            if *pending != revision
                || (self.input.responses.is_some() && *responses != self.responses)
                || self
                    .input
                    .updates
                    .iter()
                    .any(|change| change.conflicts(&self.current, messages))
            {
                return Err(
                    "This change conflicts with another staged change in this reply.".into(),
                );
            }
            surface = messages;
            rules = responses;
        }
        self.input.responses.get_or_insert_with(|| rules.clone());
        self.input.components = surface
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
            .collect();
        self.input.data = surface
            .data()
            .as_object()
            .ok_or("Invalid Bot Card data.")?
            .clone();
        self.input.build(self.id, revision)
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

type Loaded = Done<Result<Refresh, String>>;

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
    let result = std::mem::replace(&mut refresh.0, Err(String::new()));
    commands.queue(move |world: &mut World| {
        if world.get_entity(call).is_err()
            || world.get::<Outcome>(call).is_some()
            || world.get::<TurnOutcome>(turn).is_some()
        {
            return;
        }
        let outcome = tool_outcome(result.and_then(|change| {
            let staged = StagedReply::update(world, agent, index, change.id);
            let card = change.apply(world.resource::<RecallResource>(), staged)?;
            stage(world, turn, agent, index, card)
        }));
        world.entity_mut(call).insert(outcome);
    });
}
