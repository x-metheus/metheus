//! Transactional removal of a Bot's Conversation and its derived data.

use anyhow::Result;
use uuid::Uuid;

use super::Store;

impl Store {
    pub(crate) async fn delete_bot(&self, bot: Uuid) -> Result<bool> {
        let live = self.3.clone();
        let deleted = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let key = bot.as_bytes();
                // Existing databases require an explicit message delete before removing the Bot.
                tx.execute("DELETE FROM messages WHERE bot_id = ?1", [key])?;
                let deleted = tx.execute("DELETE FROM bots WHERE id = ?1", [key])? != 0;
                tx.commit()?;
                live.discard_bot(bot);
                Ok(deleted)
            })
            .await?;
        if deleted {
            self.2
                .send_modify(|deletions| *deletions = deletions.wrapping_add(1));
        }
        Ok(deleted)
    }
}
