//! Activity follows starts on the live interactive root. A completed tool never
//! promotes a sibling. A new model step drops the whole previous selection.

mod purpose;
pub(super) use purpose::{PURPOSE, WithPurpose};

use bevy_ecs::system::SystemParam;
use metheus_credential_redaction::Scrubber;
use metheus_daemon_core::{host_tools, mcp, recall, store::events::Activity, web_search};
use metheus_protocol::conversation::ActivityKind;
use rig_basics::subagents::{MESSAGE, TASK, WAIT};
use rig_core::{conversation::CallRef, effect::EffectId, message::ToolFunction};
use rig_harness::prelude::*;
use tokio::sync::oneshot;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::conversation::{BotAgent, ReplyTurn};
use super::credential_scopes::CredentialScopes;
use super::execution_permissions::ExecutionScopes;
use super::recovery::Journal;
use super::tool_discovery::ConversationTools;
use super::{bot_computer, http_request, reply_files, web_fetch};

const MAX_SCALARS: usize = 80;

pub(super) fn register(app: &mut App) {
    app.add_observer(thinking).add_systems(
        AgentPass,
        (publish_winners, finish_details)
            .chain()
            .after(Stage::Start),
    );
}

fn tool(name: &str) -> Option<(ActivityKind, bool)> {
    use ActivityKind::*;
    Some(match name {
        web_search::NAME => (Searching, true),
        web_fetch::NAME => (Reading, true),
        super::library::SEARCH => (Searching, false),
        host_tools::READ | recall::TOOL_NAME | super::library::READ => (Reading, false),
        host_tools::EDIT | host_tools::WRITE | reply_files::NAME | super::library::save::NAME => {
            (Writing, false)
        }
        host_tools::SHELL => (RunningCommand, true),
        mcp::CALL => (UsingApp, true),
        http_request::REQUEST => (ContactingService, true),
        super::library::TRANSCRIBE => (ContactingService, false),
        TASK => (Delegating, true),
        MESSAGE | WAIT => (Delegating, false),
        name if bot_computer::is_computer_tool(name) => (UsingComputer, true),
        _ => return None,
    })
}

pub(super) fn purpose(function: &ToolFunction) -> Option<&str> {
    let (_, true) = tool(function.name.as_str())? else {
        return None;
    };
    function
        .arguments
        .get("purpose")?
        .as_str()
        .filter(|text| !text.trim().is_empty())
}

fn bare(kind: ActivityKind) -> Activity {
    Activity {
        kind,
        text: None,
        app: None,
    }
}

type LiveTurn = (Without<Settled>, Without<TurnOutcome>);
type EndedTurn = Or<(With<Settled>, With<TurnOutcome>)>;
type RootModel = (With<TurnCall>, With<ModelRequest>, Without<SupersededBy>);

