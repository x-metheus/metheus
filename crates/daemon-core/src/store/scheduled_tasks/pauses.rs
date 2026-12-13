//! Fence admission from the start of Takeover through the writer's handback.
//! Only one entry per paused Bot. All Trigger data stays in the usual pending table.
use anyhow::Result;
use chrono::Utc;
use uuid::Uuid;

use super::{
    Admission, Pauses, Recheck, Run, Store, activate_run, admit_pending, changed, list, pending,
    restart, run_inputs,
};

impl Pauses {
    pub(super) fn admission(&self, bot: Uuid) -> Admission {
        if self.holds(bot) {
            Admission::Held
        } else {
            Admission::Ready
        }
    }
}

impl Store {
    pub(crate) async fn resume_scheduled(&self, bot: Uuid, revision: Uuid) -> Result<Vec<Run>> {
        let shutdown = self.shutdown().clone();
        let runs = self
            .run(move |db| {
                let pauses = &db.scheduled_pauses;
                let tx = db.connection.transaction()?;
                let model = db.settings.admission_snapshot();
                let mut runs = if pauses.interrupted(bot) {
                    restart(&tx, Utc::now(), model.clone(), Some(bot), pauses)?
                } else {
                    Vec::new()
                };
                for plan in list(&tx, Some(bot))? {
                    // The active Run owns the task until settlement. Preserve
                    // the inspection requirement for the batch behind it too.
                    if let Some(id) = plan.active_run.map(Uuid::from_bytes)
                        && let Some(mut attempt) = run_inputs::load(&tx, id)?
                    {
                        attempt.recheck = Some(if pending::exists(&tx, plan.id)? {
                            Recheck::RunAndPending
                        } else {
                            Recheck::Run
                        });
                        activate_run(&tx, plan.id, id, &attempt)?;
                        continue;
                    }
                    if let Some(run) =
                        admit_pending(&tx, &plan, model.clone(), Admission::Handback)?
                    {
                        changed(&tx, bot)?;
                        runs.push(run);
                    }
                }
                if shutdown.requested() || !pauses.finish_handback(tx, bot, revision)? {
                    return Ok(Vec::new());
                }
                Ok(runs)
            })
            .await?;
        self.events_changed();
        Ok(runs)
    }
}
