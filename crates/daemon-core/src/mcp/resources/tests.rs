use super::*;
use crate::mcp::{Configuration, Permission};
use crate::store::scheduled_tasks::{Arguments, Report, Run, Stage};
use crate::store::{History, Store};

const URI: &str = "release://project/version";
const ENDPOINT: &str = "https://example.test/mcp";

struct Task {
    _file: tempfile::NamedTempFile,
    store: Store,
    authorization: Authorization,
    registration: Registration,
    live: Arc<()>,
}

impl Task {
    async fn new(precheck: Option<Value>) -> Self {
        let file = tempfile::NamedTempFile::new().unwrap();
        let store = Store::open(file.path()).unwrap();
        let bot = store.create_bot("Release Bot".to_owned()).await.unwrap().id;
        let authorization = save_connection(&store, None, ENDPOINT, "first-token").await;
        let input = json!({
            "action": "create", "name": "Check releases", "instructions": "Summarize the release.",
            "trigger": {"kind": "mcp_resource", "connection": authorization.connection(), "uri": URI,
                "scope_revision": authorization.scope_revision()},
            "precheck": precheck, "reportingMode": "new_findings"
        });
        let mut args: Arguments = serde_json::from_value(input).unwrap();
        let (unverified, _) = store
            .manage_scheduled(bot, args.clone(), None)
            .await
            .unwrap();
        assert!(
            unverified["error"].is_string(),
            "model input alone cannot authorize selection"
        );
        args.resource_authorization = Some(authorization.clone());
        let (created, _) = store.manage_scheduled(bot, args, None).await.unwrap();
        assert_eq!(created["plan"]["trigger"]["uri"], URI);
        let registration = store.scheduled_plans(Some(bot)).await.unwrap()[0]
            .registration()
            .unwrap();
        Self {
            _file: file,
            store,
            authorization,
            registration,
            live: Arc::new(()),
        }
    }

    fn event(&self, authorization: &Authorization, registration: &Registration) -> Event {
        route_update(
            std::slice::from_ref(registration),
            authorization,
            Arc::downgrade(&self.live),
            URI,
        )
        .pop()
        .expect("the fixture must match the selected connection, scope and URI")
    }

    async fn admit(&self, event: Event) -> Option<Run> {
        self.store
            .start_scheduled_event(event, History::Live)
            .await
            .unwrap()
    }
}

async fn save_connection(
    store: &Store,
    id: Option<Uuid>,
    endpoint: &str,
    token: &str,
) -> Authorization {
    let credential = SecretValue::from(token.to_owned());
    let config = Configuration {
        name: "Release provider".to_owned(),
        description: String::new(),
        endpoint: endpoint.to_owned(),
        account: None,
        identity: None,
        official_app: None,
        authentication: Authentication::Bearer,
        permission: Permission::AutomaticReview,
    };
    let (entry, _) = store
        .save_mcp(id, config, Some(credential.clone()))
        .await
        .unwrap()
        .unwrap();
    Authorization {
        binding: entry.binding,
        revision: entry.revision,
        scope_revision: entry.retry_scope_start(),
        token: Some(credential),
    }
}

#[tokio::test]
async fn routes_updates_only_to_the_subscribed_connection_scope_and_uri() {
    let task = Task::new(None).await;
    let variant = |connection, scope_revision, uri: &str| Registration {
        task: Uuid::new_v4(),
        trigger: EventTrigger::McpResource {
            connection,
            uri: uri.to_owned(),
            scope_revision: Some(scope_revision),
        },
        ..task.registration.clone()
    };
    let connection = task.authorization.connection();
    let scope = task.authorization.scope_revision();
    let matching = variant(connection, scope, URI);
    let registrations = [
        task.registration.clone(),
        variant(Uuid::new_v4(), scope, URI),
        variant(connection, scope + 1, URI),
        variant(connection, scope, "release://other/version"),
        matching.clone(),
    ];
    let events = route_update(
        &registrations,
        &task.authorization,
        Arc::downgrade(&task.live),
        URI,
    );
    assert_eq!(
        events
            .iter()
            .map(|event| &event.registration)
            .collect::<Vec<_>>(),
        [&task.registration, &matching]
    );
}

