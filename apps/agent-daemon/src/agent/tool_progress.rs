//! Journal tool attempts and dispatch user-confirmed retries through Rig.

use std::collections::HashMap;
use std::sync::{Arc, mpsc as sync};

use metheus_protocol::Problem;
use rig_basics::subagents::{MESSAGE, TASK, WAIT};
use rig_core::completion::{CompletionResponse, FinishReason};
use rig_core::effect::{Answered, Disposition, EffectId};
use rig_core::error::ErrorKind;
use rig_core::message::{Origin, ToolCall};
use rig_core::tool::ToolErrorKind;
use rig_harness::prelude::*;
use tokio::sync::mpsc;
use uuid::Uuid;

use super::conversation::{BotAgent, ConversationTools, TurnDelivery, UserMessageSource};
use super::execution_permissions::ExecutionScopes;
use crate::activity_problems;
use crate::api::ConversationCommand;
use crate::desktop_tools::{DesktopApproval, Target, is_desktop_tool};
use crate::host_tools::WorkspaceRoot;
use crate::logging::agent_wait;
use crate::store::{ToolDestination, ToolInput, ToolOffer, ToolProgress, ToolRetry, ToolStatus};

struct Attempt {
    bot: Uuid,
    event: ToolProgress,
    offer: Option<ToolOffer>,
    desktop_approval: Option<DesktopApproval>,
    retry: Option<ActiveRetry>,
    scheduled: bool,
}

struct ActiveRetry {
    call: Entity,
    temporary_agent: Option<Entity>,
}

#[derive(Resource)]
pub(super) struct Progress {
    outgoing: mpsc::UnboundedSender<ConversationCommand>,
    active: HashMap<EffectId, Attempt>,
    capture_replies: HashMap<EffectId, Attempt>,
}

/// Recall retains the original upper bound on the searchable message history.
#[derive(Component)]
pub(crate) struct RetryRecall {
    pub(crate) bot: Uuid,
    pub(crate) through: i64,
}

const RETRY_GUIDANCE: &str = "If the user asks to retry a failed tool call or Subagent operation, \
    direct them to select and confirm it in Conversation activity. If the request could refer to \
    multiple tool calls, ask which call they mean. If it could refer to different operations, ask \
    which operation they mean. Wait for confirmation before repeating the operation.";

pub(super) fn add(app: &mut App, outgoing: mpsc::UnboundedSender<ConversationCommand>) {
    app.insert_resource(Progress {
        outgoing,
        active: HashMap::new(),
        capture_replies: HashMap::new(),
    })
    .add_observer(started)
    .add_observer(bind_capture_retry)
    .add_observer(|added: On<Add<BotAgent>>, mut commands: Commands| {
        commands.spawn((
            PromptSection::new(
                PromptSection::ORDER_ROLE + 3,
                "tool_retries",
                RETRY_GUIDANCE,
            ),
            SectionOf(added.entity),
        ));
    })
    .add_systems(AgentPass, journal.in_set(GateSystems::After));
}

fn bind_capture_retry(
    added: On<Add<ToolRequest>>,
    calls: Query<&Effect>,
    mut progress: ResMut<Progress>,
) {
    if let Ok(effect) = calls.get(added.entity)
        && let Some(parent) = effect.parent
        && let Some(attempt) = progress.capture_replies.remove(&parent)
    {
        progress.active.insert(effect.id(), attempt);
    }
}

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

fn running(request: &ToolRequest) -> ToolProgress {
    ToolProgress {
        id: Uuid::new_v4(),
        name: request.call.function.name.to_string(),
        status: ToolStatus::Running,
        device: None,
        reason: None,
        problem: None,
        kind: None,
        retry: None,
        retry_of: None,
        subagent: false,
        credential_recovery: false,
    }
}

type JournalCalls<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static Effect,
        &'static ForAgent,
        &'static ToolRequest,
        Option<&'static Footprint>,
        Option<&'static Target>,
        Option<&'static UserMessageSource>,
        Option<&'static CallOf>,
    ),
    (
        With<Admitted>,
        Without<Started>,
        Without<Settled>,
        Without<Outcome>,
    ),
>;

