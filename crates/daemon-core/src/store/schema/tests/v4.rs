use metheus_protocol::{Problem, ProblemBody};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{MIGRATIONS, OpenError, initialize, pragma};
use crate::store::recovery::{self, EffectScope, GuardState, SettingsShortcut};
use crate::store::{LiveEvent, Role, Store, events, insert_message, timeline};

const SECRET: &str = "fixture-legacy-tool-argument-secret";

fn legacy_tool(
    db: &Connection,
    bot: Uuid,
    id: Uuid,
    settled: bool,
    mut event: Value,
    input: Option<Value>,
) -> (i64, i64) {
    event["id"] = json!(id);
    let position = db
        .query_row(
            "INSERT INTO conversation_timeline (bot_id, kind, item_id, data, settled)
         VALUES (?1, 'tool', ?2, ?3, ?4) RETURNING position",
            params![bot.as_bytes(), id.to_string(), event.to_string(), settled],
            |row| row.get(0),
        )
        .unwrap();
    if let Some(input) = input {
        db.execute(
            "INSERT INTO tool_retry_inputs VALUES (?1, ?2)",
            params![position, input.to_string()],
        )
        .unwrap();
    }
    let frame = json!({"position": position, "settled": settled, "kind":"tool", "tool": event});
    let event = events::append(db, bot, "item", frame.to_string()).unwrap();
    (position, event.id)
}

fn tool_input(name: &str, destination: Value, arguments: Value, mutating: bool) -> Value {
    json!({
        "function": {"name": name, "arguments": arguments},
        "destination": destination,
        "source": null,
        "recall_through": null,
        "may_change_external_state": mutating,
    })
}

