use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use bevy_ecs::system::SystemParam;
use rig_basics::subagents::{MESSAGE, SpawnedAgent, TASK, WAIT};
use rig_core::completion::Message;
use rig_core::effect::{Answered, EffectId};
use rig_core::message::{StopReason, turn_delivered_no_answer};
use rig_harness::prelude::*;
use tokio::sync::mpsc;
use uuid::Uuid;

use super::activity_status::{self, Selection};
use super::attachments::inbox_part;
use super::desktop_tools::DesktopSource;
use super::duties::{self, DutyTurn};
use super::execution_permissions::ExecutionScopes;
use super::host_tools::WorkspaceRoot;
use super::memory::{ContextRefusal, LiveSources};
use super::model_failure::classify_model_error;
use super::providers;
use super::recovery::{DeliveredReports, Journal};
use super::scheduled_tasks::{self, Alarm};
use super::staged_reply::StagedReply;
use super::tool_discovery::{ConversationTools, Loading, Native};
use super::{ShutdownState, Writer};
use metheus_daemon_core::conversation_writer::{ReplySink, SettledTurn, WriterError};
use metheus_daemon_core::logging::{ActivityKind, DestinationKind, TerminalStatus, agent_wait};
use metheus_daemon_core::reply_entry_id::ReplyEntryId;
use metheus_daemon_core::runtime_port::{RuntimeCommand, TurnRequest};
use metheus_daemon_core::settings::ModelAdmissionSnapshot;
use metheus_daemon_core::shutdown::Shutdown;
use metheus_daemon_core::store::{
    ActiveExecution, ActivityStart, History, Reply, ReplyParts, RestoredConversation, Store,
    scheduled_tasks::{Run, Stage},
    work::{Continuation, Settlement, TurnFailure, UserMessageSource},
};
use metheus_protocol::conversation::ReplySegment;

mod collaboration;
pub(crate) mod first_dispatch;
mod loop_breaker;
mod replacement;
pub(crate) mod scheduler;
mod unpublished_drafts;
pub(crate) use loop_breaker::ToolFreeSummary;
pub(super) use replacement::Repairing;

#[cfg(test)]
pub(super) mod tests;

const TASK_DESCRIPTION: &str = "Delegate substantial, separable work or work the user asks to \
    delegate. The Subagent has a separate Conversation. Give it a self-contained brief and avoid \
    overlapping edits. Returns an agent ID immediately. Use message for follow-ups and wait only \
    if blocked on a report. Otherwise acknowledge the background work and end your turn. Use \
    the reports as they arrive to answer the user.";

#[derive(Component)]
struct ExecutionLease(ActiveExecution);

#[derive(Component)]
struct ReplySubscriber(ReplySink);

fn command_bot(command: &RuntimeCommand) -> Uuid {
    match command {
        RuntimeCommand::DeleteBot { bot, .. } | RuntimeCommand::ReplyCommitted { bot, .. } => *bot,
        RuntimeCommand::Message(request) => request.bot,
        RuntimeCommand::Recover(source) => source.bot,
        RuntimeCommand::Collaboration(wake) => wake.work.bot,
        RuntimeCommand::RunScheduled(run) => run.bot,
        RuntimeCommand::ArmScheduled { .. }
        | RuntimeCommand::DisarmScheduled { .. }
        | RuntimeCommand::ScheduledEvents { .. }
        | RuntimeCommand::RecheckWork => unreachable!("runtime controls are applied immediately"),
    }
}

/// The Bot that owns this root Agent and its Conversation.
#[derive(Component)]
pub(crate) struct BotAgent(pub(crate) Uuid);

/// Locate the Bot root for a Rig call or Subagent.
pub(crate) fn owning_bot(
    mut agent: Entity,
    agents: &Query<(Option<&BotAgent>, Option<&SpawnedBy>)>,
) -> Option<Uuid> {
    loop {
        match agents.get(agent).ok()? {
            (Some(bot), _) => return Some(bot.0),
            (None, Some(parent)) => agent = parent.parent(),
            _ => return None,
        }
    }
}

pub(super) fn reply_entry_id(entry: MessageId) -> ReplyEntryId {
    ReplyEntryId::new(entry.get())
}

/// Durable provenance attached to an Inbox delivery and the calls it informs.
#[derive(Component, Clone, Copy)]
pub(crate) struct UserMessageOrigin(pub(crate) UserMessageSource);

/// A real chat delivery. Keep the original, attachment-free text separate from
/// the provider projection, which can include device tags and merge user entries.
pub(super) struct AuthoredMessage {
    pub(super) entry: MessageId,
    pub(super) source: UserMessageSource,
    pub(super) desktop: Option<DesktopSource>,
    original: Arc<Message>,
}

impl AuthoredMessage {
    pub(super) fn text(&self) -> Option<&str> {
        let Message::User { content } = &*self.original else {
            return None;
        };
        content.first()?.as_text()
    }
}

/// Frozen for one model effect and shared by its tools. Approval review needs
/// the entire ordered turn, while quoted evidence uses only the active batch.
#[derive(Component, Clone)]
pub(super) struct ModelUserInput {
    pub(super) messages: Arc<[AuthoredMessage]>,
    batch_start: usize,
}

impl ModelUserInput {
    pub(super) fn batch(&self) -> &[AuthoredMessage] {
        &self.messages[self.batch_start..]
    }

    pub(super) fn authored_evidence(
        &self,
        evidence: &str,
        store: Option<&Store>,
    ) -> Option<UserMessageSource> {
        let evidence = evidence.trim();
        if evidence.is_empty() {
            return None;
        }
        let batch = self.batch();
        let index = batch
            .iter()
            .rposition(|message| message.text().is_some_and(|text| text.contains(evidence)))?;
        let (message, later) = batch[index..].split_first()?;
        let earlier = &batch[..index];
        if let Some(desktop) = message.desktop
            && !desktop.paired(&store?.desktop_device_snapshot())
        {
            return None;
        }
        // A quote may omit the action or include the entire withdrawal. Use
        // per-clause instructions across earlier and current messages so
        // negations never leak across unrelated clauses and a verbatim quote
        // of a revocation message cannot authorize the action it revokes.
        let text = message.text()?;
        let own_clauses: Vec<String> = split_clauses(text).map(instruction_words).collect();
        let evidence_padded = instruction_words(evidence);
        let evidence_words: Vec<&str> = evidence_padded
            .split_whitespace()
            .filter(|word| !EVIDENCE_STOPWORDS.contains(word))
            .collect();
        let earlier_clauses: Vec<String> = earlier
            .iter()
            .filter_map(AuthoredMessage::text)
            .flat_map(split_clauses)
            .map(instruction_words)
            .collect();
        let related_earlier_clauses: Vec<String> = earlier_clauses
            .iter()
            .filter(|clause| shares_content_word(clause, &evidence_words))
            .cloned()
            .collect();
        let matching_earlier_clauses: Vec<String> = earlier_clauses
            .iter()
            .filter(|clause| {
                !evidence_words.is_empty() && clause.contains(evidence_padded.as_str())
            })
            .cloned()
            .collect();
        let earlier_cancel_retraction = !earlier_clauses.is_empty()
            && text.match_indices(evidence).any(|(start, _)| {
                split_clauses(enclosing_sentences(text, start, evidence.len()))
                    .map(instruction_words)
                    .any(|clause| is_cancel_retraction(&clause, &earlier_clauses, true))
            });
        if negated_quote(text, evidence)
            || withdraws_instruction(text, &own_clauses, false)
            || earlier_cancel_retraction
            || (!related_earlier_clauses.is_empty()
                && text.match_indices(evidence).any(|(start, _)| {
                    withdraws_instruction(
                        enclosing_sentences(text, start, evidence.len()),
                        &related_earlier_clauses,
                        false,
                    )
                }))
            || (!matching_earlier_clauses.is_empty()
                && withdraws_instruction(text, &matching_earlier_clauses, false))
            || later
                .iter()
                .filter_map(AuthoredMessage::text)
                .any(|later_text| {
                    let words = instruction_words(later_text);
                    words.contains(" instead ")
                        || withdraws_instruction(later_text, &own_clauses, true)
                })
        {
            return None;
        }
        Some(message.source)
    }
}

