mod activity_status;
mod approvals;
mod attachments;
pub(crate) mod autonomous_tasks;
mod bot_cards;
mod bot_questions;
pub(crate) mod conversation;
mod credential_requests;
pub(crate) mod credential_scopes;
pub(crate) mod desktop_tools;
mod duties;
pub(crate) mod effect_owners;
pub(crate) mod execution_permissions;
pub(crate) mod host_approval;
pub(crate) mod host_tools;
pub(crate) mod http_request;
pub(crate) mod mcp;
pub(crate) mod memory;
mod model_failure;
#[cfg(test)]
mod observation_snapshot_tests;
pub(crate) mod providers;
pub(crate) mod recall;
mod recovery;
mod redirect;
pub(crate) mod reply_images;
pub(crate) mod runtime;
mod scheduled_tasks;
mod staged_reply;
mod subagent_reports;
pub(crate) mod tool_errors;
mod tool_observability;
mod web_fetch;
pub(crate) mod web_search;
mod work_control;

use std::future::Future;
use std::path::Path;
use std::time::Duration;

use bevy_ecs::entity::EntityHashSet;
use bevy_log::LogPlugin;
use bevy_tasks::AsyncComputeTaskPool;
use rig_basics::subagents::SubagentsPlugin;
use rig_core::catalog::{Catalog, Connector};
use rig_core::tool::ToolResult;
use rig_ecs::retry::{RetryPolicy, Verdict};
use rig_harness::host::launcher::LauncherPlugin;
use rig_harness::host::session::SessionPlugin;
use rig_harness::prelude::*;
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

use crate::conversation_writer::ConversationWriter;
use crate::runtime_port::RuntimeCommand;
use crate::shutdown::Shutdown;
use crate::store::Store;
use crate::user_memory;

pub(crate) fn headless_app(
    pending: mpsc::UnboundedReceiver<RuntimeCommand>,
    conversations: ConversationWriter,
    runtime: Handle,
    scratch: &Path,
    store: &Store,
) -> App {
    // Provider diagnostics can include raw response bodies. Keep them inside Rig.

    let mut app = App::new();
    app.insert_resource(TokioRuntime(runtime))
        .insert_resource(RigHome(Home::at(scratch)))
        .add_plugins((
            HeadlessPlugins.build().disable::<LogPlugin>(),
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

#[derive(Resource)]
struct Writer(ConversationWriter);

#[derive(Resource)]
struct ShutdownState(Shutdown);

#[derive(Component)]
struct StreamedModelCall;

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

/// Aborts an in-flight Tokio task when the owning Rig tool call or future is dropped.
pub(crate) struct AbortOnDrop(pub(crate) AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Spawns async tool work on Tokio and aborts it if the Rig call is cancelled before completion.
pub(crate) fn spawn_tool_answer<T, F, M>(
    runtime: &TokioRuntime,
    wake: &Wake,
    work: F,
    finish: M,
) -> Running
where
    T: Send + 'static,
    F: Future<Output = T> + Send + 'static,
    M: FnOnce(Option<T>) -> ToolResult + Send + 'static,
{
    let task = runtime.0.spawn(work);
    let guard = AbortOnDrop(task.abort_handle());
    Running::answering(AsyncComputeTaskPool::get(), wake, async move {
        let _guard = guard;
        finish(task.await.ok())
    })
}

#[cfg(test)]
mod tests;
