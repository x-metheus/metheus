use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use rig_basics::subagents::{MESSAGE, SpawnedAgent, TASK, WAIT};
use rig_core::completion::Message;
use rig_core::effect::{Answered, EffectId};
use rig_core::message::{StopReason, turn_delivered_no_answer};
use rig_harness::prelude::*;
use tokio::sync::mpsc;
use uuid::Uuid;

use super::activity_status::SET_STATUS;
use super::attachments::inbox_part;
use super::desktop_tools::{DESKTOP_SHELL, DesktopSource, RoutingInput};
use super::duties::{self, DutyTurn};
use super::execution_permissions::ExecutionScopes;
use super::host_tools::WorkspaceRoot;
use super::memory::{ContextRefusal, LiveSources};
use super::model_failure::{StreamProgress, classify_model_error};
use super::providers;
use super::recovery::{DeliveredReports, Journal};
use super::scheduled_tasks::{self, Alarm};
use super::staged_reply::StagedReply;
use super::tool_discovery::{ConversationTools, Loading, Native};
use super::{ShutdownState, Writer};
use metheus_daemon_core::conversation_writer::{ReplySink, SettledTurn, WriterError};
use metheus_daemon_core::logging::{ActivityKind, DestinationKind, TerminalStatus, agent_wait};
use metheus_daemon_core::reply_entry_id::ReplyEntryId;
use metheus_daemon_core::runtime_port::{RuntimeCommand, TurnRequest};
use metheus_daemon_core::settings::ModelAdmissionSnapshot;
use metheus_daemon_core::shutdown::Shutdown;
use metheus_daemon_core::store::{
    ActiveExecution, ActivityStart, Admission, History, Reply, ReplyParts, RestoredConversation,
    scheduled_tasks::{Run, Stage},
    work::{Continuation, Settlement, TurnFailure, UserMessageSource},
};
use metheus_protocol::conversation::{ReplyFragment, ReplySegment};

#[cfg(test)]
mod tests;

const TASK_DESCRIPTION: &str = "Delegate substantial, separable work or work the user asks to \
    delegate. The Subagent has a separate Conversation. Give it a self-contained brief and avoid \
    overlapping edits. Returns an agent ID immediately. Use message for follow-ups and wait only \
    if blocked on a report. Otherwise acknowledge the background work and end your turn. Use \
    the reports as they arrive to answer the user.";

#[derive(Component)]
struct ExecutionLease(ActiveExecution);

#[derive(Component)]
struct ReplySubscriber(ReplySink);

fn command_bot(command: &RuntimeCommand) -> Uuid {
    match command {
        RuntimeCommand::DeleteBot { bot, .. } | RuntimeCommand::ReplyCommitted { bot, .. } => *bot,
        RuntimeCommand::Message(request) => request.bot,
        RuntimeCommand::Recover(source) => source.bot,
        RuntimeCommand::RunScheduled(run) => run.bot,
        RuntimeCommand::ArmScheduled { .. }
        | RuntimeCommand::DisarmScheduled { .. }
        | RuntimeCommand::ScheduledEvents { .. }
        | RuntimeCommand::RecheckWork => unreachable!("runtime controls are applied immediately"),
    }
}

/// The Bot that owns this root Agent and its Conversation.
#[derive(Component)]
pub(crate) struct BotAgent(pub(crate) Uuid);

/// Locate the Bot root for a Rig call or Subagent.
pub(crate) fn owning_bot(
    mut agent: Entity,
    agents: &Query<(Option<&BotAgent>, Option<&SpawnedBy>)>,
) -> Option<Uuid> {
    loop {
        match agents.get(agent).ok()? {
            (Some(bot), _) => return Some(bot.0),
            (None, Some(parent)) => agent = parent.parent(),
            _ => return None,
        }
    }
}

pub(super) fn reply_entry_id(entry: MessageId) -> ReplyEntryId {
    ReplyEntryId::new(entry.get())
}

/// Durable provenance attached to an Inbox delivery and the calls it informs.
#[derive(Component, Clone, Copy)]
pub(crate) struct UserMessageOrigin(pub(crate) UserMessageSource);

/// The latest input's Rig Conversation entry and whether it contains user-authored text.
#[derive(Component, Clone, Copy)]
pub(crate) struct ModelUserInput {
    entry: MessageId,
    authored: bool,
}

impl ModelUserInput {
    pub(crate) fn text(self, history: &rig_core::conversation::Conversation) -> Option<&str> {
        if !self.authored {
            return None;
        }
        let message = history.messages().get(history.index_of(self.entry)?)?;
        let Message::User { content } = &**message else {
            return None;
        };
        let UserContent::Text(text) = content.first()? else {
            return None;
        };
        Some(&text.text)
    }
}

#[derive(Component)]
pub(super) struct CardResponseInput;

/// Instructions for resuming work are internal to its Turn.
#[derive(Component)]
pub(super) struct ContinueWork(pub(super) Continuation);

struct DeliveredUser {
    id: MessageId,
    source: UserMessageSource,
    original: Entry,
    authored: bool,
    continuation: bool,
    had_attachments: bool,
    routing: Option<RoutingInput>,
    desktop: Option<DesktopSource>,
}

#[derive(Component, Default)]
pub(crate) struct TurnDelivery {
    streams: Vec<ReplySink>,
    executions: Vec<ActiveExecution>,
    messages: Vec<DeliveredUser>,
    started: usize,
    only_card_responses: bool,
    source: Option<(
        EffectId,
        UserMessageSource,
        ModelUserInput,
        Option<DesktopSource>,
    )>,
}

impl TurnDelivery {
    fn routing(&self, input: ModelUserInput) -> Option<RoutingInput> {
        self.messages
            .iter()
            .rev()
            .find(|message| message.id == input.entry)?
            .routing
            .clone()
    }

