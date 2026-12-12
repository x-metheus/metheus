//! Withdrawal replaces the entire live surface, so it always needs the exact head.

use metheus_daemon_core::cards::CardPart;
use metheus_daemon_core::recall::{Recall, RecallScope};
use metheus_protocol::bot_card::DeleteSurfaceMessage;
use uuid::Uuid;

use super::ShowCard;

pub(super) async fn load(
    input: ShowCard,
    recall: Recall,
    scope: RecallScope,
    id: Uuid,
    base: u32,
) -> Result<CardPart, String> {
    let reason = input.withdraw_reason.as_deref().unwrap_or_default().trim();
    if reason.is_empty() || reason.chars().count() > 1024 {
        return Err("Provide a withdrawal reason of 1 to 1024 characters.".into());
    }
    if !input.components.is_empty()
        || !input.data.is_empty()
        || !input.updates.is_empty()
        || !input.responses.is_empty()
        || !input.summary.is_empty()
    {
        return Err("Withdraw with only card_id, base_revision and withdraw_reason.".into());
    }
    let evidence = recall
        .card(scope, id, None)
        .await
        .map_err(|_| "Could not read this Bot Card.")?
        .ok_or("Bot Card unavailable in this Conversation.")?;
    let CardPart::BotCard { revision, .. } = evidence.card else {
        return Err("This Bot Card is already withdrawn.".into());
    };
    if revision != base {
        return Err(
            "Revision conflict. Use recall with card_id to reread the current revision.".into(),
        );
    }
    Ok(CardPart::Withdrawn {
        id,
        revision: revision
            .checked_add(1)
            .ok_or("Bot Card revision limit reached.")?,
        reason: reason.to_owned(),
        messages: [DeleteSurfaceMessage::new(id)],
    })
}
