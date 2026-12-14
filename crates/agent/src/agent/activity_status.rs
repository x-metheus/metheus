//! Publish short, ephemeral progress phrases for interactive root turns.

mod purpose;
use super::tool_discovery::{Loading, Native};
use metheus_credential_redaction::Scrubber;
pub(super) use purpose::WithPurpose;
use rig_core::tool::{ToolExecutionError, ToolResult};
use rig_harness::prelude::*;
use schemars::JsonSchema;
use serde::Deserialize;
use zeroize::Zeroizing;

use super::conversation::{BotAgent, ReplyTurn};
use super::credential_scopes::CredentialScopes;
use super::execution_permissions::ExecutionScopes;
use super::recovery::Journal;
use super::spawn_tool_answer;
use metheus_daemon_core::store::vault::ProtectionError;

pub(super) const SET_STATUS: &str = "set_status";
const MAX_SCALARS: usize = 80;
const BLANK: &str = "Supply a nonblank Activity Status phrase.";
const UNAVAILABLE: &str = "Activity Status is available only during active interactive Bot work.";
const GUIDANCE: &str = "Use set_status at the start of multi-step work and on phase changes. \
    Describe the task in the Conversation's language without tool names, credentials, or internal details. \
    Add chat text only for a substantive update distinct from the status.";

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SetStatusArgs {
    /// A short, plain-text progress phrase in the Conversation's language.
    pub(super) text: String,
}

pub(super) fn register(app: &mut App) {
    purpose::extend_task(app.world_mut());
    Native::root_only(
        Loading::Deferred,
        SET_STATUS,
        "Set the current activity status",
    )
    .aliases(&["update progress", "更新进度", "活动状态"])
    .register(app);
    app.add_open_tool(
        SET_STATUS,
        "Update the short progress phrase shown while the Bot works.",
        ToolOptions::default(),
        set_status,
    )
    .add_observer(|added: On<Add<BotAgent>>, mut commands: Commands| {
        commands.spawn((
            PromptSection::new(PromptSection::ORDER_ROLE + 3, SET_STATUS, GUIDANCE),
            SectionOf(added.entity),
        ));
    });
}

fn set_status(
    called: On<ToolCalled<SetStatusArgs>>,
    calls: Query<&CallOf>,
    turns: Query<(&TurnOf, &ReplyTurn), Without<Settled>>,
    roots: Query<&BotAgent>,
    (execution, credentials): (ExecutionScopes, CredentialScopes),
    (journal, runtime, wake): (Res<Journal>, Res<TokioRuntime>, Res<Wake>),
    mut commands: Commands,
) {
    let mut call = commands.entity(called.call);
    let context = calls
        .get(called.call)
        .ok()
        .and_then(|&CallOf(turn)| turns.get(turn).ok())
        .filter(|(owner, _)| owner.0 == called.agent)
        .zip(roots.get(called.agent).ok());
    let Some(((_, turn), &BotAgent(bot))) = context else {
        call.insert(Outcome::refused(UNAVAILABLE));
        return;
    };
    if execution.for_call(called.call, called.agent).is_some() {
        call.insert(Outcome::refused(UNAVAILABLE));
        return;
    }
    if called.args.text.trim().is_empty() {
        call.insert(Outcome::from(ToolResult::failed(
            ToolExecutionError::invalid_args(BLANK),
        )));
        return;
    }

    let scope = credentials.for_call(called.call, called.agent);
    let store = journal.store.clone();
    let turn_id = turn.id;
    let phrase = Zeroizing::new(called.args.text.clone());
    call.insert(spawn_tool_answer(
        &runtime,
        &wake,
        async move {
            let mut values = store.vault().redaction_values().await.map_err(|error| {
                error.downcast_ref::<ProtectionError>().map_or_else(
                    || {
                        ToolExecutionError::refused(
                            "The Agent Daemon could not scrub the Activity Status phrase.",
                        )
                    },
                    |error| super::tool_errors::protection_error(*error),
                )
            })?;
            if let Some(scope) = scope {
                values.extend(scope.redaction_values());
            }
            let text = status_text(&phrase, &status_scrubber(values))
                .map_err(ToolExecutionError::refused)?;
            store
                .publish_activity_status(
                    bot,
                    turn_id,
                    metheus_daemon_core::store::events::Activity {
                        kind: metheus_protocol::conversation::ActivityKind::Thinking,
                        text: Some(text),
                        app: None,
                    },
                )
                .then_some(())
                .ok_or_else(|| ToolExecutionError::refused(UNAVAILABLE))
        },
        |result| match result.unwrap_or_else(|| Err(ToolExecutionError::refused(UNAVAILABLE))) {
            Ok(()) => ToolResult::success("OK".into()),
            Err(error) => ToolResult::failed(error),
        },
    ));
}

fn single_line(text: &str) -> String {
    text.split([
        '\r', '\n', '\u{000b}', '\u{000c}', '\u{0085}', '\u{2028}', '\u{2029}',
    ])
    .map(str::trim)
    .filter(|line| !line.is_empty())
    .collect::<Vec<_>>()
    .join(" ")
}

fn status_scrubber(mut values: Vec<Zeroizing<String>>) -> Scrubber {
    // Keep the original secrets for encoded matches and cover their normalized forms too.
    let normalized: Vec<_> = values
        .iter()
        .map(|value| (value, Zeroizing::new(single_line(value))))
        .filter_map(|(value, normalized)| {
            (normalized.as_str() != value.as_str()).then_some(normalized)
        })
        .collect();
    values.extend(normalized);
    Scrubber::for_lines(values, [])
}

fn status_text(phrase: &str, scrubber: &Scrubber) -> Result<String, &'static str> {
    let line = Zeroizing::new(single_line(phrase));
    if line.is_empty() {
        return Err(BLANK);
    }
    // Truncating the raw phrase could leave a partial credential past the scrubber.
    let scrubbed = scrubber.redact(&line);
    let end = scrubbed
        .char_indices()
        .nth(MAX_SCALARS)
        .map_or(scrubbed.len(), |(at, _)| at);
    Ok(scrubbed[..end].trim_end().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_plain_text_and_caps_unicode_scalars() {
        let scrubber = Scrubber::default();
        assert_eq!(status_text("\t\r\n\u{2003}", &scrubber), Err(BLANK));
        assert_eq!(
            status_text(
                "  Checking  totals \r\n\n and sources\u{2028} now  ",
                &scrubber
            )
            .unwrap(),
            "Checking  totals and sources now"
        );
        assert_eq!(
            status_text(&"🧪".repeat(81), &scrubber).unwrap(),
            "🧪".repeat(80)
        );
        assert!(serde_json::from_value::<SetStatusArgs>(serde_json::json!({})).is_err());
        assert!(
            serde_json::from_value::<SetStatusArgs>(serde_json::json!({ "text": [] })).is_err()
        );
    }

    #[test]
    fn scrubs_credentials_before_the_scalar_limit() {
        let values = ["test-token-long", "two words", "secret\nlines"]
            .into_iter()
            .map(|value| Zeroizing::new(value.to_owned()))
            .collect();
        let scrubber = status_scrubber(values);
        assert_eq!(
            status_text(
                "Checking test-token-long / two\nwords / secret\nlines",
                &scrubber
            )
            .unwrap(),
            "Checking [redacted] / [redacted] / [redacted]"
        );
        let prefix = "🧪".repeat(69);
        assert_eq!(
            status_text(&format!("{prefix} test-token-long"), &scrubber).unwrap(),
            format!("{prefix} [redacted]")
        );
    }
}
