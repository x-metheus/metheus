//! The interactive tool and its Rig call lifetime.

use super::tool_discovery::{Loading, Native};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, atomic::AtomicBool};

use bevy_tasks::AsyncComputeTaskPool;
use rig_core::tool::{ToolExecutionError, ToolResult};
use rig_harness::prelude::*;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::json;
use tokio::{runtime::Handle, sync::oneshot, task::AbortHandle};
use uuid::Uuid;

use super::conversation::{BotAgent, owning_bot};
use super::credential_scopes::CredentialScopes;
use super::execution_permissions::ExecutionScopes;
use super::recovery::Journal;
use metheus_daemon_core::credential_requests::{
    Admission, Answer, Persistence, RequestDraft, RequestValidationError, RequestedField,
};
use metheus_daemon_core::ephemeral_credentials::CredentialScope;
use metheus_daemon_core::store::Store;
use metheus_daemon_core::store::vault::CredentialKind;

pub(super) use metheus_daemon_core::activity_problems::CREDENTIAL_REQUEST_UNATTENDED as UNATTENDED;
pub(super) use metheus_daemon_core::credential_requests::TOOL as NAME;

type DeclinedTurns = HashMap<Entity, Arc<AtomicBool>>;

pub(super) fn register(app: &mut App) {
    Native::shared(
        Loading::Deferred,
        NAME,
        "Ask the user to enter or choose a credential securely",
    )
    .aliases(&[
        "one-time credential",
        "request a secret",
        "请求凭据",
        "一次性密钥",
    ])
    .register(app);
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

#[derive(Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct RequestArgs {
    kind: CredentialKind,
    persistence: Persistence,
    label: String,
    reason: String,
    url: Option<String>,
    #[serde(alias = "suggestedName")]
    suggested_name: Option<String>,
    #[serde(alias = "allowedHosts", default)]
    allowed_hosts: Vec<String>,
    fields: Vec<FieldArgs>,
}

#[derive(Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct FieldArgs {
    name: String,
    label: String,
    placeholder: Option<String>,
    secret: Option<bool>,
}

impl RequestArgs {
    fn into_draft(self, bot: Uuid) -> RequestDraft {
        RequestDraft {
            id: Uuid::new_v4(),
            bot,
            kind: self.kind,
            persistence: self.persistence,
            label: self.label,
            reason: self.reason,
            url: self.url,
            suggested_name: self.suggested_name,
            allowed_hosts: self.allowed_hosts,
            fields: self
                .fields
                .into_iter()
                .map(|field| RequestedField {
                    name: field.name,
                    label: field.label,
                    placeholder: field.placeholder,
                    requested_public: field.secret == Some(false),
                })
                .collect(),
        }
    }
}

fn called(
    called: On<ToolCalled<RequestArgs>>,
    agents: Query<(Option<&BotAgent>, Option<&SpawnedBy>)>,
    context: Query<&CallOf>,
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
    let turn = context.get(called.call).ok();
    if scopes.for_call(called.call, called.agent).is_some() {
        commands.entity(called.call).insert(Outcome::from(refused(
            UNATTENDED,
            "A Scheduled Task cannot ask for a credential. Ask the user to add or adjust it in Desktop Settings → Credential Vault.",
        )));
        return;
    }
    let Some(bot) = owning_bot(called.agent, &agents) else {
        commands.entity(called.call).insert(Outcome::refused(
            "A credential request requires a Bot Conversation.",
        ));
        return;
    };
    let draft = called.args.clone().into_draft(bot);
    let scope = credential_scopes.for_capture(called.call, called.agent);
    declined_turns.retain(|turn, _| entities.get(*turn).is_ok());
    let declined = turn.map(|turn| declined_turns.entry(turn.0).or_default().clone());
    let store = journal.store.clone();
    let id = draft.id;
    let cancelled = Arc::new(Mutex::new(false));
    let work = runtime.0.spawn(wait_for_answer(
        store.clone(),
        draft,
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
    draft: RequestDraft,
    cancelled: Arc<Mutex<bool>>,
    declined: Option<Arc<AtomicBool>>,
    scope: Option<CredentialScope>,
) -> ToolResult {
    let (send, receive) = oneshot::channel();
    match store
        .record_credential_request(draft, cancelled, declined, scope, send)
        .await
    {
        Ok(Admission::Started) => {}
        Ok(Admission::Invalid(RequestValidationError(code, message))) => {
            return refused(code, message);
        }
        Ok(Admission::Busy) => return busy(),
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

pub(super) fn busy() -> ToolResult {
    refused(
        "credential_request_pending",
        "This Bot already has a pending credential request.",
    )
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
    let message =
        "The credential request expired. Make a fresh Credential Request if it is still needed.";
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