/// Check live pairing at use time, without adding newer deliveries to the frozen batch.
#[derive(SystemParam)]
pub(super) struct AuthoredInputs<'w, 's> {
    inputs: Query<'w, 's, &'static ModelUserInput>,
    journal: Option<Res<'w, Journal>>,
}

impl AuthoredInputs<'_, '_> {
    pub(super) fn evidence(&self, call: Entity, quote: &str) -> Option<UserMessageSource> {
        self.inputs
            .get(call)
            .ok()?
            .authored_evidence(quote, self.journal.as_ref().map(|j| &j.store))
    }
}

const NEGATIONS: [&str; 3] = [" don't ", " do not ", " never "];
const NEGATION_FILLERS: [&str; 12] = [
    "ever", "actually", "really", "even", "just", "yet", "still", "again", "try", "to", "please",
    "bother",
];
const EVIDENCE_STOPWORDS: [&str; 49] = [
    "the",
    "a",
    "an",
    "to",
    "of",
    "in",
    "on",
    "at",
    "for",
    "by",
    "with",
    "from",
    "about",
    "regarding",
    "and",
    "or",
    "but",
    "so",
    "if",
    "it",
    "its",
    "that",
    "this",
    "these",
    "those",
    "my",
    "your",
    "our",
    "me",
    "you",
    "we",
    "us",
    "i",
    "please",
    "actually",
    "really",
    "just",
    "ever",
    "even",
    "yet",
    "still",
    "again",
    "do",
    "does",
    "did",
    "don't",
    "not",
    "never",
    "no",
];
const CANCEL_MODIFIERS: [&str; 32] = [
    "please",
    "now",
    "right",
    "away",
    "once",
    "instead",
    "actually",
    "too",
    "already",
    "immediately",
    "instantly",
    "asap",
    "then",
    "last",
    "previous",
    "earlier",
    "prior",
    "above",
    "recent",
    "first",
    "second",
    "whole",
    "entire",
    "entirely",
    "completely",
    "totally",
    "altogether",
    "very",
    "quick",
    "quickly",
    "fast",
    "soon",
];
const META_INSTRUCTION_NOUNS: [&str; 10] = [
    "request",
    "instruction",
    "command",
    "order",
    "directive",
    "reversal",
    "message",
    "change",
    "action",
    "edit",
];

fn shares_content_word(clause_words: &str, evidence_words: &[&str]) -> bool {
    clause_words
        .split_whitespace()
        .any(|word| !EVIDENCE_STOPWORDS.contains(&word) && evidence_words.contains(&word))
}

fn is_cancel_modifier(word: &str) -> bool {
    CANCEL_MODIFIERS.contains(&word)
}

fn leading_imperative_word(clause: &str) -> Option<&str> {
    let first = clause
        .split_whitespace()
        .find(|word| !is_cancel_modifier(word) && !matches!(*word, "also" | "just"))?;
    (!EVIDENCE_STOPWORDS.contains(&first)).then_some(first)
}

fn is_cancel_retraction(clause: &str, instruction_clauses: &[String], has_prior: bool) -> bool {
    let trimmed = clause.trim();
    if matches!(
        trimmed,
        "cancel that" | "cancel it" | "forget that" | "forget it"
    ) {
        return true;
    }
    let refers_to_prior = |word: &str| {
        is_cancel_modifier(word)
            || META_INSTRUCTION_NOUNS.contains(&word)
            || EVIDENCE_STOPWORDS.contains(&word)
            || instruction_clauses.iter().any(|orig| {
                orig.trim() != trimmed
                    && !NEGATIONS.iter().any(|neg| orig.contains(neg))
                    && orig.contains(&format!(" {word} "))
            })
    };
    for marker in [
        " cancel that ",
        " cancel it ",
        " forget that ",
        " forget it ",
    ] {
        for (start, _) in clause.match_indices(marker) {
            let tail = &clause[start + marker.len()..];
            let tail_words: Vec<&str> = tail.split_whitespace().collect();
            if tail_words.is_empty() {
                return true;
            }
            if !has_prior {
                continue;
            }
            let head: Vec<&str> = tail_words
                .into_iter()
                .take_while(|word| !matches!(*word, "and" | "but" | "so" | "without"))
                .collect();
            if head.is_empty()
                || head
                    .iter()
                    .all(|word| is_cancel_modifier(word) || EVIDENCE_STOPWORDS.contains(word))
            {
                return true;
            }
            // Validate words before the matched meta-noun/verb (blocking
            // "Birch purchase order") and any target-introducing phrase after
            // it ("for Emily", "for the Birch lookup", "to Bob"), while
            // accepting arbitrary trailing adverbs ("instantly", "at once").
            let matches_head_at = |pos: usize| {
                let prefix_ok = head[..pos].iter().all(|&word| refers_to_prior(word));
                let suffix = &head[pos + 1..];
                let suffix_ok = match suffix.iter().position(|word| {
                    matches!(*word, "for" | "about" | "of" | "regarding" | "on" | "to")
                }) {
                    None => true,
                    Some(prep_pos) => {
                        let pre = &suffix[..prep_pos];
                        let mut target = &suffix[prep_pos + 1..];
                        while let Some((&last, rest)) = target.split_last() {
                            if rest.iter().any(|word| !EVIDENCE_STOPWORDS.contains(word))
                                && is_cancel_modifier(last)
                            {
                                target = rest;
                            } else {
                                break;
                            }
                        }
                        pre.iter().all(|&word| refers_to_prior(word))
                            && target.iter().all(|&word| refers_to_prior(word))
                    }
                };
                prefix_ok && suffix_ok
            };
            let meta_retraction = head
                .iter()
                .enumerate()
                .any(|(pos, word)| META_INSTRUCTION_NOUNS.contains(word) && matches_head_at(pos));
            let verb_retraction = instruction_clauses.iter().any(|orig| {
                orig.trim() != trimmed
                    && !NEGATIONS.iter().any(|neg| orig.contains(neg))
                    && leading_imperative_word(orig).is_some_and(|verb| {
                        head.iter()
                            .enumerate()
                            .any(|(pos, &word)| word == verb && matches_head_at(pos))
                    })
            });
            if meta_retraction || verb_retraction {
                return true;
            }
        }
    }
    false
}

fn instruction_words(text: &str) -> String {
    let words = text
        .to_lowercase()
        .replace('’', "'")
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .map(|word| word.trim_matches('\''))
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    format!(" {words} ")
}

