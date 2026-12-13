//! File and command dispatch for resolved Execution Targets.

use metheus_daemon_core::credential_attachments::Attachment;
use metheus_daemon_core::execution_target::{Place, is_host};
use metheus_protocol::operation::{Operation, OperationKind};
use rig_core::message::ToolFunction;
use rig_core::tool::{ToolContext, ToolExecutionError, ToolOutput};
use rig_harness::prelude::CallPlace;
use serde::Deserialize;
use serde_json::{Value, json};

use super::desktop_tools::DeviceCall;
use super::host_tools::{CredentialShell, FileCall, run_shell};

/// Decode the registered Rig entry point at the boundary. Permission checks
/// and result handling use the same operation on either class of target.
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
        "description":"host or the name of a paired device. Ask the user if unclear."});
    schema["required"]
        .as_array_mut()
        .expect("operation has required fields")
        .push(json!("target"));
    schema
}

/// The default Rig adapters may execute only an explicit host call. Device
/// handlers are installed during Prepare, before host authorization.
#[derive(Deserialize)]
pub(crate) struct HostArgs<T> {
    #[serde(rename = "target", deserialize_with = "host_only")]
    pub(super) place: Place,
    #[serde(flatten)]
    pub(super) operation: T,
}

fn host_only<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Place, D::Error> {
    if is_host(&String::deserialize(input)?) {
        Ok(Place::resolve_host())
    } else {
        Err(serde::de::Error::custom("Expected the host target"))
    }
}

/// Per-call capabilities supplied by the existing Rig handlers.
pub(super) enum Handler<'a> {
    Device(DeviceCall<'a>),
    Files(&'a FileCall, &'a mut ToolContext),
    Shell(&'a CallPlace, &'a mut ToolContext, Vec<Attachment>),
    CredentialShell(&'a CredentialShell, &'a mut ToolContext, Vec<Attachment>),
}

impl Handler<'_> {
    pub(super) async fn run(
        self,
        place: Place,
        operation: Operation,
    ) -> Result<ToolOutput, ToolExecutionError> {
        match (place, self, operation) {
            (Place::Device(session), Self::Device(call), operation) => {
                call.run(session, operation).await
            }
            (Place::Host(_), Self::Files(files, context), Operation::Read(args)) => {
                files.read(context, args).await
            }
            (Place::Host(_), Self::Files(files, context), Operation::Edit(args)) => {
                files.edit(context, args).await.map(ToolOutput::text)
            }
            (Place::Host(_), Self::Files(files, context), Operation::Write(args)) => {
                files.write(context, args).await.map(ToolOutput::text)
            }
            (
                Place::Host(_),
                Self::Shell(workspace, context, attachments),
                Operation::Shell(args),
            ) => run_shell(workspace, context, args, attachments)
                .await
                .map(ToolOutput::text),
            (
                Place::Host(_),
                Self::CredentialShell(shell, context, attachments),
                Operation::Shell(args),
            ) => shell
                .run(context, args, attachments)
                .await
                .map(ToolOutput::text),
            _ => Err(ToolExecutionError::refused(
                "The operation does not match the selected Execution Target.",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use metheus_daemon_core::host_tools::UNATTENDED;
    use metheus_daemon_core::store::Store;
    use metheus_protocol::operation::{ReadArgs, ShellArgs};
    use rig_harness::rig_tools::workspace::Local;
    use std::sync::Arc;
    use uuid::Uuid;

    #[tokio::test]
    async fn scheduled_host_shell_cannot_attach_credentials() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let shell = CredentialShell {
            store: Store::open(file.path()).unwrap(),
            runtime: tokio::runtime::Handle::current(),
            bot: Uuid::new_v4(),
            host: Uuid::new_v4(),
            place: workspace(file.path().parent().unwrap().to_owned()),
            scope: None,
            unattended: true,
            owner: None,
            files: None,
        };
        let credentials = vec![Attachment {
            handle: "sample".into(),
            field: "token".into(),
        }];
        let command = Operation::Shell(ShellArgs {
            command: "echo sample".into(),
            cwd: None,
            timeout_secs: None,
        });
        let error = Handler::CredentialShell(&shell, &mut ToolContext::new(), credentials)
            .run(Place::resolve_host(), command)
            .await
            .unwrap_err();
        assert_eq!(error.code(), Some(UNATTENDED));
    }

    fn workspace(base: std::path::PathBuf) -> CallPlace {
        CallPlace {
            base,
            confine: true,
            workspace: Arc::new(Local),
            live: None,
            filter: None,
            spill: None,
            seen: None,
            overlaid: false,
        }
    }

    #[tokio::test]
    async fn host_reads_are_confined_to_the_agent_workspace() {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path().canonicalize().unwrap().join("workspace");
        std::fs::create_dir(&base).unwrap();
        std::fs::write(directory.path().join("private.txt"), "outside").unwrap();
        std::fs::write(base.join("note.txt"), "inside").unwrap();
        let place = workspace(base);
        let files = FileCall::new(
            tokio::runtime::Handle::current(),
            place,
            Default::default(),
            Default::default(),
        );
        let read = async |path: &str| {
            let operation = Operation::Read(ReadArgs {
                path: path.into(),
                offset: None,
                limit: None,
            });
            Handler::Files(&files, &mut ToolContext::new())
                .run(Place::resolve_host(), operation)
                .await
        };
        assert_eq!(read("note.txt").await.unwrap().render(), "1: inside\n");
        let error = read("../private.txt").await.unwrap_err();
        assert!(
            error
                .message()
                .contains("outside the configured Agent Workspace")
        );
    }
}
