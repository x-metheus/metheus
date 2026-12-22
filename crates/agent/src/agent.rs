mod activity_status;
mod approvals;
mod attachments;
mod autonomous_tasks;
mod bot_cards;
mod bot_computer;
mod bot_questions;
mod collaboration;
mod conversation;
mod credential_requests;
mod credential_scopes;
mod desktop_tools;
mod duties;
mod effect_owners;
mod execution;
mod execution_permissions;
mod host_approval;
mod host_tools;
mod http_request;
mod library;
mod mcp;
mod memory;
mod model_failure;
#[cfg(test)]
mod observation_snapshot_tests;
pub mod providers;
mod recall;
mod recovery;
mod redirect;
mod reply_files;
pub mod runtime;
mod scheduled_tasks;
mod staged_reply;
mod subagent_reports;
mod tool_discovery;
mod tool_errors;
mod tool_observability;
mod user_memory;
mod web_fetch;
mod web_search;
mod work_control;

use std::future::Future;

use bevy_tasks::AsyncComputeTaskPool;
use rig_core::tool::ToolResult;
use rig_harness::prelude::{Running, TokioRuntime, Wake};
use tokio::task::AbortHandle;

#[cfg(test)]
use runtime::headless_app;
use runtime::{ShutdownState, Writer};

/// Aborts an in-flight Tokio task when the owning Rig tool call or future is dropped.
struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Spawns async tool work on Tokio and aborts it if the Rig call is cancelled before completion.
fn spawn_tool_answer<T, F, M>(runtime: &TokioRuntime, wake: &Wake, work: F, finish: M) -> Running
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