    pub(crate) fn first_user(&self) -> Option<UserMessageSource> {
        self.messages.first().map(|user| user.source)
    }

    fn admitted_streams(&self, step: ModelStep) -> &[ReplySink] {
        &self.streams[..step.subscribers]
    }
}

#[derive(Component, Clone, Copy)]
pub(super) struct ReplyTurn {
    pub(super) id: Uuid,
    streamed: bool,
    started_reports: usize,
    model: Option<ModelStep>,
    last_interim: Option<MessageId>,
}

impl ReplyTurn {
    /// A continuation must account for the durable messages already shown for this Turn.
    pub(super) fn has_interim_reply(&self) -> bool {
        self.last_interim.is_some()
    }

    fn begin_model_step(&mut self, effect: EffectId, subscribers: usize) {
        if self.model.is_some_and(|step| step.effect == effect) {
            return;
        }
        let segment = self.model.map_or(0, |step| step.position.segment + 1);
        self.model = Some(ModelStep {
            effect,
            position: ReplySegment {
                turn_id: self.id,
                segment,
            },
            subscribers,
        });
    }
}

#[derive(Clone, Copy)]
struct ModelStep {
    effect: EffectId,
    position: ReplySegment,
    subscribers: usize,
}

#[derive(Resource)]
struct Conversations {
    roots: HashMap<Uuid, Entity>,
    pending: mpsc::UnboundedReceiver<RuntimeCommand>,
    deferred: VecDeque<RuntimeCommand>,
    settled: Vec<(Entity, Vec<i64>)>,
}

pub(super) fn add(app: &mut App, pending: mpsc::UnboundedReceiver<RuntimeCommand>) {
    let world = app.world_mut();
    let mut tools = world.query::<&mut ToolDef>();
    if let Some(mut task) = tools
        .iter_mut(world)
        .find(|tool| tool.0.name.as_str() == TASK)
    {
        let definition = Arc::make_mut(&mut task.0);
        definition.description = TASK_DESCRIPTION.into();
        if let Some(serde_json::Value::Object(properties)) =
            definition.parameters.get_mut("properties")
        {
            properties.insert(super::credential_scopes::INLINE.into(), serde_json::json!({
                "type": "boolean",
                "description": "Share one-time credentials only if needed. Access ends with the originating Turn or Run. Defaults to false."
            }));
        }
    }
    app.init_resource::<ConversationTools>();
    Native::shared(Loading::Core, TASK, "Delegate work to a Subagent")
        .aliases(&["delegate work", "委派任务", "分派任务"])
        .register(app);
    Native::shared(Loading::Core, MESSAGE, "Message another Agent")
        .aliases(&["send a message", "发消息"])
        .register(app);
    Native::shared(Loading::Core, WAIT, "Wait for delegated work")
        .aliases(&["wait for results", "等待子代理", "等待结果"])
        .register(app);
    app.insert_resource(Conversations {
        roots: HashMap::new(),
        pending,
        deferred: VecDeque::new(),
        settled: Vec::new(),
    })
    .add_observer(limit_subagent_tools)
    .add_observer(on_delivery)
    .add_observer(on_turn)
    .add_observer(on_model_request)
    .add_observer(on_tool_request)
    .add_observer(on_model_call_settled)
    .add_observer(on_settled)
    .add_systems(PreUpdate, deliver)
    .add_systems(
        BetweenStages,
        (stream_deltas, commit_interim_replies).chain(),
    )
    .add_systems(
        AgentPass,
        super::staged_reply::accept_empty_completion.in_set(ReviewSystems::Edit),
    )
    .add_systems(
        PostUpdate,
        (super::tool_observability::settled, finish_turns).chain(),
    );
}

fn delete_bot(
    world: &mut World,
    conversations: &mut Conversations,
    bot: Uuid,
) -> Result<bool, WriterError> {
    // Rig is paused here while the Conversation writer drains earlier writes and deletes the Bot.
    if !world.resource::<Writer>().0.delete_bot_data(bot)? {
        return Ok(false);
    }
    if let Some(root) = conversations.roots.remove(&bot) {
        // Rig's linked entities own Subagents, Inbox entries, and cancellable calls.
        world.despawn(root);
    }
    scheduled_tasks::discard_bot(world, bot);
    super::tool_observability::discard_bot(world, bot);
    world.resource_mut::<Journal>().discard_bot(bot);
    Ok(true)
}

