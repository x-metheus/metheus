use std::collections::HashSet;

use anyhow::Result;
use rusqlite::{Transaction, params};
use serde::Deserialize;
use uuid::Uuid;

use crate::agent::execution_permissions::ExecutionScope;
use crate::store::{Reply, ReplyParts, SubagentFailure};

pub(crate) const INVALID_FINDINGS: &str = "The Subagent returned an invalid findings report.";

/// The final outcome delivered by a scheduled Action.
pub(crate) enum Report {
    Completed(Reply),
    Findings(Vec<Finding>, ReplyParts),
    Failed(Box<SubagentFailure>),
    InvalidFindings(ExecutionScope),
}

/// A stable source identity paired with the text the user should see.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Finding {
    key: String,
    text: String,
}

/// The user-facing body and its committed Conversation message ID.
pub(crate) struct Published {
    pub(crate) message: i64,
    pub(crate) text: String,
}

impl Report {
    /// Decode a findings report and carry its staged parts to settlement.
    pub(crate) fn findings(answer: &str, parts: ReplyParts) -> Option<Self> {
        if answer.trim().is_empty() && !parts.attachments.is_empty() {
            return Some(Self::Findings(Vec::new(), parts));
        }
        Self::parse_findings(answer).map(|findings| Self::Findings(findings, parts))
    }

    pub(crate) fn parse_findings(answer: &str) -> Option<Vec<Finding>> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Findings {
            findings: Vec<Finding>,
        }

        let answer = answer.trim();
        let json = answer
            .strip_prefix("```json\n")
            .and_then(|value| value.strip_suffix("```"))
            .unwrap_or(answer);
        let mut report: Findings = serde_json::from_str(json).ok()?;
        for finding in &mut report.findings {
            finding.key = finding.key.trim().to_owned();
            finding.text = finding.text.trim().to_owned();
            if finding.key.is_empty() || finding.text.is_empty() {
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

/// The caller commits the keys and the resulting Conversation message together.
pub(in crate::store) fn new_finding_text(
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
    Ok((!new.is_empty()).then(|| new.join("\n\n")))
}