fn journal(
    calls: JournalCalls,
    agents: Query<(Option<&BotAgent>, Option<&SpawnedBy>)>,
    (deliveries, scopes): (Query<&TurnDelivery>, ExecutionScopes),
    access: Query<&ToolAccess>,
    tools: Res<ConversationTools>,
    mut progress: ResMut<Progress>,
    mut commands: Commands,
) {
    for (entity, effect, &ForAgent(agent), request, footprint, target, source, turn) in &calls {
        let name = request.call.function.name.as_str();
        if matches!(
            name,
            super::bot_cards::SHOW_CARD | super::bot_cards::CARD_COMPONENTS
        ) {
            // Turn-scoped card tools cannot be retried as standalone calls.
            continue;
        }
        // Delegation and turn-scoped controls keep their own lifecycle and authorization.
        if progress.active.contains_key(&effect.id())
            || matches!(
                name,
                TASK | MESSAGE
                    | WAIT
                    | super::redirect::REDIRECT_WORK
                    | crate::duties::SET_DUTIES
                    | super::bot_questions::ASK_QUESTION
                    | super::scheduled_tasks::DISCOVER_TOOL
                    | "stop_work"
                    | "work_status"
                    | crate::mcp::CALL
            )
            || !tools.shared.contains(&name) && !tools.root_only.contains(&name)
            || request.call.function.invalid_arguments.is_some()
            || !access.get(agent).is_ok_and(|access| access.allows(name))
        {
            continue;
        }
        let Some(bot) = owning_bot(agent, &agents) else {
            continue;
        };
        let destination = match target {
            Some(target) => ToolDestination::Desktop(target.device),
            None if is_desktop_tool(name) => continue,
            None => ToolDestination::Daemon,
        };
        let recall_through = (name == crate::recall::TOOL_NAME).then(|| {
            turn.and_then(|turn| deliveries.get(turn.0).ok())
                .and_then(TurnDelivery::first_user)
                .map_or(i64::MAX, |user| user.message_id - 1)
        });
        let execution = scopes.for_call(entity, agent);
        // A standalone retry cannot attach images to the original reply.
        let input = (name != super::reply_images::NAME).then(|| ToolInput {
            function: request.call.function.clone(),
            destination,
            source: source.map(|source| source.message_id),
            recall_through,
            may_change_external_state: footprint.is_none_or(|footprint| !footprint.0.reads_only()),
            execution,
        });
        let mut event = running(request);
        event.device = target.map(|target| target.name.clone());
        let attempt = Attempt {
            bot,
            event: event.clone(),
            offer: input.as_ref().map(|input| input.offer(true)),
            desktop_approval: target.map(|target| target.approval.clone()),
            retry: None,
            scheduled: execution.is_some(),
        };
        let (committed, result) = sync::sync_channel(1);
        if progress
            .outgoing
            .send(ConversationCommand::Tool {
                bot,
                event,
                input,
                committed: Some(committed),
            })
            .is_err()
            || !agent_wait("start_tool", || result.recv()).unwrap_or(false)
        {
            commands
                .entity(entity)
                .try_insert_if_new(Outcome::refused("tool call could not be stored"));
            commands.write_message(rig_harness::AppExit::error());
            return;
        }
        progress.active.insert(effect.id(), attempt);
    }
}

fn started(
    started: On<Add<Started>>,
    calls: Query<(&Effect, &ForAgent, &ToolRequest)>,
    agents: Query<(Option<&BotAgent>, Option<&SpawnedBy>)>,
    mut progress: ResMut<Progress>,
) {
    let Ok((effect, &ForAgent(agent), request)) = calls.get(started.entity) else {
        return;
    };
    if progress.active.contains_key(&effect.id())
        || request.call.function.name.as_str() == crate::mcp::CALL
    {
        return;
    }
    let Some(bot) = owning_bot(agent, &agents) else {
        return;
    };
    let event = running(request);
    let _ = progress.outgoing.send(ConversationCommand::Tool {
        bot,
        event: event.clone(),
        input: None,
        committed: None,
    });
    progress.active.insert(
        effect.id(),
        Attempt {
            bot,
            event,
            offer: None,
            desktop_approval: None,
            retry: None,
            scheduled: false,
        },
    );
}

