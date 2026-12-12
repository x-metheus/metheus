//! Fence admission from the start of Takeover through the writer's handback.
//! Only one entry per paused Bot. All Trigger data stays in the usual pending table.
use std::{collections::HashMap, sync::Mutex};

use anyhow::Result;
use chrono::Utc;
use tokio::sync::Notify;
use uuid::Uuid;

use super::{
    Admission, Recheck, Run, Store, activate_run, admit_pending, changed, list, pending, restart,
    run_inputs,
};

#[derive(Default)]
struct Pause {
    // Only Runs interrupted by daemon shutdown need startup recovery. Live
    // browser calls already wait for handback and keep their Run and receipts.
    interrupted: bool,
    handback: Option<Uuid>,
}

#[derive(Default)]
pub(crate) struct Pauses {
    bots: Mutex<HashMap<Uuid, Pause>>,
    pub(crate) released: Notify,
}

impl Pauses {
    // A crash between explicit handback and writer admission leaves the Bot
    // free for interactive work, but its Runs still need handback recovery.
    pub(crate) fn load(db: &rusqlite::Connection) -> Result<Self> {
        let pauses = Self::default();
        let mut query =
            db.prepare("SELECT bot_id FROM bot_computer_pauses WHERE handed_back = 1")?;
        for bot in query.query_map([], |row| Ok(Uuid::from_bytes(row.get(0)?)))? {
            let bot = bot?;
            pauses.restore(bot);
            pauses.handback(bot, Uuid::new_v4());
        }
        Ok(pauses)
    }

    pub(crate) fn restore(&self, bot: Uuid) {
        self.bots
            .lock()
            .unwrap()
            .entry(bot)
            .or_default()
            .interrupted = true;
    }

    pub(crate) fn pause(&self, bot: Uuid) {
        self.bots.lock().unwrap().entry(bot).or_default().handback = None;
    }

    pub(crate) fn handback(&self, bot: Uuid, revision: Uuid) {
        self.bots.lock().unwrap().entry(bot).or_default().handback = Some(revision);
        self.released.notify_one();
    }

    pub(super) fn admission(&self, bot: Uuid) -> Admission {
        if self.holds(bot) {
            Admission::Held
        } else {
            Admission::Ready
        }
    }

    pub(super) fn holds(&self, bot: Uuid) -> bool {
        self.bots.lock().unwrap().contains_key(&bot)
    }

    pub(crate) fn ready(&self) -> Vec<(Uuid, Uuid)> {
        self.bots
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(&bot, pause)| pause.handback.map(|revision| (bot, revision)))
            .collect()
    }
}

impl Store {
    pub(crate) async fn resume_scheduled(&self, bot: Uuid, revision: Uuid) -> Result<Vec<Run>> {
        let shutdown = self.shutdown().clone();
        let runs = self
            .run(move |db| {
                let pauses = &db.scheduled_pauses;
                let interrupted = pauses
                    .bots
                    .lock()
                    .unwrap()
                    .get(&bot)
                    .is_some_and(|pause| pause.interrupted);
                let tx = db.connection.transaction()?;
                let model = db.settings.admission_snapshot();
                let mut runs = if interrupted {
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
                tx.execute(
                    "DELETE FROM bot_computer_pauses WHERE bot_id = ? AND handed_back = 1",
                    [bot.as_bytes()],
                )?;
                // Roll back if another Takeover won while rechecking the plans.
                // The Store still owns the SQLite connection through commit.
                {
                    let bots = pauses.bots.lock().unwrap();
                    if shutdown.requested()
                        || bots.get(&bot).and_then(|pause| pause.handback) != Some(revision)
                    {
                        return Ok(Vec::new());
                    }
                }
                tx.commit()?;
                let mut bots = pauses.bots.lock().unwrap();
                if bots.get(&bot).and_then(|pause| pause.handback) == Some(revision) {
                    bots.remove(&bot);
                } else if let Some(pause) = bots.get_mut(&bot) {
                    // A subsequent Takeover now covers live, already recovered Runs.
                    pause.interrupted = false;
                }
                Ok(runs)
            })
            .await?;
        self.events_changed();
        Ok(runs)
    }
}