fn deliver(world: &mut World) {
    if let Some(shutdown) = world
        .get_resource::<ShutdownState>()
        .map(|state| &state.0)
        .filter(|shutdown| shutdown.requested())
        .cloned()
    {
        if shutdown.work_cancellation_requested() {
            deliver_during_shutdown(world, &shutdown);
        }
        return;
    }
    let mut stopped = Vec::new();
    let mut event_batches = Vec::new();
    let mut first = HashSet::new();
    world.resource_scope(|world, mut conversations: Mut<Conversations>| {
        let mut deleted = HashSet::new();
        while let Ok(command) = conversations.pending.try_recv() {
            match command {
                RuntimeCommand::DeleteBot { bot, reply } => {
                    let result = delete_bot(world, &mut conversations, bot);
                    if matches!(result, Ok(true)) {
                        deleted.insert(bot);
                    }
                    let _ = reply.send(result);
                }
                RuntimeCommand::ArmScheduled {
                    task,
                    bot,
                    deadline,
                } if !deleted.contains(&bot) => {
                    scheduled_tasks::arm(world, task, bot, deadline);
                }
                RuntimeCommand::ArmScheduled { .. } => {}
                RuntimeCommand::DisarmScheduled { task, run } => {
                    scheduled_tasks::remove_alarm(world, task);
                    stopped.extend(run);
                }
                RuntimeCommand::ScheduledEvents { events, observed } => {
                    event_batches.push((events, observed));
                }
                RuntimeCommand::RecheckWork => {}
                command => conversations.deferred.push_back(command),
            }
        }
        if !deleted.is_empty() {
            // Includes admissions made while the writer was processing the deletion request.
            conversations
                .deferred
                .retain(|command| !deleted.contains(&command_bot(command)));
        }
        let mut blocked = HashSet::new();
        for _ in 0..conversations.deferred.len() {
            let command = conversations
                .deferred
                .pop_front()
                .expect("deferred command");
            let request = match command {
                RuntimeCommand::DeleteBot { .. }
                | RuntimeCommand::ArmScheduled { .. }
                | RuntimeCommand::DisarmScheduled { .. }
                | RuntimeCommand::ScheduledEvents { .. }
                | RuntimeCommand::RecheckWork => {
                    unreachable!("applied before Inbox delivery")
                }
                RuntimeCommand::Message(request) => {
                    if blocked.contains(&request.bot) {
                        conversations
                            .deferred
                            .push_back(RuntimeCommand::Message(request));
                        continue;
                    }
                    request
                }
                RuntimeCommand::Recover(source) => {
                    let root = conversations.roots.get(&source.bot).copied();
                    if !blocked.insert(source.bot)
                        || first.contains(&source.bot)
                        || root.is_some_and(|root| world.get::<ActiveTurn>(root).is_some())
                    {
                        conversations
                            .deferred
                            .push_back(RuntimeCommand::Recover(source));
                        continue;
                    }
                    let history = if root.is_some() {
                        History::Live
                    } else {
                        History::Restore
                    };
                    let queued = agent_wait("load_queued", || {
                        world
                            .resource::<Journal>()
                            .store
                            .load_queued(source, history)
                    });
                    match queued {
                        Ok(Some((Admission::Accepted {
                            history,
                            message_id,
                            text,
                            card_response,
                            attachments,
                            desktop,
                            model,
                            execution,
                        }, continuation))) => TurnRequest {
                            bot: source.bot,
                            history: history.map(|history| *history),
                            message_id,
                            text,
                            card_response: card_response.map(Box::new),
                            attachments,
                            desktop,
                            model_snapshot: model,
                            stream: None,
                            execution,
                            continuation: continuation.map(Box::new),
                        },
                        Ok(None) => {
                            conversations
                                .deferred
                                .push_back(RuntimeCommand::Recover(source));
                            continue;
                        }
                        Ok(Some(_)) => unreachable!("queued work was already admitted"),
                        Err(_) => {
                            tracing::error!(
                                error_code = "queued_work_load_failed",
                                "Could not load queued Conversation work"
                            );
                            world.write_message(rig_harness::AppExit::error());
                            return;
                        }
                    }
                }
                RuntimeCommand::RunScheduled(run) => {
                    if matches!(run.stage, Stage::Precheck(_)) {
                        let active = agent_wait("precheck_is_active", || {
                            world.resource::<Journal>().store.precheck_is_active(run.id)
                        });
                        match active {
                            Ok(true) => {}
                            Ok(false) => continue,
                            Err(_) => {
                                world.write_message(rig_harness::AppExit::error());
                                return;
                            }
                        }
                    }
                    conversations.start_scheduled(world, *run, &mut first);
                    continue;
                }
                RuntimeCommand::ReplyCommitted {
                    bot,
                    source,
                    duties,
                } => {
                    if let Some(&agent) = conversations.roots.get(&bot) {
                        let mut root = world.entity_mut(agent);
                        if let Some((entry, message_id)) = source {
                            root.get_mut::<LiveSources>()
                                .expect("a Bot root has its committed history mapping")
                                .committed(entry, message_id);
                        }
                        if let Some(duties) = duties {
                            root.insert(duties::system_prompt(Some(&duties)));
                        }
                    }
                    continue;
                }
            };
            let TurnRequest {
                bot,
                history,
                message_id,
                text,
                card_response,
                attachments,
                desktop,
                model_snapshot,
                stream,
                execution,
                continuation,
            } = request;
            let Some(model) = resolve_model(world, &model_snapshot) else {
                return;
            };
            let agent = conversations.root(world, bot, history, model, &mut first);
            let response_input = card_response.is_some();
            // Recovery prompts are internal. Retain the original request for destination
            // checks without treating it as newly authored approval evidence.
            let routing = (!response_input).then(|| RoutingInput::new(&text));
            let mut incoming = if let Some(continuation) = &continuation {
                let mut text = String::from(
                    "Continue the interrupted work identified by [Input to resume] in the committed Conversation history. \
                     Account for replies already shown.",
                );
                if !continuation.completed_effects.is_empty() {
                    text.push_str(" Completed external operations: ");
                    text.push_str(&continuation.completed_effects.join(", "));
                    text.push('.');
                }
                text.push_str(" Avoid repeating writes. If a matching operation must be repeated, the user must confirm it again.");
                Incoming::new(text, DeliveryMode::Steer).with_author(Author::plugin("metheus-daemon"))
            } else {
                let text = card_response.map_or(text, |response| {
                    serde_json::to_string(&response).expect("serialize Card Response")
                });
                Incoming::new(text, DeliveryMode::Steer).literal()
            };
            let connection = world
                .get::<Connection>(agent)
                .expect("a Bot has its admitted connection");
            for attachment in attachments {
                match inbox_part(attachment, &connection.spec) {
                    Ok(part) => incoming.parts.push(MessagePart::Attachment(part)),
                    Err(warning) => {
                        world.resource::<Writer>().0.record_attachment_warning(
                            bot,
                            warning,
                            stream.clone(),
                        );
                    }
                }
            }
            let mut delivery = world.spawn((
                incoming,
                ForAgent(agent),
                UserMessageOrigin(UserMessageSource { bot, message_id }),
                ExecutionLease(execution),
            ));
            if let Some(routing) = routing {
                delivery.insert(routing);
            }
            if response_input {
                delivery.insert(CardResponseInput);
            }
            if let Some(continuation) = continuation {
                delivery.insert(ContinueWork(*continuation));
            }
            if let Some(desktop) = desktop {
                delivery.insert(DesktopSource(desktop));
            }
            if let Some(stream) = stream {
                delivery.insert(ReplySubscriber(stream));
            }
        }
    });
    if !stopped.is_empty() {
        for run in stopped {
            scheduled_tasks::stop(world, run);
        }
        // Rig settles stops through deferred commands. Settlement observers need Conversations.
        world.flush();
    }
    world.resource_scope(|world, mut conversations: Mut<Conversations>| {
        for (events, observed) in event_batches {
            for event in events {
                let history = conversations.scheduled_history(event.registration.bot);
                match world
                    .resource::<Writer>()
                    .0
                    .start_scheduled_event(event, history)
                {
                    Ok(Some(run)) => conversations.start_scheduled(world, run, &mut first),
                    Ok(None) => {}
                    Err(_) => {
                        world.write_message(rig_harness::AppExit::error());
                        return;
                    }
                }
            }
            let _ = observed.send(());
        }
        conversations.complete_prechecks(world, &mut first);
        conversations.start_due(world, &mut first);
    });
}

