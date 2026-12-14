//! Runtime ports backed by the headless Agent loop and its model planner.

use std::path::{Path, PathBuf};
use std::process::Termination;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use bevy_ecs::entity::EntityHashSet;
use bevy_log::LogPlugin;
use futures::future::BoxFuture;
use rig_basics::subagents::SubagentsPlugin;
use rig_core::catalog::{Catalog, Connector};
use rig_ecs::retry::{RetryPolicy, Verdict};
use rig_harness::host::{launcher::LauncherPlugin, session::SessionPlugin};
use rig_harness::prelude::*;
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use uuid::Uuid;

use super::{
    activity_status, autonomous_tasks, bot_cards, bot_questions, conversation, credential_requests,
    credential_scopes, desktop_tools, duties, effect_owners, execution_permissions, host_approval,
    host_tools, http_request, mcp, memory, recall, recovery, redirect, scheduled_tasks,
    subagent_reports, tool_observability, user_memory, web_fetch, web_search, work_control,
};
use metheus_daemon_core::conversation_writer::ConversationWriter;
use metheus_daemon_core::desktop_tools::TargetDevices;
use metheus_daemon_core::host_tools::CredentialFiles;
use metheus_daemon_core::mcp::Registry;
use metheus_daemon_core::recall::Recall;
use metheus_daemon_core::runtime_port::{
    ExitOutcome, PlanningProposal, RuntimeCommand, RuntimePlanning, RuntimeShutdown, RuntimeSubmit,
    RuntimeUnavailable,
};
use metheus_daemon_core::shutdown::Shutdown;
use metheus_daemon_core::store::{Store, autonomous_tasks::Planning};

#[cfg(test)]
mod tests;

/// Daemon services and configuration needed to start the Agent runtime.
pub struct RuntimeConfig<'a> {
    pub store: &'a Store,
    pub scratch: &'a Path,
    pub tokio: Handle,
    pub conversations: ConversationWriter,
    pub http_request_enabled: bool,
    pub recall: Recall,
    pub mcp: Registry,
    pub workspace: Option<PathBuf>,
    pub credential_files: Option<CredentialFiles>,
    pub instance_id: Uuid,
    pub desktops: TargetDevices,
}

/// Runtime ports, the model planner, and the single-use Agent runner.
pub struct Runtime<P, R> {
    pub submit: Arc<dyn RuntimeSubmit>,
    pub shutdown: Arc<dyn RuntimeShutdown>,
    pub planner: P,
    pub run: R,
}

/// Assemble the Agent runtime. The runner consumes it on the calling thread.
pub fn build(
    config: RuntimeConfig<'_>,
) -> Result<Runtime<impl RuntimePlanning + use<>, impl FnOnce() -> ExitOutcome + use<>>> {
    build_with_computer(config, Default::default())
}

/// Assemble a runtime with the same deployment as the paired capability endpoint.
pub fn build_with_computer(
    config: RuntimeConfig<'_>,
    computer: metheus_daemon_core::bot_computer::BotComputer,
) -> Result<Runtime<impl RuntimePlanning + use<>, impl FnOnce() -> ExitOutcome + use<>>> {
    let RuntimeConfig {
        store,
        scratch,
        tokio,
        conversations,
        http_request_enabled,
        recall,
        mcp,
        workspace,
        credential_files,
        instance_id,
        desktops,
    } = config;
    let (commands, pending) = mpsc::unbounded_channel();
    let mut app = headless_app(pending, conversations, tokio, scratch, store);
    if http_request_enabled {
        http_request::register(&mut app);
    }
    recall::register(&mut app, recall);
    mcp::register(&mut app, mcp);
    web_search::register(&mut app, store)?;
    host_tools::register(
        &mut app,
        workspace.map(host_tools::WorkspaceRoot),
        credential_files,
    );
    app.insert_resource(host_approval::Host(instance_id));
    desktop_tools::install(&mut app, desktops, store.clone());
    super::bot_computer::install(&mut app, computer);
    super::tool_discovery::ConversationTools::validate(app.world_mut())?;

    let control = control(&app, commands);
    let shutdown = store.shutdown().clone();
    Ok(Runtime {
        submit: control.clone(),
        shutdown: control,
        planner: Planner(store.clone()),
        run: move || run(app, &shutdown),
    })
}

#[derive(Resource)]
pub(super) struct Writer(pub(super) ConversationWriter);

#[derive(Resource)]
pub(super) struct ShutdownState(pub(super) Shutdown);

