//! Bind one resolved Execution Target to an admitted Rig call before dispatch.

use std::sync::{Arc, Mutex};

use metheus_daemon_core::approvals::Source;
use metheus_daemon_core::credential_attachments::Attachment;
use metheus_daemon_core::desktop_tools::DesktopApproval;
use metheus_daemon_core::ephemeral_credentials::CredentialScope;
use metheus_daemon_core::execution_target::{Place, ResolvedDevice};
use metheus_daemon_core::host_tools::CredentialFiles;
use metheus_daemon_core::store::recovery::ReceiptOwner;
use metheus_local_tools::Seen;
use metheus_protocol::operation::{Operation, OperationKind};
use rig_core::effect::{EffectKind, HandlerDescriptor, family};
use rig_core::message::ToolFunction;
use rig_core::serve::{Dispatch, ErasedHandler, Reply, Serve};
use rig_core::tool::{ToolContext, ToolExecutionError, ToolOutput, Touches};
use rig_ecs::effects::Handler;
use rig_harness::prelude::{CallHandler, CallPlace, Component};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::runtime::Handle;
use uuid::Uuid;

use super::AbortOnDrop;
use super::approvals::RootScope;
use super::host_approval::HostCall;
use super::tool_errors::dispatch_reply;
use metheus_daemon_core::desktop_tools::TargetDevices;
use metheus_daemon_core::execution_dispatch::DispatchContract;
use metheus_daemon_core::store::Store;
use metheus_daemon_core::store::recovery::dispatch::DispatchError;

pub(super) fn operation(name: &str) -> Option<OperationKind> {
    use metheus_daemon_core::host_tools::{EDIT, READ, SHELL, WRITE};
    Some(match name {
        READ => OperationKind::Read,
        EDIT => OperationKind::Edit,
        WRITE => OperationKind::Write,
        SHELL => OperationKind::Shell,
        _ => return None,
    })
}

pub(super) fn selector(function: &ToolFunction) -> Option<&str> {
    function
        .arguments
        .get("target")?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(super) fn parameters(mut schema: Value) -> Value {
    schema["properties"]["target"] = json!({"type":"string", "minLength":1,
        "description":"Use bot_computer or the stable Target Device ID from the current live targets. Ask in Chat if unclear."});
    schema["required"]
        .as_array_mut()
        .expect("operation has required fields")
        .push(json!("target"));
    schema
}

/// Rig decodes the same arguments for both destinations. Credentials belong to shell only.
#[derive(Deserialize)]
pub(crate) struct Args<T> {
    pub(super) target: String,
    #[serde(flatten)]
    pub(super) operation: T,
}

/// The identity observed by transfer consent and activity reporting is also used at execution.
#[derive(Clone, Debug, Component)]
pub(super) struct Target {
    pub(super) place: Place,
    pub(super) approval: DesktopApproval,
}

impl Target {
    pub(super) fn device(&self) -> Option<&ResolvedDevice> {
        match &self.place {
            Place::Device(device) => Some(device),
            Place::BotComputer => None,
        }
    }
}

pub(super) struct Call {
    pub(super) target: Target,
    pub(super) store: Store,
    pub(super) sessions: TargetDevices,
    pub(super) host: Uuid,
    pub(super) bot: Uuid,
    pub(super) source: Option<Source>,
    pub(super) owner: Option<ReceiptOwner>,
    pub(super) runtime: Handle,
    pub(super) unattended: bool,
    pub(super) scope: Option<CredentialScope>,
    pub(super) files: Option<CredentialFiles>,
    pub(super) seen: Option<Seen>,
    pub(super) dispatch: Arc<Mutex<DispatchContract>>,
}

impl Call {
    pub(super) fn bind(self, handler: &CallHandler, root: RootScope) -> CallHandler {
        CallHandler(Handler(ErasedHandler::new(BoundTool {
            inner: handler.0.0.clone(),
            root,
            call: Arc::new(self),
        })))
    }
}

/// Preserve Rig's typed decoder, output context and per-call workspace footprint.
struct BoundTool {
    inner: ErasedHandler,
    root: RootScope,
    call: Arc<Call>,
}

impl Serve for BoundTool {
    type Family = family::Tool;

    fn descriptor(&self) -> HandlerDescriptor {
        let mut descriptor = self.inner.descriptor();
        descriptor.layers.insert(0, "bot_approval".into());
        descriptor
    }

    fn key(&self) -> rig_core::effect::HandlerKey {
        self.inner.key().clone()
    }

    fn footprint(&self, kind: &EffectKind) -> Option<Touches> {
        if self.call.target.device().is_some() {
            return None;
        }
        self.inner.footprint(kind)
    }

    fn check(&self, kind: &EffectKind) -> Vec<rig_core::completion::UnsupportedOption> {
        self.inner.check(kind)
    }

    async fn serve(&self, kind: EffectKind, dispatch: Dispatch) -> Reply {
        let inner = self.inner.clone();
        let dispatch = dispatch.with_scope(self.call.clone());
        let task = self.call.runtime.spawn(
            self.root
                .scope(async move { inner.serve(kind, dispatch).await }),
        );
        let _abort = AbortOnDrop(task.abort_handle());
        task.await
            .unwrap_or_else(|cause| dispatch_reply(DispatchError::storage(cause.into())))
    }
}

pub(super) async fn run(
    context: &mut ToolContext,
    workspace: Option<&CallPlace>,
    selector: &str,
    operation: Operation,
    credentials: Vec<Attachment>,
) -> Result<ToolOutput, ToolExecutionError> {
    let call = context
        .scope::<Call>()
        .ok_or_else(|| ToolExecutionError::refused("Missing Execution Target."))?;
    if !call.target.place.matches(selector) {
        return Err(ToolExecutionError::refused(
            "The Execution Target changed after admission.",
        ));
    }
    let _operation_id = call
        .dispatch
        .lock()
        .expect("dispatch contract poisoned")
        .operation_id();
    match &call.target.place {
        Place::BotComputer => {
            let workspace = workspace.ok_or_else(|| {
                ToolExecutionError::refused("The host Agent Workspace is unavailable.")
            })?;
            HostCall::new(&call, workspace)?
                .run(context, operation, credentials)
                .await
        }
        Place::Device(device) => call.run_device(device, operation, credentials).await,
    }
}

#[cfg(test)]
mod tests;