fn deliver_during_shutdown(world: &mut World, shutdown: &Shutdown) {
    let roots = {
        let mut conversations = world.resource_mut::<Conversations>();
        conversations.deferred.clear();
        std::mem::take(&mut conversations.roots)
    };
    // Dropping the linked Rig entities cancels work without settling it as a user stop.
    // The durable work still follows the ordinary startup recovery rules.
    for root in roots.into_values() {
        world.despawn(root);
    }
    world.despawn_all::<Or<(With<scheduled_tasks::Checking>, With<Alarm>)>>();
    shutdown.work_cancelled();
    if shutdown.exit_ready() {
        world.write_message(rig_harness::AppExit::Success);
        return;
    }
    // An HTTP deletion admitted earlier still needs the ordered writer handoff.
    world.resource_scope(|world, mut conversations: Mut<Conversations>| {
        while let Ok(command) = conversations.pending.try_recv() {
            if let RuntimeCommand::DeleteBot { bot, reply } = command {
                let result = delete_bot(world, &mut conversations, bot);
                let _ = reply.send(result);
            }
        }
    });
}

fn resolve_model(world: &mut World, snapshot: &ModelAdmissionSnapshot) -> Option<Connection> {
    match providers::resolve(snapshot) {
        Ok(connection) => Some(connection),
        Err(error) => {
            metheus_daemon_core::logging::failure(
                "model_connection_failed",
                "Could not initialize the admitted model connection",
                &error,
            );
            world.write_message(rig_harness::AppExit::error());
            None
        }
    }
}

impl Conversations {
    fn root(
        &mut self,
        world: &mut World,
        bot: Uuid,
        history: Option<RestoredConversation>,
        model: Connection,
        first: &mut HashSet<Uuid>,
    ) -> Entity {
        if let Some(&agent) = self.roots.get(&bot) {
            // Rig can accept several messages into one new Turn in the same frame.
            if world.get::<ActiveTurn>(agent).is_none()
                && first.insert(bot)
                && world
                    .get::<Connection>(agent)
                    .is_none_or(|old| !Arc::ptr_eq(&old.spec, &model.spec))
            {
                let choice = ModelChoice(model.spec.reference());
                world.entity_mut(agent).insert((model, choice));
            }
            return agent;
        }
        let profile = history
            .expect("admission restores the profile for a new root")
            .bot;
        let tools = world.resource::<ConversationTools>();
        let tools = ToolAccess::only(tools.all());
        let choice = ModelChoice(model.spec.reference());
        let work_dir = world
            .get_resource::<WorkspaceRoot>()
            .map(|workspace| WorkDir(workspace.0.clone()));
        let mut agent = spawn_root(
            world,
            (
                AgentId(bot.to_string()),
                Name::new(profile.name),
                duties::system_prompt(profile.duties.as_deref()),
                BotAgent(bot),
                Conversation::default(),
                LiveSources::default(),
                model,
                choice,
                tools,
            ),
        );
        if let Some(dir) = work_dir {
            agent.insert(dir);
        }
        let agent = agent.id();
        self.roots.insert(bot, agent);
        first.insert(bot);
        agent
    }

    fn start_scheduled(&mut self, world: &mut World, run: Run, first: &mut HashSet<Uuid>) {
        let Run {
            id,
            bot,
            task,
            stage,
        } = run;
        let destination = match &stage {
            Stage::Precheck(_) => DestinationKind::Daemon,
            Stage::Action(_) => DestinationKind::Model,
        };
        world.resource::<Journal>().store.activities.start(
            bot,
            id,
            ActivityKind::ScheduledTask,
            &task.name,
            destination,
        );
        match stage {
            Stage::Precheck(definition) => scheduled_tasks::check(world, id, bot, task, definition),
            Stage::Action(action) => {
                if let Some(snapshot) = action.model {
                    let Some(model) = resolve_model(world, &snapshot) else {
                        return;
                    };
                    let root = self.root(world, bot, action.history, model.clone(), first);
                    scheduled_tasks::spawn(
                        world,
                        root,
                        id,
                        task,
                        action.finding,
                        model,
                        &action.completed_effects,
                    );
                } else {
                    scheduled_tasks::model_unconfigured(world, id);
                }
            }
        }
    }