fn split_clauses(text: &str) -> impl Iterator<Item = &str> {
    text.split(". ")
        .flat_map(|s| s.split(['!', '?', ';', ',', '\n']))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn enclosing_sentences(text: &str, start: usize, len: usize) -> &str {
    let before = &text[..start];
    let after = &text[start + len..];
    let dot_start = before.rfind(". ").map(|i| i + 2);
    let but_start = [", but ", ", But ", ", BUT "]
        .iter()
        .filter_map(|sep| before.rfind(sep).map(|i| i + sep.len()))
        .max();
    let punct_start = before
        .rfind(['!', '?', ';', '\n'])
        .map(|i| i + before[i..].chars().next().map_or(1, char::len_utf8));
    let span_start = dot_start
        .into_iter()
        .chain(but_start)
        .chain(punct_start)
        .max()
        .unwrap_or(0);

    let span_end = if text[start..start + len].ends_with(['.', '!', '?', ';', '\n'])
        && (after.is_empty() || after.starts_with(char::is_whitespace))
    {
        start + len
    } else {
        let dot_end = after.find(". ").map(|i| start + len + i + 1);
        let but_end = [", but ", ", But ", ", BUT "]
            .iter()
            .filter_map(|sep| after.find(sep).map(|i| start + len + i))
            .min();
        let punct_end = after
            .find(['!', '?', ';', '\n'])
            .map(|i| start + len + i + after[i..].chars().next().map_or(1, char::len_utf8));
        dot_end
            .into_iter()
            .chain(but_end)
            .chain(punct_end)
            .min()
            .unwrap_or(text.len())
    };
    &text[span_start..span_end]
}

fn negated_quote(text: &str, evidence: &str) -> bool {
    // "Use blue instead" or "Actually, use blue instead" can itself be the new
    // instruction. Any clause containing "instead" that follows an earlier
    // multi-word instruction clause (even after a one-word opener like
    // "Please, stop Alder. Stop Birch instead.") invalidates the quote.
    let mut seen_instruction_clause = false;
    for clause in split_clauses(text) {
        if seen_instruction_clause && instruction_words(clause).contains(" instead ") {
            return true;
        }
        if clause.split_whitespace().count() >= 2 {
            seen_instruction_clause = true;
        }
    }
    // A positive fragment can be quoted from inside a prohibition.
    text.match_indices(evidence).any(|(start, _)| {
        let clause = text[..start]
            .rsplit(['.', '!', '?', ';', ',', '\n'])
            .next()
            .unwrap_or_default();
        let prefix = instruction_words(clause);
        NEGATIONS.iter().any(|marker| prefix.contains(marker))
    })
}

fn is_negated_occurrence(clause_words: &str, byte_offset: usize) -> bool {
    let prefix = &clause_words[..byte_offset];
    let recent: Vec<&str> = prefix.split_whitespace().rev().take(4).collect();
    let window = format!(
        " {} ",
        recent.into_iter().rev().collect::<Vec<_>>().join(" ")
    );
    NEGATIONS.iter().any(|negation| window.contains(negation))
}

/// Fail closed on explicit reversals, even when the tool quotes the earlier
/// instruction verbatim. The Bot must still resolve intent in context.
fn withdraws_instruction(raw_text: &str, instruction_clauses: &[String], is_later: bool) -> bool {
    let padded = instruction_words(raw_text);
    let clauses: Vec<String> = split_clauses(raw_text).map(instruction_words).collect();
    for clause in &clauses {
        for marker in NEGATIONS {
            for (index, _) in clause.match_indices(marker) {
                let rest = &clause[index + marker.len()..];
                let mut words = rest.split_whitespace();
                let mut action = None;
                for word in words.by_ref() {
                    if !NEGATION_FILLERS.contains(&word) {
                        action = Some(word);
                        break;
                    }
                }
                let Some(action) = action else {
                    return true;
                };
                // An unrelated prohibition (e.g. "don't email") is not its
                // own reversal. Look for an affirmative occurrence of that
                // action scoped to its own clause.
                let pattern = format!(" {action} ");
                if matches!(action, "do" | "it" | "that" | "proceed" | "continue" | "go")
                    || instruction_clauses.iter().any(|orig_clause| {
                        orig_clause
                            .match_indices(&pattern)
                            .any(|(i, _)| !is_negated_occurrence(orig_clause, i))
                    })
                {
                    return true;
                }
            }
        }
    }
    // "cancel that" / "cancel it" revokes a prior instruction unless it names a
    // distinct target command (e.g. standalone/repeated "Cancel that Alder
    // lookup." or an independent "Cancel that Birch lookup.").
    let cancel_retraction = clauses.iter().enumerate().any(|(idx, clause)| {
        is_cancel_retraction(clause, instruction_clauses, is_later || idx > 0)
    });
    if cancel_retraction {
        return true;
    }
    [
        " ignore that ",
        " ignore the last ",
        " never mind ",
        " nevermind ",
        " scratch that ",
        " ignore my ",
        " ignore the previous ",
        " disregard ",
        " revoke ",
        " withdraw ",
        " rescind ",
        " retract ",
        " take that back ",
        " take it back ",
        " keep going ",
        " keep it running ",
        " let it continue ",
        " changed my mind ",
    ]
    .iter()
    .any(|phrase| padded.contains(phrase))
        || [
            "不要",
            "取消刚才",
            "撤回",
            "撤销",
            "撤銷",
            "算了",
            "取り消",
            "やめて",
            "しないで",
        ]
        .iter()
        .any(|phrase| padded.contains(phrase))
}

struct StepInput {
    effect: EffectId,
    // Card responses and continuations have a durable origin but no authored text.
    origin: UserMessageOrigin,
    desktop: Option<DesktopSource>,
    authored: ModelUserInput,
}

impl StepInput {
    fn attach(&self, commands: &mut Commands, entity: Entity) {
        let mut call = commands.entity(entity);
        call.insert((self.origin, self.authored.clone()));
        if let Some(desktop) = self.desktop {
            call.insert(desktop);
        }
    }
}

#[derive(Component)]
pub(super) struct CardResponseInput;

/// Instructions for resuming work are internal to its Turn.
#[derive(Component)]
pub(super) struct ContinueWork(pub(super) Continuation);

struct DeliveredUser {
    id: MessageId,
    source: UserMessageSource,
    original: Entry,
    authored: bool,
    continuation: bool,
    had_attachments: bool,
    desktop: Option<DesktopSource>,
}

#[derive(Component, Default)]
pub(crate) struct TurnDelivery {
    streams: Vec<ReplySink>,
    executions: Vec<ActiveExecution>,
    messages: Vec<DeliveredUser>,
    started: usize,
    only_card_responses: bool,
    step: Option<StepInput>,
}

impl TurnDelivery {
    /// Mixed card or continuation deliveries cannot originate contact with another Bot.
    pub(super) fn authored_chat(&self, input: &ModelUserInput) -> bool {
        !input.messages.is_empty()
            && self.messages.len() == input.messages.len()
            && self
                .messages
                .iter()
                .zip(input.messages.iter())
                .all(|(delivery, message)| delivery.authored && delivery.id == message.entry)
    }

    pub(crate) fn first_user(&self) -> Option<UserMessageSource> {
        self.messages.first().map(|user| user.source)
    }

    fn freeze(
        &self,
        effect: EffectId,
        history: &rig_core::conversation::Conversation,
    ) -> Option<StepInput> {
        let deliveries: HashMap<_, _> = self.messages.iter().map(|user| (user.id, user)).collect();
        let mut messages = Vec::new();
        let mut latest = None;
        let mut batch_start = 0;
        let mut after_reply = false;
        for entry in history.entries() {
            if matches!(entry.message, Message::Assistant(_)) {
                after_reply = true;
            }
            let Some(&user) = deliveries.get(&entry.id) else {
                continue;
            };
            latest = Some(user);
            if !user.authored {
                continue;
            }
            // A tool result or report alone leaves the previous batch active.
            if after_reply {
                batch_start = messages.len();
                after_reply = false;
            }
            messages.push(AuthoredMessage {
                entry: entry.id,
                source: user.source,
                desktop: user.desktop,
                original: Arc::clone(&user.original.message),
            });
        }
        let latest = latest?;
        Some(StepInput {
            effect,
            origin: UserMessageOrigin(latest.source),
            desktop: latest.desktop,
            authored: ModelUserInput {
                messages: messages.into(),
                batch_start,
            },
        })
    }

    fn admitted_streams(&self, step: ModelStep) -> &[ReplySink] {
        &self.streams[..step.subscribers]
    }
}

#[derive(Component, Clone)]
pub(super) struct ReplyTurn {
    pub(super) id: Uuid,
    pub(super) evidence: metheus_daemon_core::store::knowledge::LibraryEvidence,
    started_reports: usize,
    model: Option<ModelStep>,
    last_interim: Option<MessageId>,
}

impl ReplyTurn {
    /// A continuation must account for the durable messages already shown for this Turn.
    pub(super) fn has_interim_reply(&self) -> bool {
        self.last_interim.is_some()
    }

    pub(super) fn model_effect(&self) -> Option<EffectId> {
        self.model.map(|step| step.effect)
    }

    pub(super) fn selection(&self) -> Option<Selection> {
        self.model?.selection
    }

    pub(super) fn select_activity(&mut self, candidate: Selection) {
        if let Some(step) = &mut self.model
            && candidate.model == step.effect
            && candidate.supersedes(step.selection)
        {
            step.selection = Some(candidate);
        }
    }

    pub(super) fn begin_model_step(&mut self, effect: EffectId, subscribers: usize) {
        if self.model.is_some_and(|step| step.effect == effect) {
            return;
        }
        // Protocol 15 reads the model step number on committed Interim Replies.
        let segment = self.model.map_or(0, |step| step.position.segment + 1);
        self.model = Some(ModelStep {
            effect,
            selection: None,
            position: ReplySegment {
                turn_id: self.id,
                segment,
            },
            subscribers,
        });
    }
}

#[derive(Clone, Copy)]
struct ModelStep {
    effect: EffectId,
    selection: Option<Selection>,
    position: ReplySegment,
    subscribers: usize,
}

#[derive(Resource)]
struct Conversations {
    roots: HashMap<Uuid, Entity>,
    pending: mpsc::UnboundedReceiver<RuntimeCommand>,
    deferred: VecDeque<RuntimeCommand>,
    collaborations: HashMap<Uuid, collaboration::RunningAnswer>,
    settled: Vec<(Entity, Vec<i64>)>,
}

pub(super) fn add(app: &mut App, pending: mpsc::UnboundedReceiver<RuntimeCommand>) {
    let world = app.world_mut();
    let mut tools = world.query::<&mut ToolDef>();
    if let Some(mut task) = tools
        .iter_mut(world)
        .find(|tool| tool.0.name.as_str() == TASK)
    {
        let definition = Arc::make_mut(&mut task.0);
        definition.description = TASK_DESCRIPTION.into();
        if let Some(serde_json::Value::Object(properties)) =
            definition.parameters.get_mut("properties")
        {
            // rig-basics decodes plugin parameters into SpawnSubagent.extra,
            // separate from the description and prompt delivered to the child.
            properties.insert(
                "purpose".into(),
                serde_json::json!({
                    "type": "string", "description": activity_status::PURPOSE,
                }),
            );
            properties.insert(super::credential_scopes::INLINE.into(), serde_json::json!({
                "type": "boolean",
                "description": "Share one-time credentials only if needed. Access ends with the originating Turn or Run. Defaults to false."
            }));
        }
    }
    first_dispatch::install(app);
    replacement::install(app);
    loop_breaker::install(app);
    app.init_resource::<ConversationTools>();
    Native::shared(Loading::Core, TASK, "Delegate work to a Subagent")
        .aliases(&["delegate work", "委派任务", "分派任务"])
        .register(app);
    Native::shared(Loading::Core, MESSAGE, "Message another Agent")
        .aliases(&["send a message", "发消息"])
        .register(app);
    Native::shared(Loading::Core, WAIT, "Wait for delegated work")
        .aliases(&["wait for results", "等待子代理", "等待结果"])
        .register(app);
    app.insert_resource(Conversations {
        roots: HashMap::new(),
        pending,
        deferred: VecDeque::new(),
        collaborations: HashMap::new(),
        settled: Vec::new(),
    })
    .add_observer(limit_subagent_tools)
    .add_observer(on_delivery)
    .add_observer(on_turn)
    .add_observer(on_model_request)
    .add_observer(unpublished_drafts::project)
    .add_observer(on_tool_request)
    .add_observer(on_model_call_settled)
    .add_observer(on_settled)
    .add_systems(
        AgentPass,
        super::host_approval::guard_root_shell.in_set(rig_harness::prelude::Stage::Gate),
    )
    .add_systems(PreUpdate, deliver)
    .add_systems(
        AgentPass,
        scheduler::separate_card_input.in_set(rig_ecs::stage::Stage::Gate),
    )
    .add_systems(BetweenStages, commit_interim_replies)
    .add_systems(
        AgentPass,
        super::staged_reply::accept_empty_completion.in_set(ReviewSystems::Edit),
    )
    .add_systems(
        PostUpdate,
        (super::tool_observability::settled, finish_turns).chain(),
    );
    scheduler::install_steer_order(app);
}

fn delete_bot(
    world: &mut World,
    conversations: &mut Conversations,
    bot: Uuid,
) -> Result<bool, WriterError> {
    // Rig is paused here while the Conversation writer drains earlier writes and deletes the Bot.
    if !world.resource::<Writer>().0.delete_bot_data(bot)? {
        return Ok(false);
    }
    // Release held streams and leases before acknowledging Permanent Deletion.
    conversations
        .deferred
        .retain(|command| command_bot(command) != bot);
    conversations.collaborations.remove(&bot);
    if let Some(root) = conversations.roots.remove(&bot) {
        // Rig's linked entities own Subagents, Inbox entries, and cancellable calls.
        world.despawn(root);
    }
    scheduled_tasks::discard_bot(world, bot);
    super::tool_observability::discard_bot(world, bot);
    world.resource_mut::<Journal>().discard_bot(bot);
    Ok(true)
}

fn deliver(world: &mut World) {
    if let Some(shutdown) = world
        .get_resource::<ShutdownState>()
        .map(|state| &state.0)
        .filter(|shutdown| shutdown.requested())
        .cloned()
    {
        if shutdown.work_cancellation_requested() {
            deliver_during_shutdown(world, &shutdown);
        }
        return;
    }
    let mut stopped = Vec::new();
    let mut event_batches = Vec::new();
    world.resource_scope(|world, mut conversations: Mut<Conversations>| {
        let mut deleted = HashSet::new();
        let mut blocked = conversations.waiting_chat();
        while let Ok(command) = conversations.pending.try_recv() {
            match command {
                RuntimeCommand::DeleteBot { bot, reply } => {
                    let result = delete_bot(world, &mut conversations, bot);
                    if matches!(result, Ok(true)) {
                        deleted.insert(bot);
                    }
                    let _ = reply.send(result);
                }
                RuntimeCommand::ArmScheduled {
                    task,
                    bot,
                    deadline,
                } if !deleted.contains(&bot) => {
                    scheduled_tasks::arm(world, task, bot, deadline);
                }
                RuntimeCommand::ArmScheduled { .. } => {}
                RuntimeCommand::DisarmScheduled { task, run } => {
                    scheduled_tasks::remove_alarm(world, task);
                    stopped.extend(run);
                }
                RuntimeCommand::ScheduledEvents { events, observed } => {
                    event_batches.push((events, observed));
                }
                RuntimeCommand::RecheckWork => {}
                // Includes admissions made while the writer was processing deletion.
                command if deleted.contains(&command_bot(&command)) => {}
                command => conversations.deferred.push_back(command),
            }
        }
        // A stop may have arrived while draining this very batch. Observe its
        // closed signal after consuming the writer's corresponding wake.
        conversations.collaborations.retain(|_, run| !run.stopped());
        for _ in 0..conversations.deferred.len() {
            let command = conversations
                .deferred
                .pop_front()
                .expect("deferred command");
            let scheduler::Ready { request, target, inform } = match command {
                RuntimeCommand::DeleteBot { .. }
                | RuntimeCommand::ArmScheduled { .. }
                | RuntimeCommand::DisarmScheduled { .. }
                | RuntimeCommand::ScheduledEvents { .. }
                | RuntimeCommand::RecheckWork => {
                    unreachable!("applied before Inbox delivery")
                }
                RuntimeCommand::Collaboration(wake) => {
                    conversations.schedule_collaboration(world, wake, &mut blocked);
                    continue;
                }
                RuntimeCommand::Message(_) | RuntimeCommand::Recover(_) => {
                    match conversations.schedule(world, command, &mut blocked) {
                        Ok(Some(ready)) => ready,
                        Ok(None) => continue,
                        Err(_) => {
                            tracing::error!(
                                error_code = "queued_work_load_failed",
                                "Could not load queued Conversation work"
                            );
                            world.write_message(rig_harness::AppExit::error());
                            return;
                        }
                    }
                }
                RuntimeCommand::RunScheduled(run) => {
                    if matches!(run.stage, Stage::Precheck(_)) {
                        let active = agent_wait("precheck_is_active", || {
                            world.resource::<Journal>().store.precheck_is_active(run.id)
                        });
                        match active {
                            Ok(true) => {}
                            Ok(false) => continue,
                            Err(_) => {
                                world.write_message(rig_harness::AppExit::error());
                                return;
                            }
                        }
                    }
                    conversations.start_scheduled(world, *run);
                    continue;
                }
                RuntimeCommand::ReplyCommitted {
                    bot,
                    source,
                    duties,
                } => {
                    if let Some(&agent) = conversations.roots.get(&bot) {
                        let mut root = world.entity_mut(agent);
                        if let Some((entry, message_id)) = source {
                            root.get_mut::<LiveSources>()
                                .expect("a Bot root has its committed history mapping")
                                .committed(entry, message_id);
                        }
                        if let Some(duties) = duties {
                            root.insert(duties::system_prompt(duties.as_deref()));
                        }
                    }
                    continue;
                }
            };
            let TurnRequest {
                bot,
                history,
                message_id,
                text,
                card_response,
                attachments,
                desktop,
                stream,
                execution,
                continuation,
            } = request;
            let agent = match target {
                scheduler::Target::Steer(root) => root,
                scheduler::Target::Start(snapshot) => {
                    let Some(model) = resolve_model(world, &snapshot) else {
                        return;
                    };
                    conversations.root(world, bot, history, model)
                }
            };
            let response_input = card_response.is_some();
            let mut incoming = if let Some(continuation) = &continuation {
                let mut text = String::from(
                    "Continue the interrupted work identified by [Input to resume] in the committed Conversation history. \
                     Account for replies already shown.",
                );
                if !continuation.completed_effects.is_empty() {
                    text.push_str(" Completed external operations: ");
                    text.push_str(&continuation.completed_effects.join(", "));
                    text.push('.');
                }
                text.push_str(" Avoid repeating writes. If a matching operation must be repeated, the user must confirm it again.");
                Incoming::new(text, DeliveryMode::Steer).with_author(Author::plugin("metheus-daemon"))
            } else {
                let text = card_response.map_or(text, |response| {
                    serde_json::to_string(&response).expect("serialize Card Response")
                });
                Incoming::new(text, DeliveryMode::Steer).literal()
            };
            let connection = world
                .get::<Connection>(agent)
                .expect("a Bot has its admitted connection");
            let mut references = Vec::new();
            for (position, attachment) in attachments.into_iter().enumerate() {
                if let Some(document_id) = attachment.inline_document_id {
                    references.push(serde_json::json!({
                        "position": position + 1, "filename": attachment.name, "document_id": document_id,
                    }));
                }
                match inbox_part(attachment, &connection.spec) {
                    Ok(part) => incoming.parts.push(MessagePart::Attachment(part)),
                    Err(warning) => {
                        world.resource::<Writer>().0.record_attachment_warning(
                            bot,
                            warning,
                            stream.clone(),
                        );
                    }
                }
            }
            if !references.is_empty() {
                incoming.parts.push(MessagePart::Text(serde_json::json!({ "attachments": references }).to_string()));
            }
            let mut delivery = world.spawn((
                incoming,
                ForAgent(agent),
                UserMessageOrigin(UserMessageSource { bot, message_id }),
                ExecutionLease(execution),
            ));
            if response_input {
                delivery.insert(CardResponseInput);
            }
            if let Some(continuation) = continuation {
                delivery.insert(ContinueWork(*continuation));
            }
            if let Some(desktop) = desktop {
                delivery.insert(DesktopSource(desktop));
            }
            if let Some(stream) = stream {
                delivery.insert(ReplySubscriber(stream));
            }
            if let Some(note) = inform {
                world.spawn((
                    Incoming::new(note, DeliveryMode::Inform).with_author(Author::plugin("metheus-daemon")),
                    ForAgent(agent),
                ));
            }
        }
    });
    if !stopped.is_empty() {
        for run in stopped {
            scheduled_tasks::stop(world, run);
        }
        // Rig settles stops through deferred commands. Settlement observers need Conversations.
        world.flush();
    }
    world.resource_scope(|world, mut conversations: Mut<Conversations>| {
        for (events, observed) in event_batches {
            for event in events {
                let history = conversations.scheduled_history(event.registration.bot);
                match world
                    .resource::<Writer>()
                    .0
                    .start_scheduled_event(event, history)
                {
                    Ok(Some(run)) => conversations.start_scheduled(world, run),
                    Ok(None) => {}
                    Err(_) => {
                        world.write_message(rig_harness::AppExit::error());
                        return;
                    }
                }
            }
            let _ = observed.send(());
        }
        conversations.complete_prechecks(world);
        conversations.start_due(world);
    });
}

fn deliver_during_shutdown(world: &mut World, shutdown: &Shutdown) {
    let roots = {
        let mut conversations = world.resource_mut::<Conversations>();
        conversations.deferred.clear();
        conversations.collaborations.clear();
        conversations.settled.clear();
        std::mem::take(&mut conversations.roots)
    };
    // Dropping the linked Rig entities cancels work without settling it as a user stop.
    // The durable work still follows the ordinary startup recovery rules.
    for root in roots.into_values() {
        world.despawn(root);
    }
    world.despawn_all::<Or<(With<scheduled_tasks::Checking>, With<Alarm>)>>();
    shutdown.work_cancelled();
    if shutdown.exit_ready() {
        world.write_message(rig_harness::AppExit::Success);
        return;
    }
    // An HTTP deletion admitted earlier still needs the ordered writer handoff.
    world.resource_scope(|world, mut conversations: Mut<Conversations>| {
        while let Ok(command) = conversations.pending.try_recv() {
            if let RuntimeCommand::DeleteBot { bot, reply } = command {
                let result = delete_bot(world, &mut conversations, bot);
                let _ = reply.send(result);
            }
        }
    });
}

fn resolve_model(world: &mut World, snapshot: &ModelAdmissionSnapshot) -> Option<Connection> {
    match providers::resolve(snapshot) {
        Ok(connection) => Some(connection),
        Err(error) => {
            metheus_daemon_core::logging::failure(
                "model_connection_failed",
                "Could not initialize the admitted model connection",
                &error,
            );
            world.write_message(rig_harness::AppExit::error());
            None
        }
    }
}

fn refresh_connection(world: &mut World, agent: Entity, model: Connection) {
    if world
        .get::<Connection>(agent)
        .is_none_or(|old| !Arc::ptr_eq(&old.spec, &model.spec))
    {
        let choice = ModelChoice(model.spec.reference());
        world.entity_mut(agent).insert((model, choice));
    }
}

impl Conversations {
    fn root(
        &mut self,
        world: &mut World,
        bot: Uuid,
        history: Option<RestoredConversation>,
        model: Connection,
    ) -> Entity {
        if let Some(&agent) = self.roots.get(&bot) {
            refresh_connection(world, agent, model);
            return agent;
        }
        let profile = history
            .expect("admission restores the profile for a new root")
            .bot;
        let tools = world.resource::<ConversationTools>();
        let tools = ToolAccess::only(tools.all());
        let choice = ModelChoice(model.spec.reference());
        let work_dir = world
            .get_resource::<WorkspaceRoot>()
            .map(|workspace| WorkDir(workspace.0.clone()));
        let mut agent = spawn_root(
            world,
            (
                AgentId(bot.to_string()),
                Name::new(profile.name),
                duties::system_prompt(profile.duties.as_deref()),
                BotAgent(bot),
                Conversation::default(),
                LiveSources::default(),
                model,
                choice,
                tools,
            ),
        );
        if let Some(dir) = work_dir {
            agent.insert(dir);
        }
        let agent = agent.id();
        self.roots.insert(bot, agent);
        agent
    }

    fn start_scheduled(&mut self, world: &mut World, run: Run) {
        let Run {
            id,
            bot,
            task,
            stage,
        } = run;
        let destination = match &stage {
            Stage::Precheck(_) => DestinationKind::Daemon,
            Stage::Action(_) => DestinationKind::Model,
        };
        world.resource::<Journal>().store.activities.start(
            bot,
            id,
            ActivityKind::ScheduledTask,
            &task.name,
            destination,
        );
        match stage {
            Stage::Precheck(definition) => scheduled_tasks::check(world, id, bot, task, definition),
            Stage::Action(action) => {
                if let Some(snapshot) = action.model {
                    let Some(model) = resolve_model(world, &snapshot) else {
                        return;
                    };
                    // Runs dispatch to a child and never replace a foreground connection.
                    let root = match self.roots.get(&bot) {
                        Some(&root) => root,
                        None => self.root(world, bot, action.history, model.clone()),
                    };
                    scheduled_tasks::spawn(
                        world,
                        root,
                        id,
                        task,
                        action.finding,
                        model,
                        &action.completed_effects,
                    );
                } else {
                    scheduled_tasks::model_unconfigured(world, id);
                }
            }
        }
    }

    fn complete_prechecks(&mut self, world: &mut World) {
        for (bot, id, observation) in scheduled_tasks::completed_checks(world) {
            let history = self.scheduled_history(bot);
            match world
                .resource::<Writer>()
                .0
                .complete_precheck(id, observation, history)
            {
                Ok(Some(run)) => self.start_scheduled(world, run),
                Ok(None) => {
                    world.resource::<Journal>().store.activities.finish(
                        bot,
                        id,
                        ActivityKind::ScheduledTask,
                        TerminalStatus::Completed,
                        None,
                    );
                }
                Err(_) => {
                    let problem = metheus_protocol::ProblemKind::Daemon(
                        metheus_protocol::Problem::StorageFailed,
                    );
                    world.resource::<Journal>().store.activities.finish(
                        bot,
                        id,
                        ActivityKind::ScheduledTask,
                        TerminalStatus::Failed,
                        Some(&problem),
                    );
                    world.write_message(rig_harness::AppExit::error());
                    return;
                }
            }
        }
    }

    fn scheduled_history(&self, bot: Uuid) -> History {
        if self.roots.contains_key(&bot) {
            History::Live
        } else {
            History::Restore
        }
    }

    fn start_due(&mut self, world: &mut World) {
        let mut alarms = world.query_filtered::<Entity, (With<Alarm>, With<Due>)>();
        let due: Vec<_> = alarms.iter(world).collect();
        for entity in due {
            let alarm = world
                .entity_mut(entity)
                .take::<Alarm>()
                .expect("due alarm is present");
            world.despawn(entity);
            let history = self.scheduled_history(alarm.bot);
            match world.resource::<Writer>().0.start_scheduled(
                alarm.bot,
                alarm.id,
                alarm.deadline,
                history,
            ) {
                Ok(Some(run)) => self.start_scheduled(world, run),
                Ok(None) => {}
                Err(_) => {
                    world.write_message(rig_harness::AppExit::error());
                    return;
                }
            }
        }
    }
}

fn limit_subagent_tools(
    added: On<Add<SpawnedAgent>>,
    spawned: Query<&SpawnedAgent>,
    access: Query<&ToolAccess>,
    tools: Res<ConversationTools>,
    mut commands: Commands,
) {
    if let Ok(&SpawnedAgent(child)) = spawned.get(added.entity)
        && let Ok(access) = access.get(child)
    {
        commands.entity(child).insert(access.narrow(tools.shared()));
    }
}

fn on_delivery(
    delivered: On<Add<DeliveredIn>>,
    incoming: Query<(&DeliveredIn, &DeliveredAs, &UserMessageOrigin, &ForAgent)>,
    mut commands: Commands,
) {
    let Ok((&DeliveredIn(turn), &DeliveredAs(entry), &UserMessageOrigin(source), &ForAgent(agent))) =
        incoming.get(delivered.entity)
    else {
        return;
    };
    let entity = delivered.entity;
    commands.queue(move |world: &mut World| {
        let stream = world.entity_mut(entity).take::<ReplySubscriber>();
        let execution = world.entity_mut(entity).take::<ExecutionLease>();
        let desktop = world.get::<DesktopSource>(entity).copied();
        let continuation = world.entity_mut(entity).take::<ContinueWork>();
        let card_response = world.get::<CardResponseInput>(entity).is_some();
        let authored = continuation.is_none() && !card_response;
        if continuation.is_none()
            && let Some(mut observation) = world.get_mut::<LiveSources>(agent)
        {
            observation.committed(reply_entry_id(entry), source.message_id);
        }
        let conversation = world
            .get::<Conversation>(agent)
            .expect("the addressed Agent owns a Conversation");
        let index = conversation
            .index_of(entry)
            .expect("Rig recorded the delivered entry");
        let mut original = conversation
            .entry(index)
            .expect("the delivered entry is in the Conversation");
        let mut had_attachments = false;
        if let Message::User { content } = &*original.message
            && let [text, _, ..] = content.as_slice()
        {
            original.message = Arc::new(Message::User {
                content: vec![text.clone()],
            });
            had_attachments = true;
        }
        let mut turn = world.entity_mut(turn);
        if card_response {
            turn.insert(CardResponseInput);
        }
        let mut delivery = turn.entry::<TurnDelivery>().or_default().into_mut();
        debug_assert!(delivery.messages.last().is_none_or(|prev| {
            prev.source.bot == source.bot && prev.source.message_id < source.message_id
        }));
        delivery.messages.push(DeliveredUser {
            id: entry,
            source,
            original,
            authored,
            continuation: continuation.is_some(),
            had_attachments,
            desktop,
        });
        delivery.streams.extend(stream.map(|stream| stream.0));
        delivery.executions.extend(execution.map(|lease| lease.0));
        if let Some(continuation) = continuation {
            turn.insert(continuation);
        }
        turn.insert_if_new(DutyTurn::default());
    });
}

fn on_turn(
    added: On<Add<TurnOf>>,
    turns: Query<&TurnOf>,
    roots: Query<(), With<BotAgent>>,
    journal: Res<Journal>,
    mut commands: Commands,
) {
    if let Ok(&TurnOf(agent)) = turns.get(added.entity)
        && roots.contains(agent)
    {
        // Report-only Turns can be admitted without any conversation_work row.
        commands.entity(added.entity).insert((
            ReplyTurn {
                id: Uuid::new_v4(),
                evidence: Default::default(),
                started_reports: 0,
                model: None,
                last_interim: None,
            },
            ExecutionLease(journal.store.admit_execution()),
        ));
    }
}

fn on_model_request(
    built: On<Add<ModelRequest>>,
    calls: Query<(&CallOf, &ForAgent, &Effect, &ModelRequest), With<TurnCall>>,
    mut turns: Query<(
        &mut ReplyTurn,
        Option<&DeliveredReports>,
        Option<&mut TurnDelivery>,
    )>,
    roots: Query<&BotAgent>,
    scopes: ExecutionScopes,
    (writer, journal): (Res<Writer>, Res<Journal>),
    mut commands: Commands,
) {
    let Ok((&CallOf(turn), &ForAgent(agent), effect, request)) = calls.get(built.entity) else {
        return;
    };
    let (Ok(&BotAgent(bot)), Ok((mut reply, reports, mut delivery))) =
        (roots.get(agent), turns.get_mut(turn))
    else {
        return;
    };
    let subscribers = delivery
        .as_ref()
        .map_or(0, |delivery| delivery.streams.len());
    reply.begin_model_step(effect.id(), subscribers);
    let new_reports = reports.map_or(&[][..], |reports| &reports.0[reply.started_reports..]);
    let new_sources = delivery
        .as_ref()
        .map_or(&[][..], |delivery| &delivery.messages[delivery.started..]);
    if !new_sources.is_empty() || !new_reports.is_empty() {
        let sources = new_sources.iter().map(|user| user.source).collect();
        let Ok(started) = writer
            .0
            .started(bot, reply.id, sources, new_reports.to_vec())
        else {
            commands
                .entity(built.entity)
                .try_insert_if_new(Outcome::refused("work could not be stored"));
            return;
        };
        let activity = if new_sources.is_empty() {
            ActivityStart::DelegatedReport
        } else {
            ActivityStart::Message
        };
        if scopes.for_call(built.entity, agent).is_none() {
            journal
                .store
                .begin_activity(bot, reply.id, started, activity);
        }
        reply.started_reports += new_reports.len();
        if let Some(delivery) = &mut delivery {
            delivery.started = delivery.messages.len();
        }
    }
    let Some(mut delivery) = delivery else {
        return;
    };
    delivery.step = request
        .history
        .as_ref()
        .and_then(|history| delivery.freeze(effect.id(), history));
    if let Some(step) = &delivery.step {
        step.attach(&mut commands, built.entity);
    }
}

fn on_tool_request(
    added: On<Add<ToolRequest>>,
    calls: Query<(&CallOf, &Effect, &ForAgent, &ToolRequest, &InReply)>,
    turns: Query<(&ReplyTurn, Option<&TurnDelivery>, Option<&DeliveredReports>)>,
    roots: Query<(&BotAgent, &AgentId)>,
    mut journal: ResMut<Journal>,
    mut commands: Commands,
) {
    let Ok((&CallOf(turn), effect, &ForAgent(agent), tool, place)) = calls.get(added.entity) else {
        return;
    };
    let Ok((reply, delivery, reports)) = turns.get(turn) else {
        return;
    };
    let input = delivery
        .and_then(|delivery| delivery.step.as_ref())
        .filter(|step| effect.parent == Some(step.effect));
    if let Some(step) = input {
        step.attach(&mut commands, added.entity);
    }
    if let Ok(bot) = roots.get(agent)
        && let Some(origin) = journal.prepare_delegation(
            input.map(|step| (step.origin.0, &step.authored)),
            reports,
            bot,
            reply.id,
            tool,
            place,
        )
    {
        commands.entity(added.entity).insert(origin);
    }
}

#[derive(Component)]
struct ModelTurnFailure(TurnFailure);

type CurrentModelCall = (With<ModelRequest>, Without<SupersededBy>);
type NewReplyCall = (Added<InReply>, Without<Admitted>);

fn on_model_call_settled(
    added: On<Add<Settled>>,
    calls: Query<(&ForAgent, &CallOf, &Outcome), CurrentModelCall>,
    roots: Query<(), With<BotAgent>>,
    mut commands: Commands,
) {
    let Ok((&ForAgent(agent), &CallOf(turn), outcome)) = calls.get(added.entity) else {
        return;
    };
    if roots.get(agent).is_err() {
        return;
    }
    let failure = match &outcome.0 {
        Err(error) => Some(classify_model_error(error)),
        Ok(Answered::Completion(response)) if turn_delivered_no_answer(&response.choice) => {
            Some(TurnFailure::EmptyModelReply)
        }
        Ok(_) => None,
    };
    let mut turn = commands.entity(turn);
    if let Some(failure) = failure {
        turn.try_insert(ModelTurnFailure(failure));
    } else {
        turn.try_remove::<ModelTurnFailure>();
    }
}

type ReplySettlement = Or<(With<Turn>, (With<Incoming>, With<UserMessageOrigin>))>;

fn on_settled(
    added: On<Add<Settled>>,
    settled: Query<&ForAgent, ReplySettlement>,
    mut deliveries: Query<&mut TurnDelivery>,
    mut roots: Query<(&mut Conversation, &mut LiveSources), With<BotAgent>>,
    incomplete: Query<&ContextRefusal>,
    mut conversations: ResMut<Conversations>,
) {
    let Ok(&ForAgent(agent)) = settled.get(added.entity) else {
        return;
    };
    let Ok((mut conversation, mut sources)) = roots.get_mut(agent) else {
        return;
    };
    let mut started = Vec::new();
    if let Ok(mut delivery) = deliveries.get_mut(added.entity) {
        started.extend(
            delivery.messages[..delivery.started]
                .iter()
                .map(|user| user.source.message_id),
        );
        delivery.only_card_responses = delivery.started > 0
            && delivery.messages[..delivery.started]
                .iter()
                .all(|user| !user.authored && !user.continuation);
        let context_refused = incomplete.get(added.entity).is_ok();
        // Keep durable input identity across settlement. Context refusals must
        // never feed the failed live entry into a later, independent Turn.
        for user in delivery.messages.drain(..) {
            if context_refused || user.continuation {
                sources.retire([user.id]);
                continue;
            }
            let range = match conversation.index_of(user.id) {
                Some(index) if user.had_attachments => index..index + 1,
                Some(_) => continue,
                None => {
                    let index = conversation
                        .entries()
                        .position(|entry| entry.id > user.id)
                        .unwrap_or_else(|| conversation.messages().len());
                    index..index
                }
            };
            conversation.restore(range, [user.original], Author::plugin("metheus-daemon"));
        }
    }
    conversations.settled.push((added.entity, started));
}

#[derive(Component)]
struct TurnSaveFailed(TurnFailure);

/// Rig adds InReply to the siblings in Commit, after appending their accepted
/// assistant entry. BetweenStages runs before Admit builds or gates any of those calls.
fn commit_interim_replies(
    calls: Query<(Entity, &CallOf, &ForAgent, &Effect, &InReply), NewReplyCall>,
    mut turns: Query<(&mut ReplyTurn, Option<&TurnDelivery>, Option<&TurnOutcome>)>,
    mut roots: Query<(&BotAgent, &Conversation, &mut LiveSources)>,
    scopes: ExecutionScopes,
    writer: Res<Writer>,
    mut commands: Commands,
) {
    for (call, &CallOf(turn_entity), &ForAgent(agent), effect, place) in &calls {
        let at = place.at();
        // The first sibling is present even if Rig refused it. All siblings share its entry.
        if at.index != 0 || scopes.for_call(call, agent).is_some() {
            continue;
        }
        let (Ok((mut turn, delivery, ending)), Ok((&BotAgent(bot), history, mut sources))) =
            (turns.get_mut(turn_entity), roots.get_mut(agent))
        else {
            continue;
        };
        if turn.last_interim == Some(at.reply)
            || matches!(
                ending,
                Some(TurnOutcome::Failed(_) | TurnOutcome::Stopped(_))
            )
        {
            continue;
        }
        let Some(step) = turn.model.filter(|step| effect.parent == Some(step.effect)) else {
            continue;
        };
        let entry = history
            .index_of(at.reply)
            .and_then(|index| history.messages().get(index));
        let Some(Message::Assistant(message)) = entry.map(|message| &**message) else {
            continue;
        };
        let streams = delivery.map_or(&[][..], |delivery| delivery.admitted_streams(step));
        let Some(text) = interim_text(message) else {
            continue;
        };
        let entry = reply_entry_id(at.reply);
        let mut reply = Reply::from(text);
        reply.parts.evidence = turn.evidence.clone();
        match writer
            .0
            .commit_interim_reply(bot, step.position, entry, reply, streams)
        {
            Ok(id) => {
                sources.committed(entry, id);
                turn.last_interim = Some(at.reply);
            }
            Err(_) => {
                let reason = "The Agent Daemon could not store the Interim Reply";
                // A failed Turn blocks dispatch. Answer its new siblings before Gate too,
                // so they never enter approval or other pre-dispatch processing.
                for (sibling, &CallOf(owner), _, _, place) in &calls {
                    if owner == turn_entity && place.at().reply == at.reply {
                        commands
                            .entity(sibling)
                            .try_insert_if_new(Outcome::refused(reason));
                    }
                }
                commands.entity(turn_entity).insert((
                    TurnSaveFailed(TurnFailure::InterimReplyUnsaved),
                    TurnOutcome::Failed(reason.into()),
                ));
            }
        }
    }
}

pub(super) fn interim_text(message: &AssistantMessage) -> Option<String> {
    let text = message.text();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut calls = message.tool_calls().peekable();
    calls.peek()?;
    let echoes_status = calls.any(|call| {
        activity_status::purpose(&call.function).is_some_and(|phrase| phrase.trim() == trimmed)
    });
    (!echoes_status).then(|| trimmed.to_owned())
}

fn terminal_reply(
    message: &AssistantMessage,
    staged: ReplyParts,
    has_interim: bool,
    delivery: Option<&TurnDelivery>,
) -> Option<Option<Reply>> {
    let failed = message.stop.as_ref().is_some_and(StopReason::is_failure);
    let mut reply = Reply {
        text: message.text(),
        parts: if failed { Default::default() } else { staged },
    };
    if reply.is_image_only() {
        reply.text.clear();
    }
    if reply.text.trim().is_empty()
        && !reply.parts.updates.is_empty()
        && !delivery.is_some_and(|input| input.only_card_responses)
    {
        reply.text = reply
            .parts
            .updates
            .iter()
            .filter_map(|card| match card {
                metheus_daemon_core::cards::CardPart::BotCard { summary, .. } => {
                    Some(summary.as_str())
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n");
    }
    if !reply.is_empty() {
        Some(Some(reply))
    } else if has_interim && matches!(message.stop.as_ref(), Some(StopReason::Stop)) {
        Some(None)
    } else {
        None
    }
}

fn finish_turns(world: &mut World) {
    world.resource_scope(|world, mut conversations: Mut<Conversations>| {
        let conversations = &mut *conversations;
        for (settled, started) in conversations.settled.drain(..) {
            let Some(&ForAgent(agent)) = world.get::<ForAgent>(settled) else {
                continue;
            };
            let Some(&BotAgent(bot)) = world.get::<BotAgent>(agent) else {
                continue;
            };
            let reply = world.get::<Turn>(settled).and_then(|turn| {
                let conversation = world.get::<Conversation>(agent)?;
                let (_, record) = conversation
                    .turns()
                    .rev()
                    .find(|(_, record)| record.index == turn.index)?;
                match record.end {
                    Some(TurnEnd::Answered { answer }) => answer,
                    _ => None,
                }
            });
            let undelivered = if world.get::<DeliveredIn>(settled).is_none() {
                world
                    .get::<UserMessageOrigin>(settled)
                    .map(|source| source.0.message_id)
            } else {
                None
            };

            let mut staged = match world.get::<Turn>(settled).map(|turn| turn.index) {
                Some(turn) => world
                    .get_mut::<StagedReply>(agent)
                    .map_or_else(Default::default, |mut staged| staged.take(turn)),
                None => Default::default(),
            };
            let mut settled = world.entity_mut(settled);
            if let Some(turn) = settled.get::<ReplyTurn>() {
                staged.evidence = turn.evidence.clone();
            }
            let cancelled = settled.contains::<super::bot_computer::help::Cancelled>();
            let answer = match settled.get::<TurnOutcome>() {
                Some(TurnOutcome::Stopped(_)) if cancelled => Some(None),
                Some(TurnOutcome::Answered(Message::Assistant(message))) => terminal_reply(
                    message,
                    staged,
                    settled
                        .get::<ReplyTurn>()
                        .is_some_and(ReplyTurn::has_interim_reply),
                    settled.get::<TurnDelivery>(),
                ),
                _ => None,
            };
            let answer = answer.ok_or_else(|| {
                if let Some(failure) = settled.get::<TurnSaveFailed>() {
                    return failure.0;
                }
                if let Some(context) = settled.get::<ContextRefusal>() {
                    return match context {
                        ContextRefusal::BeforeTools => TurnFailure::ContextRetryable,
                        ContextRefusal::AfterTools => TurnFailure::ContextAfterTools,
                    };
                }
                if let Some(failure) = settled.get::<ModelTurnFailure>() {
                    return failure.0;
                }
                if matches!(settled.get::<TurnOutcome>(), Some(TurnOutcome::Answered(_))) {
                    TurnFailure::EmptyModelReply
                } else {
                    TurnFailure::BotFailed
                }
            });
            let duties = settled
                .take::<DutyTurn>()
                .filter(|_| !cancelled)
                .and_then(|turn| turn.update);
            let turn = settled.take::<ReplyTurn>();
            let (mut streams, mut executions) = settled
                .take::<TurnDelivery>()
                .map_or_else(Default::default, |delivery| {
                    (delivery.streams, delivery.executions)
                });
            executions.extend(settled.take::<ExecutionLease>().map(|lease| lease.0));
            if let Some(stream) = settled.take::<ReplySubscriber>() {
                streams.push(stream.0);
            }
            let reports = settled
                .take::<DeliveredReports>()
                .map_or_else(Vec::new, |reports| reports.0);
            if answer.is_ok()
                || !streams.is_empty()
                || !started.is_empty()
                || undelivered.is_some()
                || !reports.is_empty()
                || turn.as_ref().is_some_and(ReplyTurn::has_interim_reply)
                || settled.contains::<TurnSaveFailed>()
            {
                world.resource::<Writer>().0.settled(SettledTurn {
                    bot,
                    turn_id: turn.map_or_else(Uuid::new_v4, |turn| turn.id),
                    answer,
                    reply: reply.map(reply_entry_id),
                    duties,
                    work: Settlement {
                        started,
                        undelivered,
                        reports,
                    },
                    streams,
                    executions,
                });
            } else if !conversations.deferred.is_empty()
                && let Some(wake) = world.get_resource::<Wake>()
            {
                // An answerless Turn with no durable work can release the root
                // without producing a writer callback to wake Rig.
                wake.wake();
            }
        }
    });
}