pub(super) fn headless_app(
    pending: mpsc::UnboundedReceiver<RuntimeCommand>,
    conversations: ConversationWriter,
    runtime: Handle,
    scratch: &Path,
    store: &Store,
) -> App {
    // Provider diagnostics can include raw response bodies. Keep them inside Rig.
    let headless = HeadlessPlugins.build().disable::<LogPlugin>();
    // The daemon owns Unix signals so AppExit waits for the HTTP and storage drain.
    #[cfg(unix)]
    let headless = headless.disable::<rig_harness::host::signals::ExitOnSignalPlugin>();
    let mut app = App::new();
    app.insert_resource(TokioRuntime(runtime))
        .insert_resource(RigHome(Home::at(scratch)))
        .add_plugins((
            headless,
            RigHarnessPlugins
                .build()
                .disable::<LauncherPlugin>()
                .disable::<SessionPlugin>(),
        ))
        .insert_resource(RetryPolicy {
            max_retries: 2,
            max_asked_wait: Duration::from_secs(30),
            ..RetryPolicy::DEFAULT
        })
        // Review sees deltas and verdicts from the same Arrive pass before Commit can retry.
        .add_systems(
            AgentPass,
            (mark_streamed_model_calls, give_up_after_streaming)
                .chain()
                .in_set(ReviewSystems::Edit),
        )
        // Rig can skip Review on stream-only passes. Record their deltas before they expire.
        .add_systems(PostUpdate, mark_streamed_model_calls)
        // Subagents inherit the parent's BYOK connection. There is no second catalog login.
        .insert_resource(Models(Connector::new(Catalog::default())));
    rig_harness::load::<SubagentsPlugin>(&mut app, "rig-basics", "");
    app.insert_resource(Writer(conversations))
        .insert_resource(ShutdownState(store.shutdown().clone()));
    recovery::register(&mut app, store);
    tool_observability::add(&mut app);
    conversation::add(&mut app, pending);
    activity_status::register(&mut app);
    credential_scopes::install(&mut app);
    effect_owners::install(&mut app);
    execution_permissions::install(&mut app);
    execution_permissions::install_budget(&mut app);
    super::tool_discovery::install(&mut app);
    scheduled_tasks::install(&mut app);
    subagent_reports::install(&mut app);
    work_control::install(&mut app);
    credential_requests::register(&mut app);
    redirect::install(&mut app);
    user_memory::install(&mut app, store);
    memory::install(&mut app, store);
    duties::register(&mut app);
    bot_questions::register(&mut app);
    web_fetch::register(&mut app);
    http_request::register_list(&mut app);
    bot_cards::register(&mut app);
    app
}

#[derive(Component)]
pub(super) struct StreamedModelCall;

fn mark_streamed_model_calls(
    mut deltas: MessageReader<StreamDelta>,
    unmarked: Query<(), (Without<StreamedModelCall>, Without<Settled>)>,
    mut commands: Commands,
) {
    let streamed: EntityHashSet = deltas
        .read()
        .map(|delta| delta.effect)
        .filter(|&effect| unmarked.contains(effect))
        .collect();
    for effect in streamed {
        commands.entity(effect).try_insert(StreamedModelCall);
    }
}

fn give_up_after_streaming(
    mut failures: Query<&mut RetryVerdict, (With<StreamedModelCall>, Without<Settled>)>,
) {
    for mut verdict in &mut failures {
        if matches!(verdict.0, Verdict::Retry(_)) {
            // Rig uses GaveUp for transient failures when the retry budget is zero.
            verdict.0 = Verdict::GaveUp("the model call already streamed output".into());
        }
    }
}

pub(super) struct RuntimeControl {
    commands: mpsc::UnboundedSender<RuntimeCommand>,
    wake: Wake,
}

pub(super) fn control(
    app: &App,
    commands: mpsc::UnboundedSender<RuntimeCommand>,
) -> Arc<RuntimeControl> {
    Arc::new(RuntimeControl {
        commands,
        wake: app.world().resource::<Wake>().clone(),
    })
}

impl RuntimeSubmit for RuntimeControl {
    fn submit(&self, command: RuntimeCommand) -> Result<(), RuntimeUnavailable> {
        self.commands
            .send(command)
            .map_err(|error| error.0.reject())?;
        self.wake.wake();
        Ok(())
    }

    fn closed(&self) -> BoxFuture<'_, ()> {
        Box::pin(self.commands.closed())
    }
}

impl RuntimeShutdown for RuntimeControl {
    fn cancel_work(&self) {
        self.wake.wake();
    }

    fn exit_ready(&self) {
        self.wake.wake();
    }
}

pub(super) struct Planner(pub(super) Store);

impl RuntimePlanning for Planner {
    fn dispatch(&self, request: Planning) -> BoxFuture<'static, Option<PlanningProposal>> {
        let store = self.0.clone();
        Box::pin(async move {
            let Planning { bot, revision, .. } = request;
            // Work cancellation can arrive while the writer is still finishing an ordered write.
            let proposal = tokio::select! {
                biased;
                () = store.shutdown().wait_for_work_cancellation() => return None,
                proposal = autonomous_tasks::propose(&store, request) => proposal,
            };
            match proposal {
                Ok(proposal) => proposal.map(|arguments| PlanningProposal {
                    bot,
                    revision,
                    arguments,
                }),
                Err(_) => {
                    tracing::warn!(%bot, "Could not propose a Scheduled Task from saved duties");
                    None
                }
            }
        })
    }
}

fn run(mut app: App, shutdown: &Shutdown) -> ExitOutcome {
    let exit = app.run();
    if shutdown.exit_ready() && shutdown.restart_requested() {
        ExitOutcome::Restart
    } else {
        ExitOutcome::Exit(exit.report())
    }
}