#[tokio::test]
async fn overlapping_updates_start_one_follow_up_in_the_original_conversation() {
    let task = Task::new(Some(json!({"kind": "file_sha256", "path": "release.txt"}))).await;
    let occurrence = || task.event(&task.authorization, &task.registration);
    let (first, second) = tokio::join!(task.admit(occurrence()), task.admit(occurrence()));
    assert_ne!(first.is_some(), second.is_some());
    let run = first.or(second).unwrap();
    assert_eq!(run.bot, task.registration.bot);
    assert!(matches!(run.stage, Stage::Precheck(_)));
    let action = task
        .store
        .complete_precheck(run.id, Ok("a".repeat(64)), History::Live)
        .await
        .unwrap()
        .unwrap()
        .action
        .unwrap();
    assert_eq!(action.id, run.id);
    assert!(task.admit(occurrence()).await.is_none());
    let report = Report::findings(
        r#"{"findings":[{"key":"release:v2","text":"Version 2 is out."}]}"#.into(),
    )
    .unwrap();
    let finished = task
        .store
        .finish_scheduled(run.id, report, None)
        .await
        .unwrap()
        .unwrap();
    assert!(finished.published.is_some());
    let next = finished.release.run.unwrap();
    assert_ne!(next.id, run.id);
    assert_eq!(next.bot, task.registration.bot);
    assert!(matches!(next.stage, Stage::Precheck(_)));
    let unchanged = task
        .store
        .complete_precheck(next.id, Ok("a".repeat(64)), History::Live)
        .await
        .unwrap()
        .unwrap();
    assert!(unchanged.action.is_none());
    assert!(unchanged.release.run.is_none());
    assert_eq!(
        task.store
            .conversation(task.registration.bot)
            .await
            .unwrap()
            .unwrap()
            .messages
            .len(),
        1
    );

    task.store
        .toggle_scheduled(task.registration.bot, task.registration.task, false)
        .await
        .unwrap();
    assert!(task.admit(occurrence()).await.is_none());
    task.store
        .toggle_scheduled(task.registration.bot, task.registration.task, true)
        .await
        .unwrap();
    assert!(
        task.admit(occurrence()).await.is_none(),
        "enablement creates a fresh registration"
    );
    let reenabled = task
        .store
        .scheduled_plans(Some(task.registration.bot))
        .await
        .unwrap()[0]
        .registration()
        .unwrap();
    assert!(
        task.admit(task.event(&task.authorization, &reenabled))
            .await
            .is_some()
    );
    task.store
        .delete_scheduled(task.registration.bot, task.registration.task)
        .await
        .unwrap();
    assert!(
        task.admit(task.event(&task.authorization, &reenabled))
            .await
            .is_none()
    );
}

#[tokio::test]
async fn interrupted_resource_runs_recheck_the_original_grant_after_trigger_edits() {
    use Permission::{AutomaticReview, Blocked};
    for (edit, permission, endpoint) in [
        (false, Blocked, ENDPOINT),
        (true, Blocked, ENDPOINT),
        (true, AutomaticReview, "https://other.example.test/mcp"),
        (true, AutomaticReview, ENDPOINT),
    ] {
        let task = Task::new(None).await;
        let occurrence = || task.event(&task.authorization, &task.registration);
        let run = task.admit(occurrence()).await.unwrap();
        assert!(task.admit(occurrence()).await.is_none());
        if edit {
            let args = serde_json::from_value(json!({
                "action": "edit", "id": task.registration.task,
                "trigger": {"kind": "file_change", "path": "release.txt"}
            }))
            .unwrap();
            let (result, _) = task
                .store
                .manage_scheduled(run.bot, args, None)
                .await
                .unwrap();
            assert_eq!(result["plan"]["trigger"]["kind"], "file_change", "{result}");
        }
        let connection = task.authorization.connection();
        let (entry, _) = task.store.mcp_snapshot(connection).await.unwrap().unwrap();
        let mut config = entry.configuration;
        config.permission = permission;
        config.endpoint = endpoint.into();
        task.store
            .save_mcp(
                Some(connection),
                config,
                Some(SecretValue::from("rotated-token".to_owned())),
            )
            .await
            .unwrap()
            .unwrap();
        let Task {
            _file: file, store, ..
        } = task;
        drop(store);
        let store = Store::open(file.path()).unwrap();
        let reruns = store.recover_scheduled().await.unwrap();
        if permission == Blocked || endpoint != ENDPOINT {
            assert!(
                reruns.is_empty(),
                "revoked MCP update resumed after trigger edit={edit}"
            );
        } else {
            assert_eq!(reruns.len(), 1);
            assert!(reruns[0].task.instructions.contains(URI));
            assert!(!reruns[0].task.instructions.contains("rotated-token"));
        }
    }
}

