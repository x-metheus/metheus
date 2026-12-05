pub(crate) mod autonomous_tasks;
#[cfg(debug_assertions)]
mod bot_cards;
mod bot_questions;
pub(crate) mod conversation;
mod credential_requests;
pub(crate) mod credential_scopes;
pub(crate) mod execution_permissions;
pub(crate) mod host_approval;
pub(crate) mod http_request;
pub(crate) mod memory;
mod recovery;
mod redirect;
pub(crate) mod reply_images;
mod scheduled_tasks;
mod staged_reply;
mod subagent_retry;
pub(crate) mod tool_progress;
mod web_fetch;
mod work_control;

pub(crate) use conversation::{AgentCommand, ReplySink, TurnRequest};

use std::path::Path;

use bevy_log::LogPlugin;
use rig_basics::subagents::SubagentsPlugin;
use rig_core::catalog::{Catalog, Connector};
use rig_ecs::retry::RetryPolicy;
use rig_harness::host::launcher::LauncherPlugin;
use rig_harness::host::session::SessionPlugin;
use rig_harness::prelude::*;
use tokio::runtime::Handle;
use tokio::sync::mpsc;

use crate::api::ConversationCommand;
use crate::duties;
use crate::store::Store;
use crate::user_memory;

pub(crate) fn headless_app(
    pending: mpsc::UnboundedReceiver<AgentCommand>,
    conversations: mpsc::UnboundedSender<ConversationCommand>,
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
        // A provider retry could stream a second attempt after deltas from the first.
        .insert_resource(RetryPolicy {
            max_retries: 0,
            ..RetryPolicy::default()
        })
        // Subagents inherit the parent's BYOK connection. There is no second catalog login.
        .insert_resource(Models(Connector::new(Catalog::default())));
    rig_harness::load::<SubagentsPlugin>(&mut app, "rig-basics", "");
    recovery::register(&mut app, store, conversations.clone());
    tool_progress::add(&mut app, conversations.clone());
    conversation::add(&mut app, pending, conversations.clone());
    credential_scopes::install(&mut app);
    execution_permissions::install(&mut app);
    execution_permissions::install_budget(&mut app);
    scheduled_tasks::install(&mut app, conversations.clone());
    subagent_retry::install(&mut app, conversations);
    work_control::install(&mut app);
    credential_requests::register(&mut app);
    redirect::install(&mut app);
    user_memory::install(&mut app, store);
    memory::install(&mut app, store);
    duties::register(&mut app);
    bot_questions::register(&mut app);
    web_fetch::register(&mut app);
    http_request::register_list(&mut app);
    #[cfg(debug_assertions)]
    bot_cards::register(&mut app);
    app
}
