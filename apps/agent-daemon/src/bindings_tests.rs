use std::{borrow::Cow, collections::HashSet, env, fs, path::Path};

use metheus_protocol::conversation::{ChatWait, RootBlockerKind, RootBlockingRequest};
use serde_json::json;
use specta::{Format, FormatError, Type, Types, datatype::DataType};
use specta_typescript::{Number, Typescript};
use specta_util::Remapper;
use uuid::Uuid;

use crate::attachments::Metadata;
use crate::store::timeline::{
    CardOutcome, CardState, CardStatus, Content, ConversationSnapshot, ConversationTimelinePage,
    Item, Work,
};
use crate::store::{
    Bot, Message, ReplyFragment, Role,
    events::{ActivityStatus, ActivityStatusUpdate, ReplySegment},
    notifications::Notification,
    recovery::ScheduledRunFailure,
};

const SHARED_TYPES: &[&str] = &[
    "NotificationDestination",
    "Problem",
    "ProblemBody",
    "ProblemKind",
    "ShellProblem",
];

// The frontend receives response JSON, so keep only the serialization phase.
struct DaemonResponses;

impl Format for DaemonResponses {
    fn map_types(&self, types: &Types) -> Result<Cow<'_, Types>, FormatError> {
        let mut types = specta_serde::PhasesFormat.map_types(types)?.into_owned();
        let split: HashSet<_> = types
            .into_unsorted_iter()
            .filter_map(|ty| ty.name.strip_suffix("_Serialize").map(str::to_owned))
            .collect();
        let number = <Number as Type>::definition(&mut Types::default());
        let json_numbers = Remapper::new()
            .rule(i64::definition(&mut Types::default()), number.clone())
            .rule(usize::definition(&mut Types::default()), number.clone())
            .rule(u64::definition(&mut Types::default()), number);
        types.iter_mut(|ty| {
            if let Some(name) = ty.name.strip_suffix("_Serialize") {
                ty.name = name.to_owned().into();
            } else if ty.name.ends_with("_Deserialize") || split.contains(ty.name.as_ref()) {
                ty.ty = None;
            }
            // A named type without a body still resolves references in the exporter.
            if ty.module_path == "metheus_protocol" && SHARED_TYPES.contains(&ty.name.as_ref()) {
                ty.ty = None;
            }
            if (ty.name == "Value" && ty.module_path == "serde_json") || ty.name == "ChatWait" {
                // JSON.parse reads card numbers, message IDs, counts and Unix ms as numbers.
                ty.ty = ty.ty.take().map(|dt| json_numbers.remap_dt(dt));
            }
        });
        Ok(Cow::Owned(types))
    }

    fn map_type(&self, _: &Types, datatype: &DataType) -> Result<Cow<'_, DataType>, FormatError> {
        Ok(Cow::Owned(datatype.clone()))
    }
}

const UPDATE_COMMAND: &str =
    "UPDATE_DAEMON_API=1 cargo test --locked -p metheus-agent-daemon daemon_api";

#[test]
fn daemon_api_matches_the_checked_in_typescript() {
    let types = crate::api::register_response_types(Types::default())
        .register::<ConversationSnapshot>()
        .register::<metheus_protocol::collaboration::CollaborationDecision>()
        .register::<crate::store::ConversationPreview>()
        .register::<crate::store::MessageSearchPage>()
        .register::<ConversationTimelinePage>()
        .register::<crate::store::Receipt>()
        .register::<metheus_daemon_instance::ManagedProcess>()
        .register::<ScheduledRunFailure>()
        .register::<crate::store::scheduled_tasks::ScheduledTasksList>()
        .register::<crate::approvals::Settings>()
        .register::<crate::mcp::AppDetail>()
        .register::<crate::mcp::AuthorizationStart>()
        .register::<crate::mcp::AuthorizationStatus>()
        .register::<crate::settings::SettingsStatus>()
        .register::<crate::settings::providers::Status>()
        .register::<crate::store::vault::Credential>()
        .register::<crate::updates::Status>()
        .register::<Notification>()
        .register::<metheus_protocol::conversation::AttachmentWarning>()
        .register::<ActivityStatusUpdate>()
        .register::<ReplySegment>();
    let exported = Typescript::default()
        .header(format!("// Regenerate with {UPDATE_COMMAND}"))
        .with_raw("import type { NotificationDestination, ProblemBody } from \"./bindings.ts\";")
        .export(&types, DaemonResponses)
        .expect("export Agent Daemon wire types");
    let generated: String = exported
        .lines()
        .map(|line| format!("{}\n", line.trim_end()))
        .collect();
    assert!(generated.contains("chatWait?: ChatWait | null"));
    assert_snapshot("src/lib/generated/daemonApi.ts", &generated);
}

