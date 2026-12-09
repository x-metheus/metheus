//! Subagent failure diagnostics and successful delegation reports.

use anyhow::Result;
use metheus_protocol::Problem;
use uuid::Uuid;

use super::scheduled_tasks::Published;
use super::{Reply, Store, work::Report};

pub(crate) struct SubagentFailure {
    reason: String,
    pub(crate) problem_code: Problem,
}

impl SubagentFailure {
    pub(crate) fn new(reason: String) -> Self {
        Self {
            reason,
            problem_code: Problem::ToolSubagentFailed,
        }
    }

    pub(crate) fn with_problem(mut self, code: Problem) -> Self {
        self.problem_code = code;
        self
    }

    pub(crate) fn report_text(&self) -> String {
        format!("Failed: {}", self.reason)
    }
}

impl Store {
    pub(crate) async fn commit_subagent_report(
        &self,
        bot: Uuid,
        answer: Reply,
        source: Report,
    ) -> Result<Published> {
        debug_assert!(
            answer.parts.is_empty(),
            "delegated reports cannot store reply parts"
        );
        let published = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let text = answer.text;
                let message = super::observations::insert_report(&tx, bot, source, &text)?;
                tx.commit()?;
                Ok(Published { message, text })
            })
            .await?;
        self.events_changed();
        Ok(published)
    }
}
