//! Subagent failure diagnostics and successful delegation reports.

use anyhow::Result;
use metheus_protocol::Problem;
use uuid::Uuid;

use super::scheduled_tasks::Published;
use super::{Reply, Store, work::Report};

pub struct SubagentFailure {
    reason: String,
    pub problem_code: Problem,
}

impl SubagentFailure {
    pub fn new(reason: String) -> Self {
        Self {
            reason,
            problem_code: Problem::ToolSubagentFailed,
        }
    }

    pub fn with_problem(mut self, code: Problem) -> Self {
        self.problem_code = code;
        self
    }

    pub fn report_text(&self) -> String {
        format!("Failed: {}", self.reason)
    }
}

impl Store {
    pub(crate) async fn commit_subagent_report(
        &self,
        bot: Uuid,
        answer: Reply,
        source: Report,
        title: String,
    ) -> Result<Published> {
        debug_assert!(
            answer.parts.is_empty(),
            "delegated reports cannot store reply parts"
        );
        let published = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let text = answer.text;
                let message = super::observations::insert_report(&tx, bot, source, &title, &text)?;
                tx.commit()?;
                Ok(Published { message, text })
            })
            .await?;
        self.events_changed();
        Ok(published)
    }
}