pub(super) fn dispatch(world: &mut World, retry: ToolRetry, root: Option<Entity>) {
    if let ToolDestination::Mcp(binding) = retry.input.destination {
        let registry = world.resource::<crate::mcp::Registry>().clone();
        world
            .resource::<TokioRuntime>()
            .0
            .spawn(async move { registry.retry(retry, binding).await });
        return;
    }
    let ToolRetry {
        bot,
        mut event,
        input,
        desktop,
        ..
    } = retry;
    let name = input.function.name.as_str();
    let tools = world.resource::<ConversationTools>();
    let allowed = (tools.shared.contains(&name) || tools.root_only.contains(&name))
        && root.is_none_or(|root| {
            world
                .get::<ToolAccess>(root)
                .is_some_and(|access| access.allows(name))
        });
    if !allowed {
        event.status = ToolStatus::Failed;
        event.problem = Some(activity_problems::problem(
            Problem::ToolPermissionDenied,
            "This Bot no longer has access to the tool.",
        ));
        let _ = world
            .resource::<Progress>()
            .outgoing
            .send(ConversationCommand::Tool {
                bot,
                event,
                input: None,
                committed: None,
            });
        return;
    }
    let offer = input.offer(true);
    if name == super::credential_requests::NAME && input.execution.is_none() {
        let agent = root.expect("capture retry was admitted to a Bot Conversation");
        let turn = world.spawn(TurnOf(agent)).id();
        let call = ToolCall::from_wire(format!("retry_{}", event.id.simple()), input.function);
        // Let Rig commit the confirmed call as a tool-only reply and own its continuation.
        let confirmed = CompletionResponse::new(
            vec![AssistantContent::ToolCall(call)],
            Default::default(),
            Origin::new("metheus.retry", "metheus", "confirmed-credential-request"),
            serde_json::Value::Null,
        )
        .with_finish_reason(FinishReason::ToolCalls);
        let effect = world
            .spawn((
                TurnCall,
                CallOf(turn),
                ForAgent(agent),
                Effect::default().with_purpose("credential-retry"),
                Outcome(Ok(Answered::Completion(Arc::new(confirmed)))),
            ))
            .get::<Effect>()
            .expect("TurnCall effect")
            .id();
        world.resource_mut::<Progress>().capture_replies.insert(
            effect,
            Attempt {
                bot,
                event,
                offer: Some(offer),
                desktop_approval: None,
                retry: None,
                scheduled: false,
            },
        );
        return;
    }
    let agent = root.unwrap_or_else(|| {
        let work_dir = world
            .get_resource::<WorkspaceRoot>()
            .map(|workspace| WorkDir(workspace.0.clone()));
        let mut agent = world.spawn((
            AgentId(format!("tool-retry:{}", event.id)),
            ToolAccess::only([name]),
        ));
        if let Some(dir) = work_dir {
            agent.insert(dir);
        }
        agent.id()
    });
    let mut call = world.spawn((
        ToolRequest {
            call: ToolCall::from_wire("", input.function),
        },
        ForAgent(agent),
        super::host_approval::RetryBot(bot),
    ));
    if let Some(scope) = input.execution {
        call.insert(scope);
    }
    let desktop_approval = desktop.as_ref().map(|target| target.approval.clone());
    if let Some(target) = desktop {
        call.insert(target);
    }
    if let Some(message_id) = input.source {
        call.insert(UserMessageSource { bot, message_id });
    }
    if let Some(through) = input.recall_through {
        call.insert(RetryRecall { bot, through });
    }
    let effect = call
        .get::<Effect>()
        .expect("ToolRequest requires Effect")
        .id();
    let retry = ActiveRetry {
        call: call.id(),
        temporary_agent: root.is_none().then_some(agent),
    };
    world.resource_mut::<Progress>().active.insert(
        effect,
        Attempt {
            bot,
            event,
            offer: Some(offer),
            desktop_approval,
            retry: Some(retry),
            scheduled: false,
        },
    );
}

pub(super) fn discard_bot(world: &mut World, bot: Uuid) {
    let retries: Vec<_> = world
        .resource::<Progress>()
        .active
        .values()
        .filter(|attempt| attempt.bot == bot)
        .filter_map(|attempt| {
            attempt
                .retry
                .as_ref()
                .map(|retry| retry.temporary_agent.unwrap_or(retry.call))
        })
        .collect();
    for retry in retries {
        world.despawn(retry);
    }
}