    fn complete_prechecks(&mut self, world: &mut World, first: &mut HashSet<Uuid>) {
        for (bot, id, observation) in scheduled_tasks::completed_checks(world) {
            let history = self.scheduled_history(bot);
            match world
                .resource::<Writer>()
                .0
                .complete_precheck(id, observation, history)
            {
                Ok(Some(run)) => self.start_scheduled(world, run, first),
                Ok(None) => {
                    world.resource::<Journal>().store.activities.finish(
                        bot,
                        id,
                        ActivityKind::ScheduledTask,
                        TerminalStatus::Completed,
                        None,
                    );
                }
                Err(_) => {
                    let problem = metheus_protocol::ProblemKind::Daemon(
                        metheus_protocol::Problem::StorageFailed,
                    );
                    world.resource::<Journal>().store.activities.finish(
                        bot,
                        id,
                        ActivityKind::ScheduledTask,
                        TerminalStatus::Failed,
                        Some(&problem),
                    );
                    world.write_message(rig_harness::AppExit::error());
                    return;
                }
            }
        }
    }

    fn scheduled_history(&self, bot: Uuid) -> History {
        if self.roots.contains_key(&bot) {
            History::Live
        } else {
            History::Restore
        }
    }

    fn start_due(&mut self, world: &mut World, first: &mut HashSet<Uuid>) {
        let mut alarms = world.query_filtered::<Entity, (With<Alarm>, With<Due>)>();
        let due: Vec<_> = alarms.iter(world).collect();
        for entity in due {
            let alarm = world
                .entity_mut(entity)
                .take::<Alarm>()
                .expect("due alarm is present");
            world.despawn(entity);
            let history = self.scheduled_history(alarm.bot);
            match world.resource::<Writer>().0.start_scheduled(
                alarm.bot,
                alarm.id,
                alarm.deadline,
                history,
            ) {
                Ok(Some(run)) => self.start_scheduled(world, run, first),
                Ok(None) => {}
                Err(_) => {
                    world.write_message(rig_harness::AppExit::error());
                    return;
                }
            }
        }
    }
}

fn limit_subagent_tools(
    added: On<Add<SpawnedAgent>>,
    spawned: Query<(&SpawnedAgent, Option<&RoutingInput>)>,
    access: Query<&ToolAccess>,
    (tools, computer): (
        Res<ConversationTools>,
        Option<Res<super::bot_computer::Computer>>,
    ),
    scopes: ExecutionScopes,
    parents: Query<&ForAgent>,
    mut commands: Commands,
) {
    let Ok((&SpawnedAgent(child), input)) = spawned.get(added.entity) else {
        return;
    };
    if let Ok(access) = access.get(child) {
        let scheduled = parents
            .get(added.entity)
            .is_ok_and(|parent| scopes.for_call(added.entity, parent.0).is_some());
        let routing = input
            .filter(|input| input.routes_computer(computer.as_deref()))
            .map(RoutingInput::delegated_tools);
        let allowed = tools
            .shared()
            .filter(|name| routing.as_ref().is_none_or(|permits| permits(name)))
            .chain(scheduled.then_some(DESKTOP_SHELL));
        commands.entity(child).insert(access.narrow(allowed));
    }
}

fn on_delivery(
    delivered: On<Add<DeliveredIn>>,
    incoming: Query<(&DeliveredIn, &DeliveredAs, &UserMessageOrigin, &ForAgent)>,
    mut commands: Commands,
) {
    let Ok((&DeliveredIn(turn), &DeliveredAs(entry), &UserMessageOrigin(source), &ForAgent(agent))) =
        incoming.get(delivered.entity)
    else {
        return;
    };
    let entity = delivered.entity;
    commands.queue(move |world: &mut World| {
        let stream = world.entity_mut(entity).take::<ReplySubscriber>();
        let execution = world.entity_mut(entity).take::<ExecutionLease>();
        let desktop = world.get::<DesktopSource>(entity).copied();
        let routing = world.entity_mut(entity).take::<RoutingInput>();
        let continuation = world.entity_mut(entity).take::<ContinueWork>();
        let card_response = world.get::<CardResponseInput>(entity).is_some();
        let authored = continuation.is_none() && !card_response;
        if continuation.is_none()
            && let Some(mut observation) = world.get_mut::<LiveSources>(agent)
        {
            observation.committed(reply_entry_id(entry), source.message_id);
        }
        let conversation = world
            .get::<Conversation>(agent)
            .expect("the addressed Agent owns a Conversation");
        let index = conversation
            .index_of(entry)
            .expect("Rig recorded the delivered entry");
        let mut original = conversation
            .entry(index)
            .expect("the delivered entry is in the Conversation");
        let mut had_attachments = false;
        if let Message::User { content } = &*original.message
            && let [text, _, ..] = content.as_slice()
        {
            original.message = Arc::new(Message::User {
                content: vec![text.clone()],
            });
            had_attachments = true;
        }
        let mut turn = world.entity_mut(turn);
        if card_response {
            turn.insert(CardResponseInput);
        }
        let mut delivery = turn.entry::<TurnDelivery>().or_default().into_mut();
        debug_assert!(delivery.messages.last().is_none_or(|prev| {
            prev.source.bot == source.bot && prev.source.message_id < source.message_id
        }));
        delivery.messages.push(DeliveredUser {
            id: entry,
            source,
            original,
            authored,
            continuation: continuation.is_some(),
            had_attachments,
            routing,
            desktop,
        });
        delivery.streams.extend(stream.map(|stream| stream.0));
        delivery.executions.extend(execution.map(|lease| lease.0));
        if let Some(continuation) = continuation {
            turn.insert(continuation);
        }
        turn.insert_if_new(DutyTurn::default());
    });
}

fn on_turn(
    added: On<Add<TurnOf>>,
    turns: Query<&TurnOf>,
    roots: Query<(), With<BotAgent>>,
    journal: Res<Journal>,
    mut commands: Commands,
) {
    if let Ok(&TurnOf(agent)) = turns.get(added.entity)
        && roots.contains(agent)
    {
        // Report-only Turns can be admitted without any conversation_work row.
        commands.entity(added.entity).insert((
            ReplyTurn {
                id: Uuid::new_v4(),
                streamed: false,
                started_reports: 0,
                model: None,
                last_interim: None,
            },
            ExecutionLease(journal.store.admit_execution()),
        ));
    }
}

