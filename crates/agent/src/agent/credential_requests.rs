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

#[tokio::test]
async fn a_subagent_capture_does_not_block_the_root_conversation() {
    use crate::agent::conversation::tests::steer::RecoveryHome;
    use metheus_daemon_core::{conversation_writer, store::events::RootBlockerKind};
    use rig_core::effect::EffectId;
    use rig_core::message::{CallId, ToolCall, ToolFunction, ToolName};
    use std::time::Duration;

    let home = RecoveryHome::new();
    let store = home.open();
    let bot = store.create_bot("Release Bot".into()).await.unwrap().id;
    let mut app = crate::agent::headless_app(
        tokio::sync::mpsc::unbounded_channel().1,
        conversation_writer::channel().0,
        Handle::current(),
        home.db.parent().unwrap(),
        &store,
    );
    let world = app.world_mut();
    let tool = world
        .query::<(Entity, &ToolDef)>()
        .iter(world)
        .find(|(_, def)| def.0.name.as_str() == NAME)
        .unwrap()
        .0;
    let root = rig_ecs::spawn::spawn_root(world, BotAgent(bot)).id();
    let child = rig_ecs::spawn::spawn(
        world,
        rig_ecs::spawn::Origin::ChildOf(root),
        AgentSpec::default(),
    )
    .unwrap();
    let mut changes = store.watch_events();
    for agent in [child, root] {
        let turn = world.spawn(TurnOf(agent)).id();
        let call = world.spawn((CallOf(turn), ForAgent(agent))).id();
        let args = json!({"kind":"api_token", "persistence":"ephemeral", "label":"Release API", "reason":"Read releases", "fields":[{"name":"token","label":"API token"}]});
        world.trigger(ToolCalled {
            entity: tool,
            call,
            agent,
            agent_id: AgentId(bot.to_string()),
            effect: EffectId::from_raw(1),
            parent: None,
            args: serde_json::from_value::<RequestArgs>(args.clone()).unwrap(),
            tool_call: ToolCall::new(
                CallId::from_wire("capture"),
                ToolFunction::new(ToolName::new(NAME).unwrap(), args),
            ),
        });
        let id = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                changes.changed().await.unwrap();
                if let Some(request) = store
                    .pending_credential_requests(bot)
                    .await
                    .unwrap()
                    .unwrap()
                    .first()
                {
                    break request.id;
                }
            }
        })
        .await
        .unwrap();
        let waits = store.root_waits(bot);
        if agent == root {
            assert_eq!(waits.len(), 1);
            let (owner, request) = waits.iter().next().unwrap();
            assert_eq!(
                owner.turn_id,
                world
                    .get::<super::conversation::ReplyTurn>(turn)
                    .unwrap()
                    .id
            );
            assert_eq!(request.kind, RootBlockerKind::CredentialRequest);
            assert_eq!(request.request_id, id);
        } else {
            assert!(waits.is_empty());
        }
        store.cancel_credential_request(id).await.unwrap();
        assert!(store.root_waits(bot).is_empty());
    }
}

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
    (context, roots): (Query<&CallOf>, super::approvals::RootCalls),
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
    let answer = wait_for_answer(store.clone(), draft, cancelled.clone(), declined, scope);
    let work = runtime.0.spawn(roots.scope(called.call, answer));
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
