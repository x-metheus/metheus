use anyhow::Result;
use metheus_protocol::{Problem, ProblemBody};
use rig_core::message::ToolFunction;
use ring::{
    digest,
    rand::{SecureRandom, SystemRandom},
};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::agent::execution_permissions::{ExecutionScope, PermissionMode};
use crate::store::recovery::{
    self, EffectScope, GuardId, GuardState, ScheduledRunFailure, SettingsShortcut,
};
use crate::store::{Role, mcp};

// Only the historical v3 migration reads this input. Serde ignores retired retry fields.
#[derive(Deserialize)]
struct LegacyToolInput {
    function: ToolFunction,
    destination: LegacyToolDestination,
    source: Option<i64>,
    execution: Option<ExecutionScope>,
}

#[derive(Deserialize)]
enum LegacyToolDestination {
    Daemon,
    Desktop(Uuid),
    Mcp(crate::mcp::Binding),
}

pub(super) fn migrate(tx: &Transaction<'_>) -> Result<()> {
    tx.execute_batch(include_str!("v4_recovery.sql"))?;
    let mut key = Zeroizing::new([0_u8; 32]);
    SystemRandom::new()
        .fill(&mut *key)
        .map_err(|_| anyhow::anyhow!("generate recovery fingerprint key"))?;
    tx.execute(
        "INSERT INTO recovery_fingerprint_key VALUES (1, ?1)",
        [&key[..]],
    )?;
    extract_recovery(tx)?;
    tx.execute_batch(include_str!("v4_timeline.sql"))?;
    Ok(())
}

fn extract_recovery(tx: &Transaction<'_>) -> Result<()> {
    let mut select = tx.prepare(
        "SELECT t.position, t.bot_id, t.settled, t.data, r.input
         FROM conversation_timeline t LEFT JOIN tool_retry_inputs r USING (position)
         WHERE t.kind = 'tool' AND (t.settled = 0 OR json_extract(t.data, '$.status') IN ('failed', 'interrupted'))
         ORDER BY t.position",
    )?;
    let mut rows = select.query([])?;
    while let Some(row) = rows.next()? {
        let position = row.get(0)?;
        let bot = Uuid::from_bytes(row.get(1)?);
        let settled = row.get(2)?;
        let event: Value = serde_json::from_str(row.get_ref(3)?.as_str()?)?;
        let input: Option<Value> = row
            .get::<_, Option<String>>(4)?
            .map(|input| serde_json::from_str(&input))
            .transpose()?;
        import_guard(tx, bot, settled, &event, input.as_ref())?;
        import_failure(tx, bot, position, &event, input.as_ref())?;
    }
    Ok(())
}

fn import_guard(
    tx: &Transaction<'_>,
    bot: Uuid,
    settled: bool,
    event: &Value,
    input: Option<&Value>,
) -> Result<()> {
    // Precheck and Subagent snapshots can offer a Retry whose outcome is unknown. Only concrete
    // mutating tool dispatches belong in the external effect guard store.
    let unresolved = if settled {
        event["status"].as_str() == Some("interrupted")
            && event["retry"]["outcomeUnknown"].as_bool() == Some(true)
    } else {
        event["status"].as_str() == Some("running")
    };
    if !unresolved || !event["kind"].is_null() || event["subagent"].as_bool() == Some(true) {
        return Ok(());
    }
    let Some(input) =
        input.filter(|input| input["may_change_external_state"].as_bool() == Some(true))
    else {
        return Ok(());
    };
    let input: LegacyToolInput = serde_json::from_value(input.clone())?;
    if input.function.invalid_arguments.is_some()
        || input
            .execution
            .is_some_and(|scope| scope.mode == PermissionMode::ReadOnly)
    {
        return Ok(());
    }
    let name = input.function.name.as_str();
    let arguments = Value::Object(input.function.arguments);
    let (scope, operation, arguments) = match input.destination {
        LegacyToolDestination::Desktop(device)
            if matches!(name, "desktop_edit" | "desktop_write" | "desktop_shell") =>
        {
            (EffectScope::Desktop { device }, name, arguments)
        }
        LegacyToolDestination::Daemon if matches!(name, "shell" | "edit" | "write") => {
            (EffectScope::Daemon, name, arguments)
        }
        LegacyToolDestination::Daemon
            if name == "http_request"
                && matches!(
                    arguments["method"].as_str(),
                    Some("POST" | "PUT" | "PATCH" | "DELETE")
                ) =>
        {
            let Some(url) = arguments["url"].as_str() else {
                return Ok(());
            };
            if !url::Url::parse(url)
                .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
            {
                return Ok(());
            }
            let Some(credentials) = arguments["credentials"].as_array() else {
                return Ok(());
            };
            let handles = credentials
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>();
            if handles.is_empty() || handles.len() != credentials.len() {
                return Ok(());
            }
            let scope = recovery::http_scope(tx, url, &handles)?;
            (scope, name, arguments)
        }
        LegacyToolDestination::Mcp(binding) => {
            let Some(tool) = arguments["tool"].as_str() else {
                return Ok(());
            };
            if name != crate::mcp::CALL || !arguments["arguments"].is_object() {
                return Ok(());
            }
            let scope = EffectScope::Mcp {
                connection: binding.connection,
                account_revision: mcp::legacy_account_revision(tx, binding)?,
            };
            let effect = recovery::effect_key(tx, scope, tool, arguments["arguments"].clone())?;
            return save_guard(tx, bot, event, &effect, input.source);
        }
        _ => return Ok(()),
    };
    let effect = recovery::effect_key(tx, scope, operation, arguments)?;
    save_guard(tx, bot, event, &effect, input.source)
}

