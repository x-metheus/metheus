mod budget;
mod context;
mod job;
mod observer;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bevy_ecs::query::QueryFilter;
use rig_core::completion::Message;
use rig_harness::prelude::*;
use rig_harness::rig_memory::request_tokens;
use tokio::task::JoinHandle;

use crate::store::Store;

use super::conversation::BotAgent;
use super::redirect::SupersededEntries;
use super::subagent_retry::CommittedReport;
use budget::{input_limit, message_tokens, output_reserve};
use context::{Memory, Preparation, RequestHistory, WorkWait, observation_section};
use job::Job;

pub(crate) const INCOMPLETE_CONTEXT: &str = "The Conversation and current Turn do not fit the model context. Choose a model with a larger context window, shorten the input, or retry after observation finishes.";

#[derive(Component, Clone, Copy)]
pub(crate) struct IncompleteContext {
    pub(crate) retryable: bool,
}

#[derive(Component, Default)]
pub(super) struct LiveSources {
    committed: HashMap<MessageId, i64>,
    retired: HashSet<MessageId>,
    observation: Job,
    reflection: Job,
}

impl LiveSources {
    pub(super) fn committed(&mut self, entry: MessageId, message_id: i64) {
        self.committed.insert(entry, message_id);
    }

    pub(super) fn retire(&mut self, entries: impl IntoIterator<Item = MessageId>) {
        self.retired.extend(entries);
    }
}

pub(super) fn install(app: &mut App, store: &Store) {
    app.insert_resource(Memory::new(store.clone()))
        .add_systems(
            AgentPass,
            prepare::<Added<Admitted>>.in_set(PrepareSystems::Fit),
        )
        .add_systems(
            AgentPass,
            // Rig skips Prepare after a quiet pass. A worker wake runs this
            // system and releasing its hold records movement for the kernel.
            (prepare::<With<ContextWait>>, release_finished_waits)
                .chain()
                .after(Stage::Arrive)
                .before(Stage::Review),
        );
}

// Provisional allowance for inference. Live Observer calls took up to
// 9.79 seconds at p95 across 162 completed calls.
const CATCH_UP: Duration = Duration::from_secs(15);

#[derive(Component)]
struct ContextWait {
    hold: Entity,
    deadline: Instant,
    deadline_wake: JoinHandle<()>,
    past: usize,
    waited_for: WorkWait,
}

impl Drop for ContextWait {
    fn drop(&mut self) {
        self.deadline_wake.abort();
    }
}

type RootCalls = (
    With<TurnCall>,
    Without<Outcome>,
    Without<Started>,
    Without<SupersededBy>,
);
type MemoryRequest<'a> = (
    Entity,
    &'a ForAgent,
    &'a CallOf,
    &'a Adapted,
    &'a mut ModelRequest,
    Option<&'a SupersededEntries>,
    Option<&'a mut ContextWait>,
);