fn on_model_request(
    built: On<Add<ModelRequest>>,
    calls: Query<(&CallOf, &ForAgent, &Effect, &ModelRequest), With<TurnCall>>,
    mut turns: Query<(
        &mut ReplyTurn,
        Option<&DeliveredReports>,
        Option<&mut TurnDelivery>,
    )>,
    roots: Query<&BotAgent>,
    writer: Res<Writer>,
    journal: Res<Journal>,
    mut commands: Commands,
) {
    let Ok((&CallOf(turn), &ForAgent(agent), effect, request)) = calls.get(built.entity) else {
        return;
    };
    let (Ok(&BotAgent(bot)), Ok((mut reply, reports, mut delivery))) =
        (roots.get(agent), turns.get_mut(turn))
    else {
        return;
    };
    let subscribers = delivery
        .as_ref()
        .map_or(0, |delivery| delivery.streams.len());
    if let Some(previous) = reply.model.filter(|step| step.effect != effect.id()) {
        // Steering can replace a streamed step before it commits an answer or any tools.
        let streams = delivery
            .as_ref()
            .map_or(&[][..], |delivery| delivery.admitted_streams(previous));
        journal
            .store
            .discard_reply_segment(bot, previous.position, streams);
    }
    reply.begin_model_step(effect.id(), subscribers);
    let new_reports = reports.map_or(&[][..], |reports| &reports.0[reply.started_reports..]);
    let new_sources = delivery
        .as_ref()
        .map_or(&[][..], |delivery| &delivery.messages[delivery.started..]);
    if !new_sources.is_empty() || !new_reports.is_empty() {
        let sources = new_sources.iter().map(|user| user.source).collect();
        let Ok(started) = writer
            .0
            .started(bot, reply.id, sources, new_reports.to_vec())
        else {
            commands
                .entity(built.entity)
                .try_insert_if_new(Outcome::refused("work could not be stored"));
            return;
        };
        let activity = if new_sources.is_empty() {
            ActivityStart::DelegatedReport
        } else {
            ActivityStart::Message
        };
        journal
            .store
            .begin_activity(bot, reply.id, started, activity);
        reply.started_reports += new_reports.len();
        if let Some(delivery) = &mut delivery {
            delivery.started = delivery.messages.len();
        }
    }
    let Some(mut delivery) = delivery else {
        return;
    };
    let source = request.history.as_ref().and_then(|history| {
        delivery
            .messages
            .iter()
            .rev()
            .find(|delivered| history.index_of(delivered.id).is_some())
            .map(|delivered| {
                let input = ModelUserInput {
                    entry: delivered.id,
                    authored: delivered.authored,
                };
                (effect.id(), delivered.source, input, delivered.desktop)
            })
    });
    let mut call = commands.entity(built.entity);
    delivery.source = source;
    if let Some((_, source, input, desktop)) = delivery.source {
        call.insert((UserMessageOrigin(source), input));
        if let Some(routing) = delivery.routing(input) {
            call.insert(routing);
        }
        if let Some(desktop) = desktop {
            call.insert(desktop);
        }
    }
}

fn on_tool_request(
    added: On<Add<ToolRequest>>,
    calls: Query<(&CallOf, &Effect, &ForAgent, &ToolRequest, &InReply)>,
    turns: Query<(&ReplyTurn, Option<&TurnDelivery>, Option<&DeliveredReports>)>,
    roots: Query<(&BotAgent, &AgentId)>,
    mut journal: ResMut<Journal>,
    mut commands: Commands,
) {
    let Ok((&CallOf(turn), effect, &ForAgent(agent), tool, place)) = calls.get(added.entity) else {
        return;
    };
    let Ok((reply, delivery, reports)) = turns.get(turn) else {
        return;
    };
    let input = delivery
        .and_then(|delivery| delivery.source)
        .filter(|(id, ..)| effect.parent == Some(*id));
    let mut call = commands.entity(added.entity);
    if let Some((_, source, input, desktop)) = input {
        call.insert((UserMessageOrigin(source), input));
        if let Some(routing) = delivery.and_then(|delivery| delivery.routing(input)) {
            call.insert(routing);
        }
        if let Some(desktop) = desktop {
            call.insert(desktop);
        }
    }
    if let Ok(bot) = roots.get(agent)
        && let Some(origin) = journal.prepare_delegation(
            input.map(|(_, source, _, _)| source),
            reports,
            bot,
            reply.id,
            tool,
            place,
        )
    {
        call.insert(origin);
    }
}

#[derive(Component)]
struct ModelTurnFailure(TurnFailure);

type CurrentModelCall = (With<ModelRequest>, Without<SupersededBy>);
type CurrentTurnCall = (With<TurnCall>, Without<SupersededBy>);
type NewReplyCall = (Added<InReply>, Without<Admitted>);

fn on_model_call_settled(
    added: On<Add<Settled>>,
    calls: Query<(&ForAgent, &CallOf, &Outcome, Has<super::StreamedModelCall>), CurrentModelCall>,
    roots: Query<(), With<BotAgent>>,
    mut commands: Commands,
) {
    let Ok((&ForAgent(agent), &CallOf(turn), outcome, streamed)) = calls.get(added.entity) else {
        return;
    };
    if roots.get(agent).is_err() {
        return;
    }
    let progress = if streamed {
        StreamProgress::AfterOutput
    } else {
        StreamProgress::BeforeOutput
    };
    let failure = match &outcome.0 {
        Err(error) => Some(classify_model_error(error, progress)),
        Ok(Answered::Completion(response)) if turn_delivered_no_answer(&response.choice) => {
            Some(TurnFailure::EmptyModelReply)
        }
        Ok(_) => None,
    };
    let mut turn = commands.entity(turn);
    if let Some(failure) = failure {
        turn.try_insert(ModelTurnFailure(failure));
    } else {
        turn.try_remove::<ModelTurnFailure>();
    }
}