#[tokio::test]
async fn blocked_reads_reject_current_resource_authorization_and_updates() {
    let task = Task::new(None).await;
    let connection = task.authorization.connection();
    let (entry, credential) = task.store.mcp_snapshot(connection).await.unwrap().unwrap();
    let mut configuration = entry.configuration;
    configuration.permission = Permission::Blocked;
    let (blocked, _) = task
        .store
        .save_mcp(Some(connection), configuration, None)
        .await
        .unwrap()
        .unwrap();
    let authorization = Authorization {
        revision: blocked.revision,
        ..task.authorization.clone()
    };
    assert!(!authorization.matches(&blocked, credential));
    assert!(
        task.admit(task.event(&authorization, &task.registration))
            .await
            .is_none()
    );
}

#[tokio::test]
async fn admission_rejects_closed_streams_and_stale_or_revoked_authorization() {
    let task = Task::new(None).await;
    let connection = task.authorization.connection();
    let stale_stream = route_update(
        std::slice::from_ref(&task.registration),
        &task.authorization,
        Weak::new(),
        URI,
    )
    .pop()
    .unwrap();
    assert!(task.admit(stale_stream).await.is_none());

    let replacement = save_connection(&task.store, Some(connection), ENDPOINT, "replacement").await;
    assert_eq!(
        replacement.scope_revision(),
        task.authorization.scope_revision()
    );
    assert!(
        !task
            .store
            .reject_mcp_resource_token(task.authorization.clone())
            .await
            .unwrap()
    );
    assert!(
        task.admit(task.event(&task.authorization, &task.registration))
            .await
            .is_none()
    );
    let run = task
        .admit(task.event(&replacement, &task.registration))
        .await
        .unwrap();
    assert!(matches!(run.stage, Stage::Action(_)));
    assert!(run.task.instructions.contains(&format!(
        r#"{{"kind":"mcp_resource","connection":"{connection}","uri":"{URI}"}}"#
    )));
    assert!(!run.task.instructions.contains("replacement"));
    task.store
        .stop_scheduled_run(run.bot, run.id)
        .await
        .unwrap();

    assert!(
        task.store
            .reject_mcp_resource_token(replacement.clone())
            .await
            .unwrap()
    );
    assert!(
        task.admit(task.event(&replacement, &task.registration))
            .await
            .is_none()
    );
    let repaired = save_connection(&task.store, Some(connection), ENDPOINT, "reconnected").await;
    let new_endpoint = save_connection(
        &task.store,
        Some(connection),
        "https://other.example.test/mcp",
        "other",
    )
    .await;
    assert_ne!(new_endpoint.scope_revision(), repaired.scope_revision());
    assert!(
        task.admit(task.event(&repaired, &task.registration))
            .await
            .is_none()
    );
    assert!(
        route_update(
            std::slice::from_ref(&task.registration),
            &new_endpoint,
            Arc::downgrade(&task.live),
            URI
        )
        .is_empty()
    );
    task.store.delete_mcp(connection, None).await.unwrap();
    assert!(
        !task
            .store
            .mcp_resource_authorized(new_endpoint)
            .await
            .unwrap()
    );
}
