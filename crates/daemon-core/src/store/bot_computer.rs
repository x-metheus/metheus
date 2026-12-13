//! A Takeover fences one Bot from admission through the writer's verified handback.
//! Restore the fence even when this startup has no graphical executor.
use std::{collections::HashMap, sync::Mutex};

use anyhow::Result;
use rusqlite::{Connection, Transaction};
use tokio::sync::Notify;
use uuid::Uuid;

use super::{
    Store,
    recovery::{
        self, EffectScope, ReceiptOwner,
        dispatch::{DispatchError, EffectPermit},
    },
};
use crate::bot_computer::browser::{self, Action};

#[derive(Default)]
struct Pause {
    interrupted: bool,
    handback: Option<Uuid>,
}

#[derive(Default)]
pub(crate) struct Pauses {
    bots: Mutex<HashMap<Uuid, Pause>>,
    pub(crate) released: Notify,
}

impl Pauses {
    pub(super) fn load(db: &Connection) -> Result<Self> {
        // A crash after explicit handback can leave scheduled work awaiting writer admission.
        let mut query = db.prepare("SELECT bot_id, handed_back FROM bot_computer_pauses")?;
        let mut pauses = Self::default();
        for row in query.query_map([], |row| {
            Ok((Uuid::from_bytes(row.get(0)?), row.get::<_, bool>(1)?))
        })? {
            let (bot, handed_back) = row?;
            pauses
                .bots
                .get_mut()
                .unwrap()
                .entry(bot)
                .or_default()
                .interrupted = true;
            if handed_back {
                pauses.handback(bot, Uuid::new_v4());
            }
        }
        Ok(pauses)
    }

    pub(crate) fn active(&self) -> Vec<Uuid> {
        self.bots
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(&bot, pause)| pause.handback.is_none().then_some(bot))
            .collect()
    }

    pub(crate) fn pause(&self, bot: Uuid) {
        self.bots.lock().unwrap().entry(bot).or_default().handback = None;
    }

    pub(crate) fn handback(&self, bot: Uuid, revision: Uuid) {
        self.bots.lock().unwrap().entry(bot).or_default().handback = Some(revision);
        self.released.notify_one();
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

    pub(super) fn interrupted(&self, bot: Uuid) -> bool {
        self.bots
            .lock()
            .unwrap()
            .get(&bot)
            .is_some_and(|pause| pause.interrupted)
    }

    pub(super) fn finish_handback(
        &self,
        tx: Transaction<'_>,
        bot: Uuid,
        revision: Uuid,
    ) -> Result<bool> {
        tx.execute(
            "DELETE FROM bot_computer_pauses WHERE bot_id = ? AND handed_back = 1",
            [bot.as_bytes()],
        )?;
        // Roll back if another Takeover won during admission. The Store owns the
        // SQLite connection through commit, so a later pause persists afterwards.
        if self
            .bots
            .lock()
            .unwrap()
            .get(&bot)
            .and_then(|pause| pause.handback)
            != Some(revision)
        {
            return Ok(false);
        }
        tx.commit()?;
        let mut bots = self.bots.lock().unwrap();
        if bots.get(&bot).and_then(|pause| pause.handback) == Some(revision) {
            bots.remove(&bot);
        } else if let Some(pause) = bots.get_mut(&bot) {
            // A subsequent Takeover now covers live, already recovered Runs.
            pause.interrupted = false;
        }
        Ok(true)
    }
}

impl Store {
    pub(crate) async fn record_takeover(&self, bot: Uuid) -> Result<()> {
        self.with_connection(move |db| {
            db.execute("INSERT INTO bot_computer_pauses(bot_id) VALUES (?) ON CONFLICT DO UPDATE SET handed_back = 0", [bot.as_bytes()])?;
            Ok(())
        }).await
    }

    pub(crate) async fn record_handback(&self, bot: Uuid) -> Result<()> {
        self.with_connection(move |db| {
            // Protect completed work before making handback visible to a waiting Turn or Run.
            let tx = db.transaction()?;
            tx.execute(
                "UPDATE completed_effect_receipts SET requires_confirmation = 1
                 WHERE bot_id = ?1 AND json_extract(effect_key, '$.scope.kind') = 'bot_computer'",
                [bot.as_bytes()],
            )?;
            tx.execute(
                "UPDATE bot_computer_pauses SET handed_back = 1 WHERE bot_id = ?",
                [bot.as_bytes()],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Bind a possible browser submission to its site and account. A
    /// fresh observation or handback changes every handle, even if the form
    /// and its effects are unchanged. Never use those handles as retry keys.
    pub async fn prepare_browser_effect(
        &self,
        bot: Uuid,
        owner: Option<ReceiptOwner>,
        action: &Action,
    ) -> Result<Option<EffectPermit>, DispatchError> {
        let operation = match action {
            Action::WebPages {} | Action::WebRead(_) => return Ok(None),
            Action::WebOpen { .. } => browser::OPEN,
            Action::WebClick { .. } => browser::CLICK,
            Action::WebDownload { .. } => browser::DOWNLOAD,
            Action::WebFill { .. } => browser::FILL,
            Action::WebUpload { .. } => browser::UPLOAD,
        };
        let mut arguments =
            serde_json::to_value(action).map_err(|error| DispatchError::storage(error.into()))?;
        if let Some(fields) = arguments.as_object_mut() {
            fields.remove("page");
            fields.remove("element");
            fields.remove("identity_path");
        }
        self.prepare_effect_with(bot, owner, move |db| {
            recovery::effect_key(db, EffectScope::BotComputer, operation, arguments)
        })
        .await
        .map(Some)
    }
}
