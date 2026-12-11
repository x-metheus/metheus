//! Daemon commands, planning requests, and lifecycle notifications for the Agent runtime.

use std::process::ExitCode;

use futures::future::BoxFuture;
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::attachments::Stored as StoredAttachment;
use crate::cards::CardResponse;
use crate::conversation_writer::{ReplySink, WriterError};
use crate::desktop_tools::DesktopSource;
use crate::reply_entry_id::ReplyEntryId;
use crate::settings::ModelAdmissionSnapshot;
use crate::store::autonomous_tasks::Planning;
use crate::store::scheduled_tasks::{Arguments, Plan, Run, events::Event as TriggerEvent};
use crate::store::work::{Continuation, UserMessageSource};
use crate::store::{ActiveExecution, RestoredConversation};

pub(crate) enum RuntimeCommand {
    DeleteBot {
        bot: Uuid,
        reply: oneshot::Sender<Result<bool, WriterError>>,
    },
    Message(TurnRequest),
    Recover(UserMessageSource),
    ArmScheduled {
        task: Uuid,
        bot: Uuid,
        deadline: Option<chrono::DateTime<chrono::Utc>>,
    },
    DisarmScheduled {
        task: Uuid,
        run: Option<Uuid>,
    },
    ScheduledEvents {
        events: Vec<TriggerEvent>,
        observed: oneshot::Sender<()>,
    },
    RunScheduled(Box<Run>),
    ReplyCommitted {
        bot: Uuid,
        source: Option<(ReplyEntryId, i64)>,
        duties: Option<String>,
    },
    /// Revisit deferred work after a settings change or a Turn settles.
    RecheckWork,
}

impl RuntimeCommand {
    pub(crate) fn arm_scheduled(plan: Plan) -> Self {
        Self::ArmScheduled {
            task: plan.id,
            bot: plan.bot,
            deadline: plan.next_occurrence,
        }
    }

    /// Report a closed runtime both to the submitter and to a pending deletion caller.
    pub(crate) fn reject(self) -> RuntimeUnavailable {
        if let Self::DeleteBot { reply, .. } = self {
            let _ = reply.send(Err(WriterError::RuntimeUnavailable));
        }
        RuntimeUnavailable
    }
}

pub(crate) struct TurnRequest {
    pub(crate) bot: Uuid,
    pub(crate) history: Option<RestoredConversation>,
    pub(crate) message_id: i64,
    pub(crate) text: String,
    pub(crate) card_response: Option<Box<CardResponse>>,
    pub(crate) attachments: Vec<StoredAttachment>,
    pub(crate) desktop: Option<DesktopSource>,
    pub(crate) model_snapshot: ModelAdmissionSnapshot,
    pub(crate) stream: Option<ReplySink>,
    pub(crate) execution: ActiveExecution,
    pub(crate) continuation: Option<Box<Continuation>>,
}

#[derive(Debug)]
pub(crate) struct RuntimeUnavailable;

pub(crate) trait RuntimeSubmit: Send + Sync {
    /// Enqueue the command and notify the runtime in one call. Reject it if the queue is closed.
    fn submit(&self, command: RuntimeCommand) -> Result<(), RuntimeUnavailable>;

    /// Completes when the runtime stops accepting commands.
    fn closed(&self) -> BoxFuture<'_, ()>;
}

pub(crate) struct PlanningProposal {
    pub(crate) bot: Uuid,
    pub(crate) revision: i64,
    pub(crate) arguments: Arguments,
}

pub(crate) trait RuntimePlanning: Send + Sync {
    /// Return the model work itself so dropping the future cancels the call.
    fn dispatch(&self, request: Planning) -> BoxFuture<'static, Option<PlanningProposal>>;
}

/// Notify the runtime when work must stop and when the process can exit.
pub(crate) trait RuntimeShutdown: Send + Sync {
    fn cancel_work(&self);
    fn exit_ready(&self);
}

#[derive(Debug, PartialEq)]
pub(crate) enum ExitOutcome {
    Exit(ExitCode),
    Restart,
}

#[cfg(test)]
pub(crate) mod test_support {
    use tokio::sync::mpsc;

    use super::*;

    impl RuntimeSubmit for mpsc::UnboundedSender<RuntimeCommand> {
        fn submit(&self, command: RuntimeCommand) -> Result<(), RuntimeUnavailable> {
            self.send(command).map_err(|error| error.0.reject())
        }

        fn closed(&self) -> BoxFuture<'_, ()> {
            Box::pin(Self::closed(self))
        }
    }

    pub(crate) struct NoPlanning;

    impl RuntimePlanning for NoPlanning {
        fn dispatch(&self, _: Planning) -> BoxFuture<'static, Option<PlanningProposal>> {
            Box::pin(async { None })
        }
    }
}