fn prepare<F: QueryFilter + 'static>(
    mut calls: Query<MemoryRequest, (RootCalls, F)>,
    turns: Query<&Turn>,
    mut bots: Query<(&BotAgent, &mut LiveSources)>,
    pending_reports: Query<(&ForAgent, &CommittedReport), Without<DeliveredAs>>,
    memory: Res<Memory>,
    (runtime, wake): (Res<TokioRuntime>, Res<Wake>),
    mut commands: Commands,
) {
    for (
        entity,
        &ForAgent(agent),
        &CallOf(turn_entity),
        Adapted(model),
        mut call,
        masked,
        mut waiting,
    ) in &mut calls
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
        let mut past = waiting
            .as_deref()
            .map_or_else(|| history.start_of(turn.start), |waiting| waiting.past);
        let mut live = HashSet::new();
        let obsolete: Vec<_> = history
            .entries()
            .rev()
            .filter_map(|entry| {
                let repeated = entry.index >= past
                    && sources
                        .committed
                        .get(&entry.id)
                        .is_some_and(|id| !live.insert(*id));
                (sources.retired.contains(&entry.id) || repeated).then_some(entry.index)
            })
            .collect();
        for index in obsolete {
            past -= usize::from(index < past);
            history.splice(index..index + 1, [], Author::plugin("memory"));
        }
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

        // A report-only turn can close several overlapping delegations. Keep the
        // earlier live reports available while the root is resolving those reports.
        let resolving_reports = history.entries().skip(past).any(|entry| {
            entry
                .author
                .is_some_and(|author| author.kind == AuthorKind::Agent)
        });
        let reports: Vec<_> = history
            .entries()
            .take(past)
            .filter(|entry| {
                resolving_reports
                    && entry
                        .author
                        .is_some_and(|author| author.kind == AuthorKind::Agent)
                    && !sources.committed.contains_key(&entry.id)
            })
            .filter_map(|entry| history.entry(entry.index))
            .collect();
        let tools = (model.spec.tools && !request.tools.is_empty()).then(|| {
            serde_json::to_string(&request.tools).expect("serialize Rig tool definitions")
        });
        let reserve = output_reserve(&model.spec, request.max_tokens);
        Arc::make_mut(request).max_tokens = Some(reserve);
        let input = input_limit(&model.spec, reserve);
        let fixed = request_tokens(
            (Some(&prompt.text()), tools.as_deref()),
            &[] as &[Arc<Message>],
            None,
        ) + history.messages()[past..]
            .iter()
            .map(message_tokens)
            .sum::<u64>()
            + reports
                .iter()
                .map(|entry| message_tokens(&entry.message))
                .sum::<u64>();
        let deadline = waiting
            .as_deref()
            .map_or_else(|| Instant::now() + CATCH_UP, |pending| pending.deadline);
        let projection = RequestHistory {
            reserved: &reserved,
            superseded: &superseded,
            budget: input.saturating_sub(fixed),
            input_limit: input,
            fixed_fits: fixed <= input,
            deadline,
            waited_for: waiting
                .as_deref()
                .map_or_else(WorkWait::default, |pending| pending.waited_for),
        };

        let context = match memory.for_request(
            bot,
            &projection,
            &mut sources,
            turn.index,
            model,
            (&runtime, &wake),
        ) {
            Ok(context) => context,
            Err(error) => {
                release_context_wait(&mut commands, entity, waiting.as_deref());
                crate::logging::failure(
                    "memory_snapshot_failed",
                    "Could not load the Conversation memory snapshot",
                    &error,
                );
                commands
                    .entity(entity)
                    .try_insert_if_new(Outcome::refused("Conversation memory could not be loaded"));
                continue;
            }
        };
        if let Preparation::Waiting(work) = context {
            if let Some(waiting) = &mut waiting {
                waiting.past = past;
                waiting.waited_for.include(work);
            } else {
                let hold = commands.spawn(HoldOf(entity)).id();
                let wake = wake.clone();
                let deadline_wake = runtime.0.spawn(async move {
                    tokio::time::sleep_until(deadline.into()).await;
                    wake.wake();
                });
                commands.entity(entity).insert(ContextWait {
                    hold,
                    deadline,
                    deadline_wake,
                    past,
                    waited_for: work,
                });
            }
            continue;
        }
        release_context_wait(&mut commands, entity, waiting.as_deref());
        if let Preparation::Ready(context) = context {
            for observation in context.observations {
                prompt.sections.push(observation_section(&observation));
            }
            let prior_replies: HashMap<_, _> = history
                .entries()
                .take(past)
                .filter_map(|entry| Some((*sources.committed.get(&entry.id)?, entry.index)))
                .collect();
            let mut remaining = context.remaining;
            let entries: Vec<_> = context
                .raw
                .into_iter()
                .map(|(id, raw)| {
                    let Some(prior) = prior_replies
                        .get(&id)
                        .and_then(|index| history.entry(*index))
                    else {
                        return raw;
                    };
                    // Keep opaque same-provider continuation data on the one selected reply.
                    // Rig drops provider-specific items when rewriting it for a different provider.
                    if let (Message::Assistant(old), Message::Assistant(plain)) =
                        (&*prior.message, &*raw.message)
                        && old.text() == plain.text()
                        && old.tool_calls().next().is_none()
                    {
                        let extra = message_tokens(&prior.message)
                            .saturating_sub(message_tokens(&raw.message));
                        if extra <= remaining {
                            remaining -= extra;
                            return prior;
                        }
                    }
                    raw
                })
                .chain(reports)
                .collect();
            history.restore(..past, entries, Author::plugin("memory"));
        } else {
            tracing::warn!(
                code = "incomplete_context",
                fixed_tokens = fixed,
                input_limit = input,
                "Model request refused before dispatch"
            );
            let dispatched_tools = turn.reply.is_some()
                || history.messages()[past..]
                    .iter()
                    .any(|message| match &**message {
                        Message::Assistant(reply) => reply.tool_calls().next().is_some(),
                        Message::User { content } => {
                            content.iter().any(|part| part.as_tool_result().is_some())
                        }
                        Message::System { .. } => false,
                    });
            commands.entity(turn_entity).insert(IncompleteContext {
                retryable: !dispatched_tools,
            });
            commands
                .entity(entity)
                .try_insert_if_new(Outcome::refused(INCOMPLETE_CONTEXT));
        }
    }
}

type FinishedWait = Or<(With<Outcome>, With<SupersededBy>)>;

fn release_finished_waits(
    pending: Query<(Entity, &ContextWait), FinishedWait>,
    mut commands: Commands,
) {
    for (call, wait) in &pending {
        release_context_wait(&mut commands, call, Some(wait));
    }
}

fn release_context_wait(commands: &mut Commands, call: Entity, pending: Option<&ContextWait>) {
    if let Some(pending) = pending {
        commands.entity(pending.hold).try_despawn();
        commands.entity(call).remove::<ContextWait>();
    }
}