fn save_guard(
    tx: &Transaction<'_>,
    bot: Uuid,
    event: &Value,
    effect: &recovery::EffectKey,
    source: Option<i64>,
) -> Result<()> {
    let call = serde_json::from_value(event["id"].clone())?;
    recovery::insert_guard(
        tx,
        GuardId { bot, call },
        effect,
        source,
        GuardState::OutcomeUnknown,
    )
}

fn import_failure(
    tx: &Transaction<'_>,
    bot: Uuid,
    position: i64,
    event: &Value,
    input: Option<&Value>,
) -> Result<()> {
    let scope = input
        .filter(|input| input["spawn"].is_object())
        .map(|input| &input["execution"]);
    let scheduled = event["kind"].as_str() == Some("scheduled_task")
        || event["kind"].is_null() && legacy_action_offer(tx, bot, position)?;
    if !scheduled {
        return Ok(());
    }
    let recorded_task =
        uuid_field(event, "taskId").or_else(|| scope.and_then(|scope| uuid_field(scope, "task")));
    let recorded_run =
        uuid_field(event, "runId").or_else(|| scope.and_then(|scope| uuid_field(scope, "run")));
    // An older interrupted Run may have only an activity UUID, assigned independently of the Run.
    let task = recorded_task.unwrap_or_else(|| legacy_id(bot, position, b"task"));
    let run = recorded_run.unwrap_or_else(|| legacy_id(bot, position, b"run"));
    let interrupted = matches!(event["status"].as_str(), Some("running" | "interrupted"));
    let mut problem = serde_json::from_value::<ProblemBody>(event["problem"].clone())
        .unwrap_or_else(|_| {
            if interrupted {
                ProblemBody::new(
                    Problem::ScheduledRunInterrupted,
                    "The Scheduled Task Run was interrupted.".into(),
                )
            } else {
                ProblemBody::new(
                    Problem::ScheduledActionFailed,
                    "The Scheduled Task Action failed.".into(),
                )
            }
        });
    // The drawer uses the typed code. Legacy provider or tool detail can contain arbitrary text.
    problem.message = if interrupted {
        "The Scheduled Task Run was interrupted."
    } else {
        "The Scheduled Task Action failed."
    }
    .into();
    problem.field = None;
    problem.output = None;
    let settings_shortcut = SettingsShortcut::for_problem(&problem.problem).or_else(|| {
        (event["credentialRecovery"].as_bool() == Some(true))
            .then_some(SettingsShortcut::Credentials)
    });
    let deleted_one_time_plan = match (event["deletedOneTimePlan"].as_bool(), recorded_task) {
        (Some(deleted), _) => deleted,
        (None, Some(task)) => {
            let exists = tx
                .query_row(
                    "SELECT 1 FROM scheduled_tasks WHERE id = ?1 AND bot_id = ?2",
                    params![task.as_bytes(), bot.as_bytes()],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?
                .is_some();
            !exists && !scope.is_some_and(|scope| scope["autonomous"].as_bool() == Some(true))
        }
        (None, None) => false,
    };
    recovery::record_scheduled_failure(
        tx,
        bot,
        &ScheduledRunFailure {
            task,
            run,
            problem,
            settings_shortcut,
            deleted_one_time_plan,
            task_name: event["name"].as_str().map(str::to_owned),
            failed_at: event["failedAt"].as_i64(),
        },
    )
}

fn uuid_field(event: &Value, field: &str) -> Option<Uuid> {
    Uuid::parse_str(event[field].as_str()?).ok()
}

fn legacy_id(bot: Uuid, position: i64, kind: &[u8]) -> Uuid {
    let mut hash = digest::Context::new(&digest::SHA256);
    hash.update(b"metheus-legacy-scheduled-failure-v4\0");
    hash.update(kind);
    hash.update(bot.as_bytes());
    hash.update(&position.to_be_bytes());
    let mut bytes: [u8; 16] = hash.finish().as_ref()[..16]
        .try_into()
        .expect("UUID length");
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

fn legacy_action_offer(tx: &Transaction<'_>, bot: Uuid, position: i64) -> Result<bool> {
    // Before Action offers had a kind, the original offer was adjacent to a specific failure message.
    Ok(tx.query_row(
        "WITH RECURSIVE attempts(position, data) AS (
             SELECT position, data FROM conversation_timeline WHERE position = ?1
             UNION ALL
             SELECT t.position, t.data FROM conversation_timeline t JOIN attempts a
             ON t.bot_id = ?2 AND t.kind = 'tool' AND t.position < a.position
             AND t.item_id = json_extract(a.data, '$.retryOf')
         )
         SELECT EXISTS (
             SELECT 1 FROM attempts a JOIN conversation_timeline t
             ON t.position = a.position + CASE json_extract(a.data, '$.credentialRecovery')
                 WHEN 1 THEN 1 ELSE -1 END
             AND t.bot_id = ?2 AND t.kind = 'message'
             JOIN messages m ON m.id = t.message_id AND m.role = ?3
             WHERE json_extract(a.data, '$.retryOf') IS NULL
             AND json_extract(a.data, '$.kind') IS NULL
             AND m.text = 'Scheduled task **' || json_extract(a.data, '$.name') || '**'
                 || char(10, 10) || 'Failed: '
                 || coalesce(json_extract(a.data, '$.problem.message'), json_extract(a.data, '$.reason'))
         )",
        params![position, bot.as_bytes(), Role::Assistant as i64],
        |row| row.get(0),
    )?)
}
