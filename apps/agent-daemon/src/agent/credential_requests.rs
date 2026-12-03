//! The interactive tool and its Rig call lifetime.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, atomic::AtomicBool};

use bevy_tasks::AsyncComputeTaskPool;
use rig_core::tool::{ToolExecutionError, ToolResult};
use rig_harness::prelude::*;
use serde_json::json;
use tokio::{runtime::Handle, sync::oneshot, task::AbortHandle};
use uuid::Uuid;

use super::conversation::{BotAgent, ConversationTools};
use super::credential_scopes::CredentialScopes;
use super::execution_permissions::ExecutionScopes;
use super::host_approval::RetryBot;
use super::recovery::Journal;
use super::tool_progress::owning_bot;
use crate::credential_requests::{Admission, Answer, Event, Request, Status};
use crate::ephemeral_credentials::CredentialScope;
use crate::store::{Store, vault::WriteError};

pub(super) const NAME: &str = "request_credential";
pub(super) const UNATTENDED: &str = "credential_request_unattended";

type DeclinedTurns = HashMap<Entity, Arc<AtomicBool>>;

pub(super) fn register(app: &mut App) {
    app.world_mut()
        .resource_mut::<ConversationTools>()
        .shared
        .push(NAME);
    app.add_open_tool(
        NAME,
        "Pause for the user to enter a one-time credential, save one to the Credential Vault or choose a saved one. \
         Describe why it is needed, request only the required fields, and suggest destination host bindings if known. \
         Use ephemeral persistence for one-time credentials. Never ask the user to paste a secret into chat. \
         Scheduled Runs cannot prompt the user.",
        ToolOptions { footprint: Some(Touches::Independent) },
        called,
    );
}

fn called(
    called: On<ToolCalled<Request>>,
    agents: Query<(Option<&BotAgent>, Option<&SpawnedBy>)>,
    context: Query<(Option<&CallOf>, Option<&RetryBot>)>,
    (entities, scopes, credential_scopes, mut declined_turns): (
        Query<()>,
        ExecutionScopes,
        CredentialScopes,
        Local<DeclinedTurns>,
    ),
    journal: Res<Journal>,
    (runtime, wake): (Res<TokioRuntime>, Res<Wake>),
    mut commands: Commands,
) {
    let (turn, retry) = context.get(called.call).unwrap_or_default();
    let bot = retry
        .map(|retry| retry.0)
        .or_else(|| owning_bot(called.agent, &agents));
    let request = if scopes.for_call(called.call, called.agent).is_some() {
        Err(refused(
            UNATTENDED,
            "A Scheduled Task cannot ask for a credential. Add or adjust it in Desktop Settings → Credential Vault, then confirm Retry in Conversation activity.",
        ))
    } else {
        called.args.clone().validate().map_err(|error| match error {
            WriteError::Invalid(code, message) => refused(code, message),
            _ => unavailable(),
        })
    };
    let mut event = match (bot, request) {
        (Some(bot), Ok(request)) => Event {
            id: Uuid::new_v4(),
            bot,
            status: Status::Pending,
            request,
        },
        (_, Err(result)) => {
            commands.entity(called.call).insert(Outcome::from(result));
            return;
        }
        (None, Ok(_)) => {
            commands.entity(called.call).insert(Outcome::refused(
                "A credential request requires a Bot Conversation.",
            ));
            return;
        }
    };
    let scope = credential_scopes.for_capture(called.call, called.agent);
    if scope.is_none() {
        event.request.limit_to_vault();
    }
    declined_turns.retain(|turn, _| entities.get(*turn).is_ok());
    let declined = turn.map(|turn| declined_turns.entry(turn.0).or_default().clone());
    let store = journal.store.clone();
    let id = event.id;
    let cancelled = Arc::new(Mutex::new(false));
    let work = runtime.0.spawn(wait_for_answer(
        store.clone(),
        event,
        cancelled.clone(),
        declined,
        scope,
    ));
    let mut guard = Capture {
        store,
        runtime: runtime.0.clone(),
        abort: work.abort_handle(),
        cancelled,
        id: Some(id),
    };
    commands.entity(called.call).insert(Running::answering(
        AsyncComputeTaskPool::get(),
        &wake,
        async move {
            match work.await {
                Ok(result) => {
                    guard.id = None;
                    drop(guard);
                    result
                }
                Err(_) => unavailable(),
            }
        },
    ));
}

async fn wait_for_answer(
    store: Store,
    event: Event,
    cancelled: Arc<Mutex<bool>>,
    declined: Option<Arc<AtomicBool>>,
    scope: Option<CredentialScope>,
) -> ToolResult {
    let (send, receive) = oneshot::channel();
    match store
        .record_credential_request(event, cancelled, declined, scope, send)
        .await
    {
        Ok(Admission::Started) => {}
        Ok(Admission::Busy) => {
            return refused(
                "credential_request_pending",
                "This Bot already has a pending credential request.",
            );
        }
        Ok(Admission::Declined) => {
            return refused(
                "credential_request_declined_this_turn",
                "The user declined a credential request in this Turn. Wait for a new user request.",
            );
        }
        Ok(Admission::Stale) => return stale(),
        Err(_) => return unavailable(),
    }
    match receive.await {
        Ok(Answer::Fulfilled(saved)) => ToolResult::success(json!(saved).to_string().into()),
        Ok(Answer::Declined) => {
            ToolResult::success(json!({"status": "declined"}).to_string().into())
        }
        Err(_) => stale(),
    }
}

struct Capture {
    store: Store,
    runtime: Handle,
    abort: AbortHandle,
    cancelled: Arc<Mutex<bool>>,
    id: Option<Uuid>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        let Some(id) = self.id else { return };
        *self.cancelled.lock().expect("capture lock poisoned") = true;
        self.abort.abort();
        let store = self.store.clone();
        self.runtime.spawn(async move {
            if store.cancel_credential_request(id).await.is_err() {
                tracing::warn!(request = %id, "Could not record stale Credential Request");
            }
        });
    }
}

fn refused(code: &str, message: &str) -> ToolResult {
    ToolResult::failed(
        ToolExecutionError::refused(message)
            .with_code(code)
            .with_model_feedback(
                json!({"status": "refused", "code": code, "message": message}).to_string(),
            ),
    )
}

fn stale() -> ToolResult {
    let message = "The credential request expired. Confirm Retry in Conversation activity to open a new request.";
    ToolResult::failed(
        ToolExecutionError::cancelled(message).with_model_feedback(
            json!({"status": "stale", "code": "credential_request_stale", "message": message})
                .to_string(),
        ),
    )
}

fn unavailable() -> ToolResult {
    ToolResult::failed(ToolExecutionError::other(
        "The Agent Daemon could not open the credential request.",
    ))
}
