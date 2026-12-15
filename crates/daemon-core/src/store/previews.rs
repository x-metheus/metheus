//! Compact workspace updates from the visible timeline, including off-page requests.

use anyhow::Result;
use rusqlite::Connection;
use serde::Serialize;
use uuid::Uuid;

use super::{Store, events::LiveReplies};

#[derive(Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct ConversationPreview {
    pub bot: Uuid,
    #[serde(serialize_with = "super::timeline::serialize_position")]
    #[cfg_attr(feature = "specta", specta(type = String))]
    pub position: i64,
    pub role: Option<super::Role>,
    pub text: String,
    pub status: Option<PreviewStatus>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "snake_case")]
pub enum PreviewStatus {
    Approval,
    Input,
    Failed,
    Working,
}

impl Store {
    pub async fn conversation_previews(&self) -> Result<Vec<ConversationPreview>> {
        let live = self.live.clone();
        self.run(move |db| read(&db.connection, &live, db.settings.is_configured()))
            .await
    }
}

fn read(db: &Connection, live: &LiveReplies, configured: bool) -> Result<Vec<ConversationPreview>> {
    // Use the timeline index for the last visible message. Raw history can contain private
    // reports and card responses. Only inspect cards when they supply the visible text.
    let mut latest = db.prepare_cached(
        "SELECT b.id, coalesce(t.position, 0), m.role,
                substr(coalesce(nullif(ltrim(m.text, char(9,10,13,32)), ''),
                    CASE WHEN json_valid(c.cards) THEN coalesce(
                        json_extract(c.cards, '$[0].summary'), json_extract(c.cards, '$[0].question.prompt'),
                        json_extract(c.cards, '$[0].questions[0].prompt'), json_extract(c.cards, '$[0].reason')) END,
                    CASE WHEN json_valid(r.response) THEN json_extract(r.response, '$.botAuthored.label') END,
                    ''), 1, 48),
                coalesce(w.status = 'failed', 0) OR EXISTS (
                    SELECT 1 FROM card_requests q JOIN conversation_work answer ON answer.message_id = q.response_id
                    WHERE q.message_id = t.message_id AND q.group_id = '' AND answer.status = 'failed')
         FROM bots b LEFT JOIN conversation_timeline t ON t.position = (
            SELECT position FROM conversation_timeline WHERE bot_id = b.id AND kind = 'message'
            ORDER BY position DESC LIMIT 1)
         LEFT JOIN messages m ON m.id = t.message_id
         LEFT JOIN message_cards c ON c.message_id = m.id
         LEFT JOIN card_responses r ON r.message_id = m.id
         LEFT JOIN conversation_work w ON w.message_id = m.id",
    )?;
    let mut pending = db.prepare_cached(
        "SELECT t.kind, coalesce(w.status, response.status), q.blocking IS 1 AND q.skipped = 0 AND q.response_id IS NULL
         FROM conversation_timeline t
         LEFT JOIN conversation_work w ON w.message_id = t.message_id
         LEFT JOIN card_requests q ON q.message_id = t.message_id
         LEFT JOIN conversation_work response ON q.group_id = '' AND response.message_id = q.response_id
         WHERE t.bot_id = ?1 AND t.settled = 0",
    )?;
    let mut rows = latest.query([])?;
    let mut previews = Vec::new();
    while let Some(row) = rows.next()? {
        let bot = Uuid::from_bytes(row.get(0)?);
        let mut approval = live.snapshot(bot).native_desktop_consent_pending;
        let mut input = false;
        // Terminal failures settle the latest message, including work owned by its questions.
        let mut failed: bool = row.get(4)?;
        let mut working = false;
        let mut requests = pending.query([bot.as_bytes()])?;
        while let Some(request) = requests.next()? {
            match request.get_ref(0)?.as_str()? {
                "approval" => approval = true,
                "computer_help" => input = true,
                "message" => {
                    input |= request.get::<_, bool>(2)?;
                    match request.get::<_, Option<String>>(1)?.as_deref() {
                        Some("queued") if !configured => failed = true,
                        Some("failed" | "interrupted") => failed = true,
                        Some("queued" | "running" | "waiting") => working = true,
                        _ => {}
                    }
                }
                // Credential requests have their own actionable stream and navigation target.
                _ => {}
            }
        }
        let status = if approval {
            Some(PreviewStatus::Approval)
        } else if input {
            Some(PreviewStatus::Input)
        } else if failed {
            Some(PreviewStatus::Failed)
        } else {
            working.then_some(PreviewStatus::Working)
        };
        previews.push(ConversationPreview {
            bot,
            position: row.get(1)?,
            role: row.get(2)?,
            text: row.get(3)?,
            status,
        });
    }
    Ok(previews)
}
