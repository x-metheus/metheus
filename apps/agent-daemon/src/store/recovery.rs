//! Narrow persistence for uncertain external effects and terminal Run failures.

use anyhow::{Context, Result, ensure};
use metheus_protocol::{Problem, ProblemBody, ProblemKind};
use ring::hmac;
use rusqlite::{Connection, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::Store;

pub(crate) mod dispatch;

#[cfg(test)]
mod tests;

/// Stable execution destination. MCP account revisions identify the scope across reconnects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum EffectScope {
    Daemon,
    Desktop {
        device: Uuid,
    },
    Mcp {
        connection: Uuid,
        account_revision: i64,
    },
    Http {
        binding_fingerprint: [u8; 32],
    },
}

/// A match key containing no raw arguments, account labels, or destination URLs.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct EffectKey {
    pub(crate) scope: EffectScope,
    operation: String,
    operation_fingerprint: [u8; 32],
    argument_fingerprint: [u8; 32],
}

impl EffectKey {
    #[cfg(test)]
    pub(crate) fn operation(&self) -> &str {
        &self.operation
    }
}

/// Fingerprint a canonical request. MCP callers pass the inner tool name and arguments.
/// Desktop callers pass the resolved device as scope and may leave the routing alias in arguments.
pub(crate) fn effect_key(
    db: &Connection,
    scope: EffectScope,
    operation: &str,
    mut arguments: Value,
) -> Result<EffectKey> {
    if matches!(scope, EffectScope::Desktop { .. })
        && let Some(arguments) = arguments.as_object_mut()
    {
        arguments.remove("device");
    }
    if scope == EffectScope::Daemon && operation == "shell" {
        normalize_shell_arguments(&mut arguments);
    }
    fingerprint_effect(&fingerprint_key(db)?, scope, operation, arguments)
}

fn normalize_shell_arguments(arguments: &mut Value) {
    let Some(arguments) = arguments.as_object_mut() else {
        return;
    };
    for (field, defaults) in shell_defaults() {
        if arguments
            .get(field)
            .is_some_and(|value| defaults.contains(value))
        {
            arguments.remove(field);
        }
    }
}

