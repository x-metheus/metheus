use std::collections::HashSet;

use anyhow::Result;
use rusqlite::{Transaction, params};
use serde::Deserialize;
use uuid::Uuid;

use crate::cards::CardPart;
use crate::store::{Reply, SubagentFailure};

pub const INVALID_FINDINGS: &str = "The Subagent returned an invalid findings report.";

/// The final outcome delivered by a scheduled Action.
pub enum Report {
    Completed(Reply),
    Findings(Vec<Finding>, Reply),
    Failed(Box<SubagentFailure>),
    InvalidFindings,
}

/// A stable source identity. A staged Bot Card can carry the entire finding.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    key: String,
    #[serde(default)]
    text: String,
}

/// A committed Conversation message ID and the report delivered to the receiving Agent.
pub struct Published {
    pub message: i64,
    pub text: String,
}

impl Published {
    pub(in crate::store) fn for_background_reply(
        message: i64,
        name: &str,
        mut reply: Reply,
    ) -> Self {
        if reply.text.trim().is_empty() && !reply.parts.cards.is_empty() {
            let action = if reply.parts.has_blocking_card() {
                "asked for user input"
            } else {
                "published Bot Cards"
            };
            let details = reply
                .parts
                .cards
                .iter()
                .flat_map(CardPart::description_lines)
                .collect::<Vec<_>>()
                .join("\n");
            reply.text = format!("**{name}** {action}.\n\n{details}");
        }
        Self {
            message,
            text: reply.text,
        }
    }
}

impl Report {
    /// Decode a findings report and carry its staged parts to settlement.
    pub fn findings(reply: Reply) -> Option<Self> {
        Self::parse_findings(&reply).map(|findings| Self::Findings(findings, reply))
    }

    pub(crate) fn parse_findings(reply: &Reply) -> Option<Vec<Finding>> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Findings {
            findings: Vec<Finding>,
        }

        let answer = reply.text.trim();
        if answer.is_empty() && !reply.parts.is_empty() {
            return Some(Vec::new());
        }
        let json = answer
            .strip_prefix("```json\n")
            .and_then(|value| value.strip_suffix("```"))
            .unwrap_or(answer);
        let mut report: Findings = serde_json::from_str(json).ok()?;
        let has_card = reply
            .parts
            .cards
            .iter()
            .any(|part| matches!(part, CardPart::BotCard { .. }));
        for finding in &mut report.findings {
            finding.key = finding.key.trim().to_owned();
            finding.text = finding.text.trim().to_owned();
            if finding.key.is_empty() || (finding.text.is_empty() && !has_card) {
                return None;
            }
        }
        Some(report.findings)
    }
}

pub(in crate::store) enum FindingScope {
    Plan(Option<Uuid>),
    Autonomous { bot: Uuid, task: Uuid },
}

/// Filter findings and decide whether to commit the reply in the same transaction.
pub(in crate::store) fn findings_reply(
    tx: &Transaction<'_>,
    scope: FindingScope,
    findings: Vec<Finding>,
    mut reply: Reply,
) -> Result<Option<Reply>> {
    let text = new_finding_text(tx, scope, findings)?;
    if text.is_none() && !reply.parts.has_blocking_card() {
        return Ok(None);
    }
    reply.text = text.unwrap_or_default();
    Ok(Some(reply))
}

fn new_finding_text(
    tx: &Transaction<'_>,
    scope: FindingScope,
    findings: Vec<Finding>,
) -> Result<Option<String>> {
    let mut observed = HashSet::new();
    let mut new = Vec::new();
    for Finding { key, text } in findings {
        let is_new = match scope {
            FindingScope::Plan(Some(task)) => tx.prepare_cached(
                "INSERT INTO scheduled_task_reported_findings (task_id, finding_key) VALUES (?1, ?2)
                 ON CONFLICT(task_id, finding_key) DO NOTHING",
            )?.execute(params![task.as_bytes(), key])? != 0,
            // A confirmed retry can run after the plan was removed.
            FindingScope::Plan(None) => observed.insert(key),
            FindingScope::Autonomous { bot, task } => tx.prepare_cached(
                "INSERT INTO scheduled_autonomous_reported_findings (bot_id, task_id, finding_key)
                 VALUES (?1, ?2, ?3) ON CONFLICT(bot_id, task_id, finding_key) DO NOTHING",
            )?.execute(params![bot.as_bytes(), task.as_bytes(), key])? != 0,
        };
        if is_new {
            new.push(text);
        }
    }
    // Some("") publishes a new card-only finding. None means every key was seen.
    if new.is_empty() {
        return Ok(None);
    }
    new.retain(|text| !text.is_empty());
    Ok(Some(new.join("\n\n")))
}