type ReplySettlement = Or<(With<Turn>, (With<Incoming>, With<UserMessageOrigin>))>;

fn on_settled(
    added: On<Add<Settled>>,
    settled: Query<&ForAgent, ReplySettlement>,
    mut deliveries: Query<&mut TurnDelivery>,
    mut roots: Query<(&mut Conversation, &mut LiveSources), With<BotAgent>>,
    incomplete: Query<&ContextRefusal>,
    mut conversations: ResMut<Conversations>,
) {
    let Ok(&ForAgent(agent)) = settled.get(added.entity) else {
        return;
    };
    let Ok((mut conversation, mut sources)) = roots.get_mut(agent) else {
        return;
    };
    let mut started = Vec::new();
    if let Ok(mut delivery) = deliveries.get_mut(added.entity) {
        started.extend(
            delivery.messages[..delivery.started]
                .iter()
                .map(|user| user.source.message_id),
        );
        delivery.only_card_responses = delivery.started > 0
            && delivery.messages[..delivery.started]
                .iter()
                .all(|user| !user.authored && !user.continuation);
        let context_refused = incomplete.get(added.entity).is_ok();
        // Keep durable input identity across settlement. Context refusals must
        // never feed the failed live entry into a later, independent Turn.
        for user in delivery.messages.drain(..) {
            if context_refused || user.continuation {
                sources.retire([user.id]);
                continue;
            }
            let range = match conversation.index_of(user.id) {
                Some(index) if user.had_attachments => index..index + 1,
                Some(_) => continue,
                None => {
                    let index = conversation
                        .entries()
                        .position(|entry| entry.id > user.id)
                        .unwrap_or_else(|| conversation.messages().len());
                    index..index
                }
            };
            conversation.restore(range, [user.original], Author::plugin("metheus-daemon"));
        }
    }
    conversations.settled.push((added.entity, started));
}

fn stream_deltas(
    mut deltas: MessageReader<StreamDelta>,
    calls: Query<(&CallOf, &ForAgent, &Effect), CurrentTurnCall>,
    roots: Query<&BotAgent>,
    mut turns: Query<(&mut ReplyTurn, Option<&TurnDelivery>)>,
    journal: Res<Journal>,
) {
    for delta in deltas.read() {
        let (StreamEvent::Text { text, .. }, Ok((&CallOf(turn), &ForAgent(agent), effect))) =
            (&delta.event, calls.get(delta.effect))
        else {
            continue;
        };
        let (Ok(&BotAgent(bot)), Ok((mut turn, delivery))) =
            (roots.get(agent), turns.get_mut(turn))
        else {
            continue;
        };
        let Some(step) = turn.model.filter(|step| step.effect == effect.id()) else {
            continue;
        };
        if text.is_empty() {
            continue;
        }
        turn.streamed = true;
        let fragment = ReplyFragment {
            turn_id: step.position.turn_id,
            segment: step.position.segment,
            text: text.clone(),
        };
        let streams = delivery.map_or(&[][..], |delivery| delivery.admitted_streams(step));
        journal.store.publish_fragment(bot, fragment, streams);
    }
}

#[derive(Component)]
struct InterimReplySaveFailed;

/// Rig adds InReply to the siblings in Commit, after appending their accepted
/// assistant entry. BetweenStages runs before Admit builds or gates any of those calls.
fn commit_interim_replies(
    calls: Query<(Entity, &CallOf, &ForAgent, &Effect, &InReply), NewReplyCall>,
    mut turns: Query<(&mut ReplyTurn, Option<&TurnDelivery>, Option<&TurnOutcome>)>,
    mut roots: Query<(&BotAgent, &Conversation, &mut LiveSources)>,
    scopes: ExecutionScopes,
    writer: Res<Writer>,
    journal: Res<Journal>,
    mut commands: Commands,
) {
    for (call, &CallOf(turn_entity), &ForAgent(agent), effect, place) in &calls {
        let at = place.at();
        // The first sibling is present even if Rig refused it. All siblings share its entry.
        if at.index != 0 || scopes.for_call(call, agent).is_some() {
            continue;
        }
        let (Ok((mut turn, delivery, ending)), Ok((&BotAgent(bot), history, mut sources))) =
            (turns.get_mut(turn_entity), roots.get_mut(agent))
        else {
            continue;
        };
        if turn.last_interim == Some(at.reply)
            || matches!(
                ending,
                Some(TurnOutcome::Failed(_) | TurnOutcome::Stopped(_))
            )
        {
            continue;
        }
        let Some(step) = turn.model.filter(|step| effect.parent == Some(step.effect)) else {
            continue;
        };
        let entry = history
            .index_of(at.reply)
            .and_then(|index| history.messages().get(index));
        let Some(Message::Assistant(message)) = entry.map(|message| &**message) else {
            continue;
        };
        let streams = delivery.map_or(&[][..], |delivery| delivery.admitted_streams(step));
        let Some(text) = interim_text(message) else {
            journal
                .store
                .discard_reply_segment(bot, step.position, streams);
            continue;
        };
        let entry = reply_entry_id(at.reply);
        match writer
            .0
            .commit_interim_reply(bot, step.position, entry, text, streams)
        {
            Ok(id) => {
                sources.committed(entry, id);
                turn.last_interim = Some(at.reply);
            }
            Err(_) => {
                let reason = "The Agent Daemon could not store the Interim Reply";
                // A failed Turn blocks dispatch. Answer its new siblings before Gate too,
                // so they never enter approval or other pre-dispatch processing.
                for (sibling, &CallOf(owner), _, _, place) in &calls {
                    if owner == turn_entity && place.at().reply == at.reply {
                        commands
                            .entity(sibling)
                            .try_insert_if_new(Outcome::refused(reason));
                    }
                }
                commands
                    .entity(turn_entity)
                    .insert((InterimReplySaveFailed, TurnOutcome::Failed(reason.into())));
            }
        }
    }
}

