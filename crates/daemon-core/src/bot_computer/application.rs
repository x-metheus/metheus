use super::{BotComputer, BotComputerStatus, ScreenState, VERSION};
use base64::{Engine, engine::general_purpose::STANDARD};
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
            .map(|(revision, observation)| (revision, observation.application))
    }

    pub async fn application(
        &self,
        bot: Uuid,
        revision: Uuid,
        action: ApplicationAction,
    ) -> Option<ApplicationResult> {
        self.tools(bot, revision).application(action).await
    }
}

impl super::ToolSession<'_> {
    pub async fn application(&self, action: ApplicationAction) -> Option<ApplicationResult> {
        let (bot, revision) = (self.bot, self.revision);
        let mut request = serde_json::to_value(&action).ok()?;
        request["version"] = json!(VERSION);
        request["bot"] = json!(bot);
        request["revision"] = json!(revision);
        let (actual, observation) = self.request(request).await.ok()?;
        if actual != revision || observation.screen != Some(ScreenState::Active) {
            return None;
        }
        match action {
            ApplicationAction::Controls => observation.controls.map(ApplicationResult::Controls),
            ApplicationAction::Screenshot => {
                let png = observation.screenshot?;
                let bytes = STANDARD.decode(&png).ok()?;
                let reader = image::ImageReader::with_format(
                    std::io::Cursor::new(bytes),
                    image::ImageFormat::Png,
                );
                let (width, height) = reader.into_dimensions().ok()?;
                (width <= 1280 && height <= 800).then_some(ApplicationResult::Screenshot(png))
            }
            ApplicationAction::TypeText { .. } | ApplicationAction::Click { .. } => {
                observation.effect.map(ApplicationResult::Input)
            }
        }
    }
}