pub(super) fn settled(
    mut records: MessageReader<EffectRecorded>,
    mut progress: ResMut<Progress>,
    mut commands: Commands,
) {
    for EffectRecorded(record) in records.read() {
        let mut capture_interrupted = false;
        let Some(Attempt {
            bot,
            mut event,
            offer,
            desktop_approval,
            retry,
            scheduled,
        }) = progress.active.remove(&record.id).or_else(|| {
            capture_interrupted = true;
            progress.capture_replies.remove(&record.id)
        })
        else {
            continue;
        };
        if let Some(retry) = retry {
            commands
                .entity(retry.temporary_agent.unwrap_or(retry.call))
                .try_despawn();
        }
        let outcome = record.reviewed.as_ref().unwrap_or(&record.outcome);
        if capture_interrupted
            || matches!(
                record.disposition,
                Disposition::Cancelled
                    | Disposition::Superseded
                    | Disposition::AnsweredWhileRunning
            )
        {
            event.status = ToolStatus::Cancelled;
            if event.name == super::credential_requests::NAME {
                event.status = ToolStatus::Interrupted;
                event.problem = Some(activity_problems::problem(
                    Problem::ToolCredentialCaptureInterrupted,
                    "Credential capture ended. Confirm Retry in Conversation activity to open a new request.",
                ));
                event.retry = offer;
            } else if desktop_approval.is_some_and(|approval| approval.cancel())
                && let Some(offer) = offer.filter(|offer| offer.outcome_unknown)
            {
                event.status = ToolStatus::Interrupted;
                event.problem = Some(activity_problems::problem(
                    Problem::ToolDesktopOutcomeUnknown,
                    "The desktop call was interrupted after approval. The result is unknown.",
                ));
                event.retry = Some(offer);
            }
        } else {
            let failure = match outcome {
                Ok(Answered::ToolResult { result }) if result.is_skipped() => {
                    event.status = ToolStatus::Cancelled;
                    None
                }
                Ok(Answered::ToolResult { result }) if result.is_success() => {
                    event.status = ToolStatus::Completed;
                    if matches!(event.name.as_str(), "shell" | "desktop_shell") {
                        result
                            .output()
                            .as_text()
                            .and_then(|text| rig_harness::rig_tools::split_status(text).1)
                            .filter(|status| *status != "[exit code 0]")
                            .map(|status| {
                                let exit_code = status
                                    .strip_prefix("[exit code ")
                                    .and_then(|code| code.strip_suffix(']'))
                                    .and_then(|code| code.parse().ok());
                                let code = exit_code.map_or(Problem::ToolFailed, |exit_code| {
                                    Problem::ToolCommandFailed { exit_code }
                                });
                                (
                                    activity_problems::problem(
                                        code,
                                        "The command did not complete successfully.",
                                    ),
                                    true,
                                )
                            })
                    } else {
                        None
                    }
                }
                Ok(Answered::ToolResult { result }) => {
                    let error = result.error().or_else(|| result.refusal());
                    let kind = error.map_or(ToolErrorKind::Other, |error| error.kind());
                    let dispatched = !result.is_refused() && kind != ToolErrorKind::InvalidArgs;
                    let problem = error
                        .and_then(|error| {
                            crate::mcp::activity_problem(error)
                                .or_else(|| activity_problems::credential_problem(error))
                        })
                        .unwrap_or_else(|| activity_problems::tool_error(kind));
                    Some((problem, dispatched))
                }
                Err(report) => {
                    let kind = match report.kind {
                        ErrorKind::Tool(kind) => kind,
                        ErrorKind::Denied => ToolErrorKind::PermissionDenied,
                        ErrorKind::Timeout => ToolErrorKind::Timeout,
                        _ => ToolErrorKind::Other,
                    };
                    Some((
                        activity_problems::tool_error(kind),
                        report.kind != ErrorKind::Denied,
                    ))
                }
                _ => Some((
                    activity_problems::problem(
                        Problem::ToolFailed,
                        "The tool returned an unexpected result.",
                    ),
                    true,
                )),
            };
            let desktop_error = |kind| {
                event.device.is_some()
                    && matches!(outcome, Ok(Answered::ToolResult { result }) if result.is_error_kind(kind))
            };
            let interrupted_before_approval = desktop_error(ToolErrorKind::Cancelled);
            let interrupted = interrupted_before_approval || desktop_error(ToolErrorKind::Network);
            if let Some((problem, dispatched)) = failure {
                event.status = if interrupted {
                    ToolStatus::Interrupted
                } else {
                    ToolStatus::Failed
                };
                event.problem = Some(problem);
                event.retry = offer.map(|mut offer| {
                    offer.outcome_unknown &= dispatched
                        && record.disposition == Disposition::Ran
                        && !interrupted_before_approval;
                    offer
                });
                if scheduled
                    && matches!(outcome, Ok(Answered::ToolResult { result })
                        if super::subagent_retry::credential_failure(&event.name, result).is_some())
                {
                    event.retry = None;
                }
            }
        }
        let _ = progress.outgoing.send(ConversationCommand::Tool {
            bot,
            event,
            input: None,
            committed: None,
        });
    }
}