#[test]
fn daemon_api_snapshot_json_matches_the_generated_shape() -> anyhow::Result<()> {
    use metheus_protocol::{
        MIN_CLIENT_PROTOCOL_VERSION, MIN_DAEMON_PROTOCOL_VERSION, PROTOCOL_VERSION,
    };
    assert_eq!(
        (
            PROTOCOL_VERSION,
            MIN_CLIENT_PROTOCOL_VERSION,
            MIN_DAEMON_PROTOCOL_VERSION
        ),
        (22, 22, 22)
    );
    let bot = Uuid::from_u128(1);
    let card = Uuid::from_u128(2);
    let work = Work {
        message_id: 4,
        status: "queued".into(),
        reason: None,
        problem: None,
    };
    let snapshot = ConversationSnapshot {
        bot: Bot {
            id: bot,
            name: "Fixture".into(),
            duties: None,
            avatar: None,
            allow_autonomous_task_creation: false,
            pinned: false,
            space: None,
        },
        page: ConversationTimelinePage {
            items: vec![
                Item {
                    position: i64::MAX - 2,
                    settled: false,
                    content: Content::Message {
                        message: Message {
                            id: 4,
                            role: Role::Assistant,
                            text: "One question".into(),
                            source_links: Vec::new(),
                            citations: vec![metheus_protocol::library::LibraryCitation {
                                after_utf16: 12,
                                bot_id: bot,
                                document_id: Uuid::from_u128(9),
                                document_revision: 2,
                                title: "notes.txt".into(),
                                locator: metheus_protocol::library::LibraryLocator {
                                    chunk_index: Some(0),
                                    section_path: Some("Tone".into()),
                                    ..Default::default()
                                },
                            }],
                            attachments: vec![Metadata {
                                id: Uuid::from_u128(3),
                                name: "notes.txt".into(),
                                media_type: "text/plain".into(),
                                available: true,
                            }],
                            cards: vec![serde_json::from_value(json!({
                                "kind": "question", "id": card, "blocking": true, "question": {
                                    "id": "tone", "prompt": "Which tone?", "kind": "single",
                                    "options": [{ "id": "formal", "label": "Formal" }],
                                }
                            }))?],
                            card_response: None,
                        },
                        work: Some(work.clone()),
                        card_states: vec![CardState {
                            card_id: card,
                            group_id: None,
                            item_key: None,
                            repeat_request_id: None,
                            work: None,
                            outcome: CardOutcome::Status(CardStatus::Pending),
                        }],
                    },
                },
                Item {
                    position: i64::MAX - 1,
                    settled: false,
                    content: Content::CredentialRequest {
                        credential_request: serde_json::from_value(json!({
                            "id": Uuid::from_u128(5), "bot": bot, "status": "pending",
                            "kind": "custom", "persistence": "vault", "label": "Account",
                            "reason": "Sign in", "suggestedName": "Account credential",
                            "allowedHosts": ["example.com"], "fields": [{
                                "name": "token", "label": "Token", "secret": true,
                            }],
                        }))?,
                    },
                },
            ],
            has_earlier: true,
        },
        unsettled: Vec::new(),
        work: vec![work],
        provisional: vec![ReplyFragment {
            turn_id: Uuid::from_u128(6),
            segment: 2,
            text: "Draft reply".into(),
        }],
        activity_status: Some(ActivityStatus {
            turn_id: Uuid::from_u128(6),
            text: "Reviewing the draft".into(),
            kind: Some(metheus_protocol::conversation::ActivityKind::Reading),
            app: None,
        }),
        activity_step: None,
        chat_wait: Some(ChatWait {
            oldest_message_id: 4,
            latest_message_id: 4,
            message_count: 1,
            pending_since_ms: 1_730_000_000_000,
            root_turn_id: Some(Uuid::from_u128(6)),
            root_blockers: vec![RootBlockingRequest {
                kind: RootBlockerKind::CredentialRequest,
                request_id: Uuid::from_u128(5),
            }],
        }),
        native_desktop_consent_pending: false,
        cursor: i64::MAX.to_string(),
    };
    // `bun run typecheck` checks the JSON literal against the generated response type.
    let json = serde_json::to_string_pretty(&snapshot)?;
    let fixture = format!(
        "// Regenerate with {UPDATE_COMMAND}\n\
         import type {{ ConversationSnapshot }} from \"../../src/lib/generated/daemonApi.ts\";\n\n\
         export const conversationSnapshot = {json} satisfies ConversationSnapshot;\n"
    );
    assert_snapshot("tests/helpers/conversation-snapshot-wire.ts", &fixture);
    Ok(())
}

fn assert_snapshot(relative_path: &str, generated: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../metheus")
        .join(relative_path);
    if env::var("UPDATE_DAEMON_API").as_deref() == Ok("1") {
        fs::write(&path, generated).expect("write Agent Daemon binding snapshot");
    }
    let checked_in = fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "could not read {}: {error}. Run {UPDATE_COMMAND}",
            path.display()
        )
    });
    assert_eq!(
        checked_in.replace("\r\n", "\n"),
        generated,
        "{} is stale. Run {UPDATE_COMMAND}",
        path.display(),
    );
}