fn shell_defaults() -> [(&'static str, Vec<Value>); 3] {
    [
        ("credentials", vec![Value::Array(Vec::new())]),
        ("cwd", vec![Value::Null, ".".into(), "".into(), "./".into()]),
        ("timeout_secs", vec![Value::Null]),
    ]
}

fn fingerprint_effect(
    key: &hmac::Key,
    scope: EffectScope,
    operation: &str,
    mut arguments: Value,
) -> Result<EffectKey> {
    arguments.sort_all_objects();
    let label = match scope {
        EffectScope::Mcp { .. } => "mcp_call",
        _ => crate::logging::tool_name(operation),
    };
    let canonical_arguments = Zeroizing::new(serde_json::to_vec(&arguments)?);
    Ok(EffectKey {
        scope,
        operation: label.to_owned(),
        operation_fingerprint: fingerprint(key, b"operation\0", operation.as_bytes()),
        argument_fingerprint: fingerprint(key, b"arguments\0", &canonical_arguments),
    })
}

/// Databases already upgraded from v3 may contain hashes of the old argument forms.
/// When an equivalent call next arrives, consolidate those hashes before inspecting its guard.
fn shell_effect_key(db: &Connection, bot: Uuid, mut arguments: Value) -> Result<EffectKey> {
    let key = fingerprint_key(db)?;
    normalize_shell_arguments(&mut arguments);
    let canonical = fingerprint_effect(&key, EffectScope::Daemon, "shell", arguments.clone())?;
    let Value::Object(arguments) = arguments else {
        return Ok(canonical);
    };
    let mut variants = vec![arguments];
    for (field, defaults) in shell_defaults() {
        if variants[0].contains_key(field) {
            continue;
        }
        let explicit = variants
            .iter()
            .flat_map(|arguments| {
                defaults.iter().map(move |value| {
                    let mut arguments = arguments.clone();
                    arguments.insert(field.to_owned(), value.clone());
                    arguments
                })
            })
            .collect::<Vec<_>>();
        variants.extend(explicit);
    }
    let aliases = variants
        .into_iter()
        .skip(1)
        .map(|arguments| {
            serde_json::to_string(&fingerprint_effect(
                &key,
                EffectScope::Daemon,
                "shell",
                Value::Object(arguments),
            )?)
            .map_err(anyhow::Error::from)
        })
        .collect::<Result<Vec<_>>>()?;
    if aliases.is_empty() {
        return Ok(canonical);
    }
    let legacy = serde_json::to_string(&aliases)?;
    let has_alias: bool = db.query_row(
        "SELECT EXISTS (SELECT 1 FROM external_effect_guards WHERE effect_key IN (SELECT value FROM json_each(?1)))
             OR EXISTS (SELECT 1 FROM completed_effect_receipts WHERE bot_id = ?2 AND effect_key IN (SELECT value FROM json_each(?1)))",
        params![legacy, bot.as_bytes()],
        |row| row.get(0),
    )?;
    if !has_alias {
        return Ok(canonical);
    }
    let current = serde_json::to_string(&canonical)?;
    let tx = db.unchecked_transaction()?;
    tx.execute(
        "UPDATE external_effect_guards SET effect_key = ?2
         WHERE effect_key IN (SELECT value FROM json_each(?1))",
        params![legacy, current],
    )?;
    tx.execute(
        "INSERT INTO completed_effect_receipts (bot_id, owner_kind, owner_id, effect_key, completed_at, requires_confirmation)
         SELECT bot_id, owner_kind, owner_id, ?2, completed_at, requires_confirmation
         FROM completed_effect_receipts WHERE bot_id = ?3 AND effect_key IN (SELECT value FROM json_each(?1))
         ON CONFLICT (bot_id, owner_kind, owner_id, effect_key) DO UPDATE SET
             completed_at = min(completed_at, excluded.completed_at),
             requires_confirmation = max(requires_confirmation, excluded.requires_confirmation)",
        params![legacy, current, bot.as_bytes()],
    )?;
    tx.execute(
        "DELETE FROM completed_effect_receipts WHERE bot_id = ?2 AND effect_key IN (SELECT value FROM json_each(?1))",
        params![legacy, bot.as_bytes()],
    )?;
    tx.commit()?;
    Ok(canonical)
}

/// Bind an HTTP effect to its origin and credential handles without persisting either in plaintext.
pub(crate) fn http_scope(
    db: &Connection,
    url: &str,
    credential_handles: &[&str],
) -> Result<EffectScope> {
    let origin = url::Url::parse(url)?.origin().ascii_serialization();
    let mut handles = credential_handles.to_vec();
    handles.sort_unstable();
    handles.dedup();
    Ok(EffectScope::Http {
        binding_fingerprint: fingerprint(
            &fingerprint_key(db)?,
            b"http_binding\0",
            &serde_json::to_vec(&(origin, handles))?,
        ),
    })
}

fn fingerprint_key(db: &Connection) -> rusqlite::Result<hmac::Key> {
    let bytes = Zeroizing::new(db.query_row(
        "SELECT key FROM recovery_fingerprint_key WHERE singleton = 1",
        [],
        |row| row.get::<_, Vec<u8>>(0),
    )?);
    Ok(hmac::Key::new(hmac::HMAC_SHA256, &bytes))
}

fn fingerprint(key: &hmac::Key, domain: &[u8], value: &[u8]) -> [u8; 32] {
    let mut context = hmac::Context::with_key(key);
    context.update(domain);
    context.update(value);
    context
        .sign()
        .as_ref()
        .try_into()
        .expect("SHA-256 tag length")
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(crate) struct GuardId {
    pub(crate) bot: Uuid,
    pub(crate) call: Uuid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GuardState {
    InFlight,
    OutcomeUnknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EffectGuard {
    pub(crate) id: GuardId,
    pub(crate) state: GuardState,
}

/// Find every unresolved attempt for this effect, including possible duplicates from v3.
pub(crate) fn guards_for(db: &Connection, effect: &EffectKey) -> Result<Vec<EffectGuard>> {
    let mut select = db.prepare_cached(
        "SELECT bot_id, call_id, state = 'outcome_unknown' FROM external_effect_guards
         WHERE effect_key = ?1 ORDER BY bot_id, call_id",
    )?;
    Ok(select
        .query_map([serde_json::to_string(effect)?], |row| {
            Ok(EffectGuard {
                id: GuardId {
                    bot: Uuid::from_bytes(row.get(0)?),
                    call: Uuid::from_bytes(row.get(1)?),
                },
                state: if row.get(2)? {
                    GuardState::OutcomeUnknown
                } else {
                    GuardState::InFlight
                },
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// Reserve an effect in the dispatch transaction. For a manually approved repeat, pass the exact
/// set of unknown guard IDs the user confirmed. Returns false if another attempt won the race.
pub(crate) fn reserve_guard(
    tx: &Transaction<'_>,
    id: GuardId,
    effect: &EffectKey,
    confirmed_unknown: &[GuardId],
) -> Result<bool> {
    let current = guards_for(tx, effect)?;
    if current.len() != confirmed_unknown.len()
        || current.iter().any(|guard| {
            guard.state != GuardState::OutcomeUnknown || !confirmed_unknown.contains(&guard.id)
        })
    {
        return Ok(false);
    }
    // Reserve first, so an insert error leaves every old guard intact even if its caller recovers.
    insert_guard(tx, id, effect, None, GuardState::InFlight)?;
    for guard in current {
        clear_guard(tx, guard.id)?;
    }
    Ok(true)
}

pub(super) fn insert_guard(
    tx: &Transaction<'_>,
    id: GuardId,
    effect: &EffectKey,
    source_message: Option<i64>,
    state: GuardState,
) -> Result<()> {
    let state = match state {
        GuardState::InFlight => "in_flight",
        GuardState::OutcomeUnknown => "outcome_unknown",
    };
    tx.execute(
        "INSERT INTO external_effect_guards (bot_id, call_id, effect_key, source_message_id, state)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            id.bot.as_bytes(),
            id.call.as_bytes(),
            serde_json::to_string(effect)?,
            source_message,
            state
        ],
    )?;
    Ok(())
}

/// Mark a dispatched effect whose outcome could not be determined.
pub(crate) fn mark_guard_unknown(tx: &Transaction<'_>, id: GuardId) -> rusqlite::Result<bool> {
    Ok(tx.execute(
        "UPDATE external_effect_guards SET state = 'outcome_unknown' WHERE bot_id = ?1 AND call_id = ?2",
        params![id.bot.as_bytes(), id.call.as_bytes()],
    )? != 0)
}

/// Remove the reservation for a call that settled cleanly.
pub(crate) fn clear_guard(tx: &Transaction<'_>, id: GuardId) -> rusqlite::Result<bool> {
    Ok(tx.execute(
        "DELETE FROM external_effect_guards WHERE bot_id = ?1 AND call_id = ?2",
        params![id.bot.as_bytes(), id.call.as_bytes()],
    )? != 0)
}

pub(super) fn recover_guards(tx: &Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE external_effect_guards SET state = 'outcome_unknown' WHERE state = 'in_flight'",
        [],
    )?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReceiptOwner {
    Turn(Uuid),
    ScheduledRun(Uuid),
}

impl ReceiptOwner {
    fn parts(self) -> (&'static str, Uuid) {
        match self {
            Self::Turn(id) => ("turn", id),
            Self::ScheduledRun(id) => ("scheduled_run", id),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EffectReceipt {
    pub(crate) effect: EffectKey,
    pub(crate) completed_at: i64,
}

/// Summaries for model prompts. Each label comes from a static allowlist.
pub(crate) fn completed_effect_labels(receipts: Vec<EffectReceipt>) -> Vec<String> {
    receipts
        .into_iter()
        .map(|receipt| {
            let scope = match receipt.effect.scope {
                EffectScope::Daemon => "Agent Daemon",
                EffectScope::Desktop { .. } => "paired desktop",
                EffectScope::Mcp { .. } => "MCP connection",
                EffectScope::Http { .. } => "HTTP destination",
            };
            format!(
                "{} ({scope})",
                crate::logging::tool_name(&receipt.effect.operation)
            )
        })
        .collect()
}

pub(crate) const MAX_EFFECT_RECEIPTS: usize = 64;

/// Record a successful effect. At capacity, fail without forgetting any prior effects.
/// The caller can roll back settlement and keep the guard if the receipt could not be stored.
pub(crate) fn record_effect_receipt(
    tx: &Transaction<'_>,
    bot: Uuid,
    owner: ReceiptOwner,
    receipt: &EffectReceipt,
) -> Result<()> {
    let (kind, owner_id) = owner.parts();
    let key = serde_json::to_string(&receipt.effect)?;
    let count: usize = tx.query_row(
        "SELECT count(*) FROM completed_effect_receipts
         WHERE bot_id = ?1 AND owner_kind = ?2 AND owner_id = ?3 AND effect_key != ?4",
        params![bot.as_bytes(), kind, owner_id.as_bytes(), key],
        |row| row.get(0),
    )?;
    ensure!(
        count < MAX_EFFECT_RECEIPTS,
        "completed effect receipt limit reached"
    );
    tx.execute(
        "INSERT INTO completed_effect_receipts (bot_id, owner_kind, owner_id, effect_key, completed_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (bot_id, owner_kind, owner_id, effect_key) DO NOTHING",
        params![bot.as_bytes(), kind, owner_id.as_bytes(), key, receipt.completed_at],
    )?;
    Ok(())
}

/// Read a Turn or Run's receipts in completion order.
pub(crate) fn effect_receipts(
    db: &Connection,
    bot: Uuid,
    owner: ReceiptOwner,
) -> Result<Vec<EffectReceipt>> {
    let (kind, owner_id) = owner.parts();
    let mut select = db.prepare_cached(
        "SELECT effect_key, completed_at FROM completed_effect_receipts
         WHERE bot_id = ?1 AND owner_kind = ?2 AND owner_id = ?3 ORDER BY completed_at, rowid",
    )?;
    let rows = select.query_map(params![bot.as_bytes(), kind, owner_id.as_bytes()], |row| {
        Ok((row.get::<_, String>(0)?, row.get(1)?))
    })?;
    rows.map(|row| {
        let (effect, completed_at) = row?;
        Ok(EffectReceipt {
            effect: serde_json::from_str(&effect)?,
            completed_at,
        })
    })
    .collect()
}

pub(super) fn completed_effect_needs_confirmation(
    db: &Connection,
    bot: Uuid,
    owner: ReceiptOwner,
    effect: &EffectKey,
) -> Result<bool> {
    let (kind, id) = owner.parts();
    let key = serde_json::to_string(effect)?;
    Ok(db.query_row(
        "SELECT EXISTS (SELECT 1 FROM completed_effect_receipts
         WHERE bot_id = ?1 AND owner_kind = ?2 AND owner_id = ?3 AND effect_key = ?4
           AND requires_confirmation = 1)",
        params![bot.as_bytes(), kind, id.as_bytes(), key],
        |row| row.get(0),
    )?)
}

fn require_confirmation(
    tx: &Transaction<'_>,
    bot: Uuid,
    owner: ReceiptOwner,
    effect: &EffectKey,
) -> Result<()> {
    let (kind, id) = owner.parts();
    tx.execute(
        "UPDATE completed_effect_receipts SET requires_confirmation = 1
         WHERE bot_id = ?1 AND owner_kind = ?2 AND owner_id = ?3 AND effect_key = ?4",
        params![
            bot.as_bytes(),
            kind,
            id.as_bytes(),
            serde_json::to_string(effect)?
        ],
    )?;
    Ok(())
}

/// Protect all completed effects when an Action retries under the same Run ID.
pub(super) fn require_completed_effect_confirmation(
    db: &Connection,
    bot: Uuid,
    owner: ReceiptOwner,
) -> rusqlite::Result<usize> {
    let (kind, id) = owner.parts();
    db.execute(
        "UPDATE completed_effect_receipts SET requires_confirmation = 1
         WHERE bot_id = ?1 AND owner_kind = ?2 AND owner_id = ?3",
        params![bot.as_bytes(), kind, id.as_bytes()],
    )
}

/// Protect completed effects in a new Turn while another input still waits on the old Turn.
pub(super) fn copy_effect_receipts(
    tx: &Transaction<'_>,
    bot: Uuid,
    previous: ReceiptOwner,
    replacement: ReceiptOwner,
) -> Result<()> {
    for receipt in effect_receipts(tx, bot, previous)? {
        record_effect_receipt(tx, bot, replacement, &receipt)?;
        require_confirmation(tx, bot, replacement, &receipt.effect)?;
    }
    Ok(())
}

/// Carry receipts and in-flight reservations forward to the replacement attempt.
pub(crate) fn transfer_effect_receipts(
    tx: &Transaction<'_>,
    bot: Uuid,
    previous: ReceiptOwner,
    replacement: ReceiptOwner,
) -> Result<()> {
    if previous != replacement {
        copy_effect_receipts(tx, bot, previous, replacement)?;
        clear_effect_receipts(tx, bot, previous)?;
        if let (ReceiptOwner::Turn(previous), ReceiptOwner::Turn(replacement)) =
            (previous, replacement)
        {
            tx.execute(
                "UPDATE external_effect_guards SET receipt_turn_id = ?3
                 WHERE bot_id = ?1 AND receipt_turn_id = ?2",
                params![bot.as_bytes(), previous.as_bytes(), replacement.as_bytes()],
            )?;
        }
    }
    Ok(())
}

/// Forget receipts once the Turn or Run no longer has a continuation.
pub(crate) fn clear_effect_receipts(
    tx: &Transaction<'_>,
    bot: Uuid,
    owner: ReceiptOwner,
) -> rusqlite::Result<()> {
    let (kind, owner_id) = owner.parts();
    tx.execute(
        "DELETE FROM completed_effect_receipts WHERE bot_id = ?1 AND owner_kind = ?2 AND owner_id = ?3",
        params![bot.as_bytes(), kind, owner_id.as_bytes()],
    )?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename = "ScheduledTaskSettingsShortcut", rename_all = "snake_case")]
pub(crate) enum SettingsShortcut {
    Providers,
    Credentials,
    Mcp,
}

impl SettingsShortcut {
    pub(crate) fn for_problem(problem: &ProblemKind) -> Option<Self> {
        match problem {
            ProblemKind::Daemon(
                Problem::ScheduledActionProviderSetupRequired
                | Problem::TurnProviderRateLimited
                | Problem::TurnProviderUnavailable
                | Problem::TurnStreamTruncated,
            ) => Some(Self::Providers),
            ProblemKind::Daemon(
                Problem::VaultKeyPathInvalid
                | Problem::VaultKeyUnavailable
                | Problem::VaultKeyInvalid
                | Problem::VaultCiphertextUnreadable
                | Problem::ToolVaultCredentialMissing
                | Problem::ToolVaultApprovalRequired
                | Problem::ToolEphemeralCredentialUnavailable
                | Problem::ToolShellCredentialApprovalRequired
                | Problem::ToolCredentialRequestNeedsConversation,
            ) => Some(Self::Credentials),
            ProblemKind::Daemon(
                Problem::ToolMcpConnectionUnavailable | Problem::ToolMcpConnectionChanged,
            ) => Some(Self::Mcp),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Providers => "providers",
            Self::Credentials => "credentials",
            Self::Mcp => "mcp",
        }
    }
}

/// A retained failure. Older history can lack a recorded timestamp.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScheduledRunFailure {
    pub(crate) task: Uuid,
    pub(crate) run: Uuid,
    pub(crate) task_name: Option<String>,
    pub(crate) problem: ProblemBody,
    #[cfg_attr(test, specta(type = Option<specta_typescript::Number>))]
    pub(crate) failed_at: Option<i64>,
    pub(crate) deleted_one_time_plan: bool,
    pub(crate) settings_shortcut: Option<SettingsShortcut>,
}

/// Retain one terminal failure per Run and keep the newest ten failures for this Bot.
pub(crate) fn record_scheduled_failure(
    tx: &Transaction<'_>,
    bot: Uuid,
    failure: &ScheduledRunFailure,
) -> Result<()> {
    tx.execute(
        "INSERT INTO scheduled_run_failures
         (bot_id, task_id, run_id, task_name, problem, failed_at, deleted_one_time_plan, settings_shortcut)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT (bot_id, run_id) DO NOTHING",
        params![bot.as_bytes(), failure.task.as_bytes(), failure.run.as_bytes(), failure.task_name,
            serde_json::to_string(&failure.problem)?, failure.failed_at, failure.deleted_one_time_plan,
            failure.settings_shortcut.map(SettingsShortcut::as_str)],
    )?;
    tx.execute(
        "DELETE FROM scheduled_run_failures WHERE rowid IN (
             SELECT rowid FROM scheduled_run_failures WHERE bot_id = ?1
             ORDER BY failed_at DESC, rowid DESC LIMIT -1 OFFSET 10
         )",
        [bot.as_bytes()],
    )?;
    Ok(())
}

/// Remove old failures for a plan through the timestamp of a successful Run.
pub(crate) fn clear_scheduled_failures(
    tx: &Transaction<'_>,
    bot: Uuid,
    task: Uuid,
    through: i64,
) -> rusqlite::Result<usize> {
    tx.execute(
        "DELETE FROM scheduled_run_failures WHERE bot_id = ?1 AND task_id = ?2 AND (failed_at IS NULL OR failed_at <= ?3)",
        params![bot.as_bytes(), task.as_bytes(), through],
    )
}

/// List a Bot's retained failures, newest first, including failures of removed plans.
pub(super) fn scheduled_run_failures(
    db: &Connection,
    bot: Uuid,
) -> Result<Vec<ScheduledRunFailure>> {
    let mut select = db.prepare_cached(
        "SELECT task_id, run_id, task_name, problem, failed_at, deleted_one_time_plan, settings_shortcut
         FROM scheduled_run_failures WHERE bot_id = ?1 ORDER BY failed_at DESC, rowid DESC",
    )?;
    let rows = select.query_map([bot.as_bytes()], |row| {
        Ok((
            Uuid::from_bytes(row.get(0)?),
            Uuid::from_bytes(row.get(1)?),
            row.get(2)?,
            row.get::<_, String>(3)?,
            row.get(4)?,
            row.get(5)?,
            row.get::<_, Option<String>>(6)?,
        ))
    })?;
    rows.map(|row| {
        let (task, run, task_name, problem, failed_at, deleted_one_time_plan, shortcut) = row?;
        let settings_shortcut = match shortcut.as_deref() {
            Some("providers") => Some(SettingsShortcut::Providers),
            Some("credentials") => Some(SettingsShortcut::Credentials),
            Some("mcp") => Some(SettingsShortcut::Mcp),
            None => None,
            Some(_) => anyhow::bail!("invalid Scheduled Task Settings shortcut"),
        };
        Ok(ScheduledRunFailure {
            task,
            run,
            task_name,
            failed_at,
            deleted_one_time_plan,
            settings_shortcut,
            problem: serde_json::from_str(&problem).context("read coded Run failure")?,
        })
    })
    .collect()
}

impl Store {
    #[cfg(test)]
    pub(crate) async fn scheduled_run_failures(
        &self,
        bot: Uuid,
    ) -> Result<Vec<ScheduledRunFailure>> {
        self.run(move |db| scheduled_run_failures(&db.connection, bot))
            .await
    }

    /// Dismiss just this Run's failure and publish the Scheduled Tasks invalidation in the same commit.
    pub(crate) async fn dismiss_scheduled_run_failure(&self, bot: Uuid, run: Uuid) -> Result<bool> {
        let dismissed = self
            .run(move |db| {
                let tx = db.connection.transaction()?;
                let deleted = tx.execute(
                    "DELETE FROM scheduled_run_failures WHERE bot_id = ?1 AND run_id = ?2",
                    params![bot.as_bytes(), run.as_bytes()],
                )? != 0;
                if deleted {
                    super::scheduled_tasks::changed(&tx, bot)?;
                }
                tx.commit()?;
                Ok(deleted)
            })
            .await?;
        if dismissed {
            self.events_changed();
        }
        Ok(dismissed)
    }
}