fn thinking(
    started: On<Add<Started>>,
    calls: Query<(&CallOf, &ForAgent, &Effect), RootModel>,
    turns: Query<(&TurnOf, &ReplyTurn), LiveTurn>,
    roots: Query<&BotAgent>,
    scopes: ExecutionScopes,
    journal: Res<Journal>,
) {
    if let Ok((&CallOf(turn), &ForAgent(agent), effect)) = calls.get(started.entity)
        && let Ok((&TurnOf(owner), reply)) = turns.get(turn)
        && owner == agent
        && reply.model_effect() == Some(effect.id())
        && let Ok(&BotAgent(bot)) = roots.get(agent)
        && scopes.for_call(started.entity, agent).is_none()
    {
        journal
            .store
            .publish_activity_status(bot, reply.id, bare(ActivityKind::Thinking));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Selection {
    pub(super) model: EffectId,
    at: CallRef,
    call: Entity,
    kind: ActivityKind,
}

impl Selection {
    pub(super) fn supersedes(self, previous: Option<Self>) -> bool {
        previous.is_none_or(|winner| {
            self.at.reply == winner.at.reply && self.at.index < winner.at.index
        })
    }
}

#[derive(SystemParam)]
pub(super) struct ToolStarts<'w, 's> {
    calls: Query<'w, 's, (&'static CallOf, &'static InReply), Without<SupersededBy>>,
    turns: Query<'w, 's, (&'static TurnOf, &'static mut ReplyTurn), LiveTurn>,
    scopes: ExecutionScopes<'w, 's>,
}

impl ToolStarts<'_, '_> {
    pub(super) fn select(&mut self, call: Entity, agent: Entity, effect: &Effect, name: &str) {
        if let Some((kind, _)) = tool(name)
            && let Some(model) = effect.parent
            && let Ok((&CallOf(turn), place)) = self.calls.get(call)
            && let Ok((&TurnOf(owner), mut reply)) = self.turns.get_mut(turn)
            && owner == agent
            && self.scopes.for_call(call, agent).is_none()
        {
            reply.select_activity(Selection {
                model,
                at: place.at(),
                call,
                kind,
            });
        }
    }
}

#[derive(Component)]
struct Pending {
    selection: Selection,
    result: oneshot::Receiver<Activity>,
}

/// Resolve simultaneous starts together, after every `Add<Started>` observer.
/// Only new starts can publish, never the completion of a sibling.
fn publish_winners(
    turns: Query<&ReplyTurn, LiveTurn>,
    calls: Query<(Entity, &CallOf, &ForAgent, &ToolRequest), Added<Started>>,
    roots: Query<&BotAgent>,
    credentials: CredentialScopes,
    (registry, tools): (Option<Res<super::mcp::Connections>>, Res<ConversationTools>),
    (journal, runtime, wake): (Res<Journal>, Res<TokioRuntime>, Res<Wake>),
    mut commands: Commands,
) {
    for (call, &CallOf(turn), &ForAgent(agent), request) in &calls {
        let (Ok(reply), Ok(&BotAgent(bot))) = (turns.get(turn), roots.get(agent)) else {
            continue;
        };
        let Some(selection) = reply.selection().filter(|winner| winner.call == call) else {
            continue;
        };
        let kind = selection.kind;
        if !journal
            .store
            .publish_activity_status(bot, reply.id, bare(kind))
        {
            continue;
        }
        let function = &request.call.function;
        let phrase = purpose(function).map(|text| Zeroizing::new(text.to_owned()));
        let field = |key: &str| function.arguments.get(key)?.as_str();
        // An unresolvable app still shows a valid purpose beside the unnamed-app phrase.
        let app = (kind == ActivityKind::UsingApp)
            .then(|| field("app")?.parse::<Uuid>().ok())
            .flatten()
            .zip(registry.as_ref())
            .map(|(id, registry)| (registry.0.clone(), id));
        if app.is_none() && phrase.is_none() {
            continue;
        }
        let selected = field("tool").map(str::to_owned);
        let account = field("account").map(str::to_owned);
        let names: Vec<_> = tools.all().collect();
        let store = journal.store.clone();
        let scope = credentials.for_call(selection.call, agent);
        let wake = wake.clone();
        let (send, result) = oneshot::channel();
        commands.entity(turn).insert(Pending { selection, result });
        runtime.0.spawn(async move {
            let Ok(mut values) = store.vault().redaction_values().await else {
                return;
            };
            if let Some(scope) = scope {
                values.extend(scope.redaction_values());
            }
            let name = if let Some((registry, id)) = app {
                let Ok(name) = registry.app_name(id).await else {
                    return;
                };
                name
            } else {
                None
            };
            let scrubber = status_scrubber(values);
            let display = |text: &str| {
                // A truncated identifier or account may no longer be recognizable.
                if kind == ActivityKind::UsingApp && !safe_app_label(text, account.as_deref()) {
                    return None;
                }
                status_text(text, &scrubber, &names, selected.as_deref())
            };
            let text = phrase.as_ref().and_then(|phrase| display(phrase));
            let app = name.as_deref().and_then(display);
            if send.send(Activity { kind, text, app }).is_ok() {
                wake.wake();
            }
        });
    }
}

/// Publish a finished detail while its selection is current. Every other
/// outcome, including a turn that settled first, drops the pending result.
fn finish_details(
    mut turns: Query<(Entity, &TurnOf, &ReplyTurn, &mut Pending), LiveTurn>,
    ended: Query<Entity, (With<Pending>, EndedTurn)>,
    roots: Query<&BotAgent>,
    journal: Res<Journal>,
    mut commands: Commands,
) {
    for turn in &ended {
        commands.entity(turn).remove::<Pending>();
    }
    for (turn, &TurnOf(agent), reply, mut pending) in &mut turns {
        if reply.selection() == Some(pending.selection)
            && let Ok(&BotAgent(bot)) = roots.get(agent)
        {
            match pending.result.try_recv() {
                Ok(status) => {
                    journal.store.publish_activity_status(bot, reply.id, status);
                }
                Err(oneshot::error::TryRecvError::Empty) => continue,
                Err(oneshot::error::TryRecvError::Closed) => {}
            }
        }
        commands.entity(turn).remove::<Pending>();
    }
}

fn safe_app_label(text: &str, account: Option<&str>) -> bool {
    let text = Zeroizing::new(single_line(text));
    !text.contains("://")
        && !text.contains('@')
        && !account.is_some_and(|value| !value.is_empty() && text.contains(value))
        && !text
            .split(|c: char| !c.is_ascii_hexdigit() && c != '-')
            .any(|token| token.len() >= 32 && Uuid::parse_str(token).is_ok())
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

fn status_text(
    phrase: &str,
    scrubber: &Scrubber,
    names: &[&str],
    selected: Option<&str>,
) -> Option<String> {
    let line = Zeroizing::new(single_line(phrase));
    let scrubbed = scrubber.redact(&line);
    // Match complete identifiers, allowing ordinary verbs such as read and write in prose.
    let identifier = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let exposes = |name: &str| {
        !name.is_empty()
            && scrubbed.match_indices(name).any(|(pos, _)| {
                let before = scrubbed[..pos].chars().next_back();
                let after = scrubbed[pos + name.len()..].chars().next();
                !before.is_some_and(identifier)
                    && !after.is_some_and(identifier)
                    && (name.contains('_')
                        || Some(name) == selected
                        || name == scrubbed
                        || before == Some('`')
                        || after == Some('('))
            })
    };
    if names.iter().copied().chain(selected).any(exposes) {
        return None;
    }
    if scrubbed.replace("[redacted]", "").trim().is_empty() {
        return None;
    }
    // Truncating first could leave a partial credential past the scrubber.
    let end = scrubbed
        .char_indices()
        .nth(MAX_SCALARS)
        .map_or(scrubbed.len(), |(at, _)| at);
    let text = scrubbed[..end].trim_end();
    (!text.replace("[redacted]", "").trim().is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod display_tests {
    use super::*;

    #[test]
    fn scrubs_before_truncation_and_rejects_only_whole_tool_names() {
        let scrubber = status_scrubber(
            ["test-token-long", "two words", "secret\nlines"]
                .into_iter()
                .map(|s| Zeroizing::new(s.to_owned()))
                .collect(),
        );
        let display = |text: &str| {
            status_text(
                text,
                &scrubber,
                &["web_fetch", "read", "write"],
                Some("calendar.list"),
            )
        };
        for invalid in [
            "\t\r\n\u{2003}",
            "two words  secret\nlines",
            "Using web_fetch.",
            "Calling calendar.list",
            "`read`",
            "write",
        ] {
            assert_eq!(display(invalid), None, "{invalid}");
        }
        assert_eq!(
            display("  Checking  totals \r\n\n and sources\u{2028} now  ").unwrap(),
            "Checking  totals and sources now"
        );
        assert_eq!(
            display("I read and write web_fetches").unwrap(),
            "I read and write web_fetches"
        );
        assert_eq!(
            display("Checking test-token-long / two\nwords / secret\nlines").unwrap(),
            "Checking [redacted] / [redacted] / [redacted]"
        );
        let prefix = "🧪".repeat(69);
        assert_eq!(
            display(&format!("{prefix} test-token-long")).unwrap(),
            format!("{prefix} [redacted]")
        );
        assert_eq!(display(&"🧪".repeat(81)).unwrap(), "🧪".repeat(80));
    }
}