pub(super) fn interim_text(message: &AssistantMessage) -> Option<String> {
    let text = message.text();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut calls = message.tool_calls().peekable();
    let first = calls.next()?;
    if first.function.name.as_str() == SET_STATUS && calls.peek().is_none() {
        return None;
    }
    let echoes_status = std::iter::once(first).chain(calls).any(|call| {
        call.function.name.as_str() == SET_STATUS
            && call
                .function
                .arguments
                .get("text")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|phrase| phrase.trim() == trimmed)
    });
    (!echoes_status).then(|| trimmed.to_owned())
}

fn terminal_reply(
    message: &AssistantMessage,
    staged: ReplyParts,
    has_interim: bool,
    delivery: Option<&TurnDelivery>,
) -> Option<Option<Reply>> {
    let failed = message.stop.as_ref().is_some_and(StopReason::is_failure);
    let mut reply = Reply {
        text: message.text(),
        parts: if failed { Default::default() } else { staged },
    };
    if reply.is_image_only() {
        reply.text.clear();
    }
    if reply.text.trim().is_empty()
        && !reply.parts.updates.is_empty()
        && !delivery.is_some_and(|input| input.only_card_responses)
    {
        reply.text = reply
            .parts
            .updates
            .iter()
            .filter_map(|card| match card {
                metheus_daemon_core::cards::CardPart::BotCard { summary, .. } => {
                    Some(summary.as_str())
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n");
    }
    if !reply.is_empty() {
        Some(Some(reply))
    } else if has_interim && matches!(message.stop.as_ref(), Some(StopReason::Stop)) {
        Some(None)
    } else {
        None
    }
}

fn finish_turns(world: &mut World) {
    world.resource_scope(|world, mut conversations: Mut<Conversations>| {
        let conversations = &mut *conversations;
        for (settled, started) in conversations.settled.drain(..) {
            let Some(&ForAgent(agent)) = world.get::<ForAgent>(settled) else {
                continue;
            };
            let Some(&BotAgent(bot)) = world.get::<BotAgent>(agent) else {
                continue;
            };
            let reply = world.get::<Turn>(settled).and_then(|turn| {
                let conversation = world.get::<Conversation>(agent)?;
                let (_, record) = conversation
                    .turns()
                    .rev()
                    .find(|(_, record)| record.index == turn.index)?;
                match record.end {
                    Some(TurnEnd::Answered { answer }) => answer,
                    _ => None,
                }
            });
            let undelivered = if world.get::<DeliveredIn>(settled).is_none() {
                world
                    .get::<UserMessageOrigin>(settled)
                    .map(|source| source.0.message_id)
            } else {
                None
            };

            let staged = match world.get::<Turn>(settled).map(|turn| turn.index) {
                Some(turn) => world
                    .get_mut::<StagedReply>(agent)
                    .map_or_else(Default::default, |mut staged| staged.take(turn)),
                None => Default::default(),
            };
            let mut settled = world.entity_mut(settled);
            let cancelled = settled.contains::<super::bot_computer::help::Cancelled>();
            let answer = match settled.get::<TurnOutcome>() {
                Some(TurnOutcome::Stopped(_)) if cancelled => Some(None),
                Some(TurnOutcome::Answered(Message::Assistant(message))) => terminal_reply(
                    message,
                    staged,
                    settled
                        .get::<ReplyTurn>()
                        .is_some_and(ReplyTurn::has_interim_reply),
                    settled.get::<TurnDelivery>(),
                ),
                _ => None,
            };
            let answer = answer.ok_or_else(|| {
                if settled.contains::<InterimReplySaveFailed>() {
                    return TurnFailure::InterimReplyUnsaved;
                }
                if let Some(context) = settled.get::<ContextRefusal>() {
                    return match context {
                        ContextRefusal::BeforeTools => TurnFailure::ContextRetryable,
                        ContextRefusal::AfterTools => TurnFailure::ContextAfterTools,
                    };
                }
                if let Some(failure) = settled.get::<ModelTurnFailure>() {
                    return failure.0;
                }
                if matches!(settled.get::<TurnOutcome>(), Some(TurnOutcome::Answered(_))) {
                    TurnFailure::EmptyModelReply
                } else {
                    TurnFailure::BotFailed
                }
            });
            let duties = settled
                .take::<DutyTurn>()
                .filter(|_| !cancelled)
                .and_then(|turn| turn.replacement);
            let turn = settled.take::<ReplyTurn>();
            let (mut streams, mut executions) = settled
                .take::<TurnDelivery>()
                .map_or_else(Default::default, |delivery| {
                    (delivery.streams, delivery.executions)
                });
            executions.extend(settled.take::<ExecutionLease>().map(|lease| lease.0));
            if let Some(stream) = settled.take::<ReplySubscriber>() {
                streams.push(stream.0);
            }
            let reports = settled
                .take::<DeliveredReports>()
                .map_or_else(Vec::new, |reports| reports.0);
            if answer.is_ok()
                || !streams.is_empty()
                || !started.is_empty()
                || undelivered.is_some()
                || !reports.is_empty()
                || turn.as_ref().is_some_and(ReplyTurn::has_interim_reply)
                || settled.contains::<InterimReplySaveFailed>()
            {
                world.resource::<Writer>().0.settled(SettledTurn {
                    bot,
                    turn_id: turn.map_or_else(Uuid::new_v4, |turn| turn.id),
                    answer,
                    reply: reply.map(reply_entry_id),
                    duties,
                    work: Settlement {
                        started,
                        undelivered,
                        reports,
                    },
                    streams,
                    executions,
                });
            } else if let Some(turn) = turn.filter(|turn| turn.streamed) {
                world
                    .resource::<Writer>()
                    .0
                    .settle_provisional(bot, turn.id);
            }
        }
    });
}
