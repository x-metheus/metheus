mod budget;
mod context;
mod job;
mod observer;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use rig_core::completion::Message;
use rig_harness::prelude::*;
use rig_harness::rig_memory::request_tokens;

use crate::store::Store;

use super::conversation::BotAgent;
use super::redirect::SupersededEntries;
use super::subagent_retry::CommittedReport;
use budget::{input_limit, message_tokens, output_reserve};
use context::{Memory, RequestHistory, observation_section};
use job::Job;

pub(crate) const INCOMPLETE_CONTEXT: &str = "The Conversation and current Turn do not fit the model context. Choose a model with a larger context window, shorten the input, or retry after observation finishes.";

#[derive(Component)]
pub(super) struct IncompleteContext;

#[derive(Component, Default)]
pub(super) struct LiveSources {
    committed: HashMap<MessageId, i64>,
    observation: Job,
    reflection: Job,
}

impl LiveSources {
    pub(super) fn committed(&mut self, entry: MessageId, message_id: i64) {
        self.committed.insert(entry, message_id);
    }
}

pub(super) fn install(app: &mut App, store: &Store) {
    app.insert_resource(Memory::new(store.clone()))
        .add_systems(AgentPass, prepare.in_set(PrepareSystems::Fit));
}

type RootCalls = (Added<Admitted>, With<TurnCall>);

fn prepare(
    mut calls: Query<
        (
            Entity,
            &ForAgent,
            &CallOf,
            &Adapted,
            &mut ModelRequest,
            Option<&SupersededEntries>,
        ),
        RootCalls,
    >,
    turns: Query<&Turn>,
    mut bots: Query<(&BotAgent, &mut LiveSources)>,
    pending_reports: Query<(&ForAgent, &CommittedReport), Without<DeliveredAs>>,
    memory: Res<Memory>,
    runtime: Res<TokioRuntime>,
    mut commands: Commands,
) {
    for (entity, &ForAgent(agent), &CallOf(turn_entity), Adapted(model), mut call, masked) in
        &mut calls
    {
        let (Ok(turn), Ok((&BotAgent(bot), mut sources))) =
            (turns.get(turn_entity), bots.get_mut(agent))
        else {
            continue;
        };
        let ModelRequest {
            request,
            prompt: Some(prompt),
            history: Some(history),
            ..
        } = &mut *call
        else {
            continue;
        };
        let past = history.start_of(turn.start);
        let mut reserved: HashSet<_> = pending_reports
            .iter()
            .filter_map(|(ForAgent(root), report)| (*root == agent).then_some(report.0))
            .collect();
        reserved.extend(
            (past..history.messages().len())
                .filter_map(|at| sources.committed.get(&history.id(at)?).copied()),
        );
        let superseded = masked
            .into_iter()
            .flat_map(|masked| &masked.0)
            .filter_map(|entry| sources.committed.get(entry).copied())
            .collect::<HashSet<_>>();

        // Some Rig reports are runtime-only. Preserve their exact authors and IDs.
        let runtime_reports: Vec<_> = history
            .entries()
            .take(past)
            .filter(|entry| {
                entry
                    .author
                    .is_some_and(|author| author.kind == AuthorKind::Agent)
                    && !sources.committed.contains_key(&entry.id)
            })
            .filter_map(|entry| history.entry(entry.index))
            .collect();
        let tools = (model.spec.tools && !request.tools.is_empty()).then(|| {
            serde_json::to_string(&request.tools).expect("serialize Rig tool definitions")
        });
        let input = input_limit(&model.spec, output_reserve(&model.spec, request.max_tokens));
        let fixed = request_tokens(
            (Some(&prompt.text()), tools.as_deref()),
            &[] as &[Arc<Message>],
            None,
        ) + history.messages()[past..]
            .iter()
            .map(message_tokens)
            .sum::<u64>()
            + runtime_reports
                .iter()
                .map(|entry| message_tokens(&entry.message))
                .sum::<u64>();
        let projection = RequestHistory {
            reserved: &reserved,
            superseded: &superseded,
            budget: input.saturating_sub(fixed),
            fixed_fits: fixed <= input,
        };

        if let Some((mut entries, observations)) = memory.for_request(
            bot,
            &projection,
            &mut sources,
            turn.index,
            model,
            &runtime.0,
        ) {
            for observation in observations {
                prompt.sections.push(observation_section(&observation));
            }
            entries.extend(runtime_reports);
            history.restore(..past, entries, Author::plugin("memory"));
        } else {
            commands.entity(turn_entity).insert(IncompleteContext);
            commands
                .entity(entity)
                .try_insert_if_new(Outcome::refused(INCOMPLETE_CONTEXT));
        }
    }
}