#[tokio::test]
async fn migration_recovers_only_narrow_state_and_replays_from_zero() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let mut db = Connection::open(file.path()).unwrap();
    initialize(&mut db, None, &MIGRATIONS[..3]).unwrap();
    let bot = Uuid::from_u128(1);
    db.execute(
        "INSERT INTO bots (id, name) VALUES (?1, 'Watcher')",
        [bot.as_bytes()],
    )
    .unwrap();
    let message = insert_message(&db, bot, Role::Assistant, "A retained message").unwrap();
    let message_position = timeline::insert_message(&db, bot, message, true).unwrap();
    timeline::publish_item(&db, bot, message_position, true).unwrap();
    let device = Uuid::from_u128(2);
    let connection = Uuid::from_u128(3);
    db.execute(
        "INSERT INTO mcp_connections (id, revision, connection_revision, configuration, metadata)
         VALUES (?1, 9, 8, ?2, ?3)",
        params![
            connection.as_bytes(),
            json!({
                "name":"Custom MCP", "description":"", "endpoint":"https://example.com/mcp",
                "account":"account name", "authentication":"none", "permission":"always_allow",
            })
            .to_string(),
            json!({"status":"connected", "tools":[], "retry_scope_start":6}).to_string()
        ],
    )
    .unwrap();
    let task = Uuid::from_u128(4);
    let run = Uuid::from_u128(5);
    let mut invalid = tool_input("write", json!("Daemon"), json!({"content": SECRET}), true);
    invalid["function"]["invalid_arguments"] = Value::Null;
    let cases = [
        (
            false,
            json!({"status":"running","name":"shell"}),
            tool_input(
                "shell",
                json!("Daemon"),
                json!({"command": SECRET, "credentials": [], "cwd": ".", "timeout_secs": null}),
                true,
            ),
        ),
        (
            true,
            json!({"status":"interrupted","name":"desktop_write","retry":{"desktop":true,"outcomeUnknown":true}}),
            tool_input(
                "desktop_write",
                json!({"Desktop":device}),
                json!({"device":"this computer","content": SECRET}),
                true,
            ),
        ),
        (
            false,
            json!({"status":"running","name":"mcp_call"}),
            tool_input(
                "mcp_call",
                json!({"Mcp":{"connection":connection,"connection_revision":7}}),
                json!({"tool":"create_record","arguments":{"token":SECRET}}),
                true,
            ),
        ),
        (
            false,
            json!({"status":"running","name":"http_request"}),
            tool_input(
                "http_request",
                json!("Daemon"),
                json!({"method":"POST","url":"https://example.com/data","credentials":["vault-handle"],"body":SECRET}),
                true,
            ),
        ),
        (false, json!({"status":"running","name":"write"}), invalid),
        (
            false,
            json!({"status":"running","name":"write"}),
            tool_input("write", json!("Daemon"), Value::Null, true),
        ),
        (
            false,
            json!({"status":"running","name":"read"}),
            tool_input("read", json!("Daemon"), json!({"path":"read.txt"}), false),
        ),
        (
            false,
            json!({"status":"running","name":"http_request"}),
            tool_input(
                "http_request",
                json!("Daemon"),
                json!({"method":"GET","url":"https://example.com/data","credentials":["vault-handle"]}),
                true,
            ),
        ),
        (
            true,
            json!({"status":"interrupted","name":"desktop_write","retry":{"desktop":true,"outcomeUnknown":false}}),
            tool_input(
                "desktop_write",
                json!({"Desktop":device}),
                json!({"content":"before consent"}),
                true,
            ),
        ),
        (
            true,
            json!({"status":"failed","name":"write","retry":{"desktop":false,"outcomeUnknown":true}}),
            tool_input(
                "write",
                json!("Daemon"),
                json!({"content":"old failure"}),
                true,
            ),
        ),
        (
            true,
            json!({"status":"interrupted","kind":"precheck","name":"A Precheck"}),
            json!({"task":{"id":task}}),
        ),
        (
            true,
            json!({"status":"interrupted","subagent":true,"name":"An Agent","retry":{"desktop":false,"outcomeUnknown":true}}),
            json!({"spawn":{"title":"An Agent"},"execution":{"task":task,"run":run}}),
        ),
    ];
    for (index, (settled, event, input)) in cases.into_iter().enumerate() {
        legacy_tool(
            &db,
            bot,
            Uuid::from_u128(10 + index as u128),
            settled,
            event,
            Some(input),
        );
    }
    let coded = ProblemBody::new(Problem::ScheduledActionProviderSetupRequired, SECRET.into());
    legacy_tool(
        &db,
        bot,
        Uuid::from_u128(30),
        true,
        json!({"status":"failed","kind":"scheduled_task","name":"Named task","problem":coded}),
        Some(json!({"spawn":{"title":"Named task"},"execution":{"task":task,"run":run}})),
    );
    legacy_tool(
        &db,
        bot,
        Uuid::from_u128(31),
        true,
        json!({"status":"interrupted","kind":"scheduled_task","name":"Legacy task","failedAt":0}),
        None,
    );
    legacy_tool(
        &db,
        bot,
        Uuid::from_u128(32),
        true,
        json!({"status":"interrupted","kind":"scheduled_task"}),
        None,
    );
    let (high_water, _) = legacy_tool(
        &db,
        bot,
        Uuid::from_u128(33),
        true,
        json!({"status":"completed","name":"read"}),
        None,
    );
    db.execute(
        "DELETE FROM conversation_timeline WHERE position = ?1",
        [high_water],
    )
    .unwrap();
    events::append(&db, bot, "tool", r#"{"status":"failed"}"#.to_owned()).unwrap();
    events::append(
        &db,
        bot,
        "device_notification",
        json!({"tool_id":Uuid::from_u128(11)}).to_string(),
    )
    .unwrap();
    let notification = events::append(
        &db,
        bot,
        "device_notification",
        json!({"summary":"Result"}).to_string(),
    )
    .unwrap();
    let last = events::append(&db, bot, "scheduled_tasks", "null".to_owned()).unwrap();

    initialize(&mut db, None, &MIGRATIONS[..4]).unwrap();
    assert_eq!(pragma::<i32>(&db, "user_version"), 4);
    let count: i64 = db
        .query_row("SELECT count(*) FROM external_effect_guards", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(count, 4);
    let keys: String = db
        .query_row(
            "SELECT group_concat(effect_key) FROM external_effect_guards",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!keys.contains(SECRET));
    assert!(!keys.contains("example.com"));
    let desktop = recovery::effect_key(
        &db,
        EffectScope::Desktop { device },
        "desktop_write",
        json!({"device":"alias","content":SECRET}),
    )
    .unwrap();
    let [guard]: [recovery::EffectGuard; 1] = recovery::guards_for(&db, &desktop)
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(guard.id.call, Uuid::from_u128(11));
    assert_eq!(guard.state, GuardState::OutcomeUnknown);
    let shell =
        recovery::effect_key(&db, EffectScope::Daemon, "shell", json!({"command":SECRET})).unwrap();
    let [guard]: [recovery::EffectGuard; 1] = recovery::guards_for(&db, &shell)
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(guard.id.call, Uuid::from_u128(10));
    assert_eq!(guard.state, GuardState::OutcomeUnknown);
    let mcp = recovery::effect_key(
        &db,
        EffectScope::Mcp {
            connection,
            account_revision: 6,
        },
        "create_record",
        json!({"token":SECRET}),
    )
    .unwrap();
    assert_eq!(
        recovery::guards_for(&db, &mcp).unwrap()[0].id.call,
        Uuid::from_u128(12)
    );
    let old_tables: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name = 'tool_retry_inputs'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(old_tables, 0);
    assert!(
        db.execute(
            "INSERT INTO conversation_timeline (bot_id, kind, item_id, data, settled)
         VALUES (?1, 'tool', 'rejected', '{}', 0)",
            [bot.as_bytes()],
        )
        .is_err()
    );
    let next_message = insert_message(&db, bot, Role::Assistant, "A new message").unwrap();
    assert_eq!(
        timeline::insert_message(&db, bot, next_message, true).unwrap(),
        high_water + 1
    );
    initialize(&mut db, None, MIGRATIONS).unwrap();
    let store = Store::recover_on_startup(db, super::KeySource::Unavailable).unwrap();
    let replay = store.events_after(bot, 0).await.unwrap();
    assert_eq!(
        replay.iter().map(|event| event.id).collect::<Vec<_>>(),
        [1, last.id]
    );
    let item: Value = serde_json::from_str(&replay[0].data).unwrap();
    assert_eq!(item["kind"], "message");
    assert_eq!(item["position"], message_position.to_string());
    let [event]: [LiveEvent; 1] = store
        .live_events_after(0)
        .await
        .unwrap()
        .try_into()
        .unwrap_or_else(|_| panic!("expected exactly one surviving live event"));
    let LiveEvent::Notification(event) = event else {
        panic!("expected a notification")
    };
    assert_eq!(event.sequence, notification.id);
    assert_eq!(event.summary.as_deref(), Some("Result"));
    assert_eq!(
        event.destination,
        metheus_protocol::NotificationDestination::Conversation
    );

    let failures = store.scheduled_run_failures(bot).await.unwrap();
    assert_eq!(failures.len(), 3);
    assert_eq!(failures[0].task_name.as_deref(), Some("Legacy task"));
    assert_eq!(failures[0].failed_at, Some(0));
    assert_eq!(failures[1].task_name, None);
    let unnamed = serde_json::to_value(&failures[1]).unwrap();
    assert_eq!(unnamed["taskName"], Value::Null);
    assert_eq!(unnamed["failedAt"], Value::Null);
    assert!(unnamed.get("failedAt").is_some());
    assert_ne!(failures[1].task, failures[1].run);
    assert_eq!((failures[2].task, failures[2].run), (task, run));
    assert_eq!(
        failures[2].settings_shortcut,
        Some(SettingsShortcut::Providers)
    );
    assert!(!failures[2].problem.message.contains(SECRET));
    drop(store);
    let store = Store::open(file.path()).unwrap();
    assert_eq!(store.scheduled_run_failures(bot).await.unwrap(), failures);
    assert!(
        store
            .dismiss_scheduled_run_failure(bot, failures[0].run)
            .await
            .unwrap()
    );
    assert_eq!(
        store.scheduled_run_failures(bot).await.unwrap(),
        failures[1..]
    );
}

#[test]
fn preexisting_v6_failures_recover_missing_timestamps_without_losing_known_dates() {
    let mut db = Connection::open_in_memory().unwrap();
    initialize(&mut db, None, &MIGRATIONS[..6]).unwrap();
    let old_v6 = include_str!("../v6_optional_scheduled_task_names.sql")
        .replace("failed_at INTEGER,", "failed_at INTEGER NOT NULL,");
    db.execute_batch(&old_v6).unwrap();
    db.execute_batch(
        "INSERT INTO bots (id, name) VALUES (x'01', 'Watcher');
         INSERT INTO scheduled_run_failures
             (bot_id, task_id, run_id, problem, failed_at, deleted_one_time_plan)
         VALUES (x'01', x'02', x'03', '{}', 0, 0), (x'01', x'02', x'04', '{}', 123, 0);",
    )
    .unwrap();

    initialize(&mut db, None, MIGRATIONS).unwrap();
    let mut failures = db
        .prepare("SELECT failed_at FROM scheduled_run_failures ORDER BY rowid")
        .unwrap();
    let times = failures
        .query_map([], |row| row.get::<_, Option<i64>>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(times, [None, Some(123)]);
}

#[test]
fn event_purge_failure_rolls_back_the_entire_v4_migration() {
    let mut db = Connection::open_in_memory().unwrap();
    initialize(&mut db, None, &MIGRATIONS[..3]).unwrap();
    let bot = Uuid::from_u128(1);
    db.execute(
        "INSERT INTO bots (id, name) VALUES (?1, 'Watcher')",
        [bot.as_bytes()],
    )
    .unwrap();
    legacy_tool(
        &db,
        bot,
        Uuid::from_u128(2),
        false,
        json!({"status":"running","name":"write"}),
        Some(tool_input(
            "write",
            json!("Daemon"),
            json!({"content":SECRET}),
            true,
        )),
    );
    db.execute_batch(
        "CREATE TRIGGER fail_tool_event_purge BEFORE DELETE ON conversation_events
         BEGIN SELECT RAISE(ABORT, 'injected event purge failure'); END;",
    )
    .unwrap();
    assert!(matches!(
        initialize(&mut db, None, MIGRATIONS),
        Err(OpenError::MigrationFailed { from: 3, to: 4, .. })
    ));
    assert_eq!(pragma::<i32>(&db, "user_version"), 3);
    let table_count: i64 = db.query_row(
        "SELECT count(*) FROM sqlite_schema WHERE name IN ('external_effect_guards', 'recovery_fingerprint_key',
         'completed_effect_receipts', 'scheduled_run_failures')", [], |row| row.get(0),
    ).unwrap();
    assert_eq!(table_count, 0);
    let counts: (i64, i64, i64) = db.query_row(
        "SELECT (SELECT count(*) FROM tool_retry_inputs), (SELECT count(*) FROM conversation_timeline),
                (SELECT count(*) FROM conversation_events)", [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).unwrap();
    assert_eq!(counts, (1, 1, 1));
    db.execute_batch("DROP TRIGGER fail_tool_event_purge")
        .unwrap();
    initialize(&mut db, None, &MIGRATIONS[..4]).unwrap();
    assert_eq!(pragma::<i32>(&db, "user_version"), 4);
}
