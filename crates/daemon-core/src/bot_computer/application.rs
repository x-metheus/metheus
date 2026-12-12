use super::{BotComputer, BotComputerStatus, State, VERSION};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ApplicationAction {
    Controls,
    Screenshot,
    TypeText { element: String, text: String },
    Click { element: String },
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum InputEffect {
    Verified,
    Stale,
    Interrupted,
    Uncertain,
}

pub enum ApplicationResult {
    Controls(Vec<Value>),
    Screenshot(String),
    Input(InputEffect),
}

impl BotComputer {
    /// Old peers support window titles only. Discovery must not infer input
    /// support from the presence of the official deployment marker.
    pub async fn probe_application(&self, bot: Uuid) -> Result<(Uuid, bool), BotComputerStatus> {
        let request = json!({"version":VERSION,"op":"probe","bot":bot});
        self.request(bot, request)
            .await
            .map(|(revision, _, supported)| (revision, supported))
    }

    pub async fn application(
        &self,
        bot: Uuid,
        revision: Uuid,
        action: ApplicationAction,
    ) -> Option<ApplicationResult> {
        let control = self.automation_revision(bot)?;
        let mut request = serde_json::to_value(&action).ok()?;
        request["version"] = json!(VERSION);
        request["bot"] = json!(bot);
        request["revision"] = json!(revision);
        let State::Available {
            revision: actual,
            controls,
            screenshot,
            effect,
            ..
        } = self
            .while_running(bot, control, self.exchange(bot, request))
            .await??
        else {
            return None;
        };
        if actual != revision {
            return None;
        }
        match action {
            ApplicationAction::Controls => controls.map(ApplicationResult::Controls),
            ApplicationAction::Screenshot => screenshot.map(ApplicationResult::Screenshot),
            ApplicationAction::TypeText { .. } | ApplicationAction::Click { .. } => {
                effect.map(ApplicationResult::Input)
            }
        }
    }
}
