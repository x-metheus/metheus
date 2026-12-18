//! Daemon commands, planning requests, and lifecycle notifications for the Agent runtime.

use std::process::ExitCode;

use futures::future::BoxFuture;
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;
use uuid::Uuid;

use crate::attachments::PromptAttachment;
use crate::cards::CardResponse;
use crate::conversation_writer::{ReplySink, WriterError};
use crate::reply_entry_id::ReplyEntryId;
use crate::store::autonomous_tasks::{DutyRevisionId, Planning};
use crate::store::scheduled_tasks::{Arguments, Plan, Run, events::Event as TriggerEvent};
use crate::store::work::{Continuation, UserMessageSource};
use crate::store::{ActiveExecution, RestoredConversation};

pub enum RuntimeCommand {
    DeleteBot {
        bot: Uuid,
        reply: oneshot::Sender<Result<bool, WriterError>>,
    },
    Message(TurnRequest),
    Recover(UserMessageSource),
    Collaboration(CollaborationWake),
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
        /// None leaves duties unchanged. Some(None) clears them.
        duties: Option<Option<String>>,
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
    pub fn reject(self) -> RuntimeUnavailable {
        if let Self::DeleteBot { reply, .. } = self {
            let _ = reply.send(Err(WriterError::RuntimeUnavailable));
        }
        RuntimeUnavailable
    }
}

/// A wake carries no prompt, model authority or permission to send. The writer
/// closes the signal when this work is cancelled, replaced or settled.
#[derive(Clone)]
pub struct CollaborationWake {
    pub work: crate::store::collaboration::Work,
    pub deadline: Instant,
    pub(crate) signal: watch::Receiver<()>,
}

impl CollaborationWake {
    pub fn stopped(&self) -> bool {
        self.signal.has_changed().is_err() || Instant::now() >= self.deadline
    }

    pub async fn cancelled(&mut self) {
        let _ = self.signal.changed().await;
    }
}

/// An admitted input. The foreground scheduler selects the model at Turn start.
pub struct TurnRequest {
    pub bot: Uuid,
    pub history: Option<RestoredConversation>,
    pub message_id: i64,
    pub text: String,
    pub card_response: Option<Box<CardResponse>>,
    pub attachments: Vec<PromptAttachment>,
    pub desktop: Option<Uuid>,
    pub stream: Option<ReplySink>,
    pub execution: ActiveExecution,
    pub continuation: Option<Box<Continuation>>,
}

#[derive(Debug)]
pub struct RuntimeUnavailable;

pub trait RuntimeSubmit: Send + Sync {
    /// Enqueue the command and notify the runtime in one call. Reject it if the queue is closed.
    fn submit(&self, command: RuntimeCommand) -> Result<(), RuntimeUnavailable>;

    /// Completes when the runtime stops accepting commands.
    fn closed(&self) -> BoxFuture<'_, ()>;
}

pub struct PlanningProposal {
    pub bot: Uuid,
    pub revision: DutyRevisionId,
    pub arguments: Arguments,
}

pub trait RuntimePlanning: Send + Sync {
    /// Return the model work itself so dropping the future cancels the call.
    fn dispatch(&self, request: Planning) -> BoxFuture<'static, Option<PlanningProposal>>;
}

/// Notify the runtime when work must stop and when the process can exit.
pub trait RuntimeShutdown: Send + Sync {
    fn cancel_work(&self);
    fn exit_ready(&self);
}

#[derive(Debug, PartialEq)]
pub enum ExitOutcome {
    Exit(ExitCode),
    Restart,
}

#[cfg(any(test, feature = "test-util"))]
pub mod test_support {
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

    pub struct NoPlanning;

    impl RuntimePlanning for NoPlanning {
        fn dispatch(&self, _: Planning) -> BoxFuture<'static, Option<PlanningProposal>> {
            Box::pin(async { None })
        }
    }
}
