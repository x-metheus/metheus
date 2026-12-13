//! Short-lived, non-graphical operations on the shared desktop account.

use super::{BotComputer, VERSION};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Shell {
    pub command: String,
    /// Directory relative to the desktop user's home. Defaults to the home directory.
    pub cwd: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct File {
    pub path: String,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Write {
    pub path: String,
    pub content: String,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub path: String,
    pub old_text: String,
    pub new_text: String,
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Work {
    Shell(Shell),
    /// A structured wheel install. Never send a reviewed command to Bash.
    Install {
        cwd: String,
        package: String,
    },
    /// The image's fixed, read-only file server.
    Serve {
        cwd: String,
        port: u16,
    },
    /// Run the project's wsgi.py in the isolated loopback worker.
    Wsgi {
        cwd: String,
        port: u16,
    },
    Unserve {
        port: u16,
    },
    Read(File),
    Attach(File),
    Write(Write),
    Edit(Edit),
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Output {
    Shell { exit_code: i32, output: String },
    Read { content: String },
    Write { bytes: usize },
    Edit { bytes: usize },
    Attach { data: String },
}

impl BotComputer {
    /// Recheck ownership and control at both ends of the exchange. The peer must
    /// independently compare the executor revision at actual dispatch.
    pub async fn execute_work(&self, bot: Uuid, revision: Uuid, work: &Work) -> Option<Output> {
        self.tools(bot, revision).execute_work(work).await
    }
}

impl super::ToolSession<'_> {
    pub async fn execute_work(&self, work: &Work) -> Option<Output> {
        let (bot, revision) = (self.bot, self.revision);
        let control = self.computer.automation_revision(bot)?;
        let mut request = serde_json::to_value(work).ok()?;
        request["version"] = VERSION.into();
        request["bot"] = bot.to_string().into();
        request["revision"] = revision.to_string().into();
        let (current, observation) = self.request(request).await.ok()?;
        let result = observation.result?;
        if current != revision || self.computer.automation_revision(bot) != Some(control) {
            return None;
        }
        match (work, &result) {
            (
                Work::Shell(_)
                | Work::Install { .. }
                | Work::Serve { .. }
                | Work::Wsgi { .. }
                | Work::Unserve { .. },
                Output::Shell { output, .. },
            ) if output.len() <= 32 * 1024 => Some(result),
            (Work::Read(_), Output::Read { content })
                if content.len() <= 65536 && !content.contains('\0') =>
            {
                Some(result)
            }
            (Work::Write(write), Output::Write { bytes }) if *bytes == write.content.len() => {
                Some(result)
            }
            (Work::Edit(_), Output::Edit { bytes }) if *bytes <= 65536 => Some(result),
            (Work::Attach(_), Output::Attach { .. }) => Some(result),
            _ => None,
        }
    }
}
