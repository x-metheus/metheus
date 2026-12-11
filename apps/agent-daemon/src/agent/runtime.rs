//! Runtime ports backed by the headless Agent loop and its model planner.

use std::process::Termination;
use std::sync::Arc;

use futures::future::BoxFuture;
use rig_harness::prelude::{App, Wake};
use tokio::sync::mpsc;

use super::autonomous_tasks;
use crate::runtime_port::{
    ExitOutcome, PlanningProposal, RuntimeCommand, RuntimePlanning, RuntimeShutdown, RuntimeSubmit,
    RuntimeUnavailable,
};
use crate::shutdown::Shutdown;
use crate::store::{Store, autonomous_tasks::Planning};

#[cfg(test)]
mod tests;

pub(crate) struct RuntimeControl {
    commands: mpsc::UnboundedSender<RuntimeCommand>,
    wake: Wake,
}

pub(crate) fn control(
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

pub(crate) struct Planner(pub(crate) Store);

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

pub(crate) fn run(mut app: App, shutdown: &Shutdown) -> ExitOutcome {
    let exit = app.run();
    if shutdown.exit_ready() && shutdown.restart_requested() {
        ExitOutcome::Restart
    } else {
        ExitOutcome::Exit(exit.report())
    }
}
