mod proxy;

use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::Path,
    http::HeaderMap,
    routing::{get, post},
};
use rig_core::completion::{Accepts, CompletionRequest};
use rig_core::effect::{EffectId, EffectKind};
use rig_core::serve::{Dispatch, Serve};
use rusqlite::params;
use serde_json::json;
use tokio::sync::mpsc;
use uuid::Uuid;

use super::{CachedConnection, RigConnection, model_connection, resolve, validate_save};
use metheus_daemon_core::settings::providers::{Error, Mutation, prepare_save};
use metheus_daemon_core::settings::{AdmittedModel, ModelTokenLimits, Provider, Settings, Update};
use metheus_daemon_core::store::{Admission, History, MessageInput, Store, schema};

static OVERRIDES: Mutex<Vec<CachedConnection>> = Mutex::new(Vec::new());

pub(crate) struct ModelOverride(Weak<AdmittedModel>);

impl Drop for ModelOverride {
    fn drop(&mut self) {
        OVERRIDES
            .lock()
            .unwrap()
            .retain(|entry| !entry.model.ptr_eq(&self.0));
    }
}

pub(super) fn overridden_connection(model: &Weak<AdmittedModel>) -> Option<RigConnection> {
    OVERRIDES
        .lock()
        .unwrap()
        .iter()
        .find(|entry| entry.model.ptr_eq(model))
        .map(|entry| entry.connection.clone())
}

/// Install an Agent-side handler for one Store's selected fixture snapshot.
pub(crate) async fn override_model(
    store: &Store,
    bot: Uuid,
    handler: impl Serve + 'static,
) -> Result<ModelOverride> {
    let input = serde_json::from_value(json!({
        "provider": "openai", "model": "test-reviewer", "apiKey": "fixture-key"
    }))?;
    let update = store.update_settings(input, Default::default()).await?;
    ensure!(
        matches!(update, Update::Saved(_)),
        "fixture model selection was rejected"
    );
    let (_, _, _, model, _) = store.approval_context(bot, None).await?;
    let model = model.context("fixture model was configured")?;
    let identity = Arc::downgrade(model.model());
    let connection = model_connection(
        Provider::OpenAi,
        model.model().id(),
        Accepts::TEXT,
        ModelTokenLimits::default(),
        |_| handler,
    );
    OVERRIDES.lock().unwrap().push(CachedConnection {
        model: identity.clone(),
        connection,
    });
    Ok(ModelOverride(identity))
}

#[tokio::test]
async fn transcription_sends_one_bounded_image_and_no_chat_or_tools() -> anyhow::Result<()> {
    use metheus_daemon_core::store::knowledge::transcription::Vision;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let (send, mut received) = mpsc::unbounded_channel();
    let router = Router::new().route("/responses", post(move |Json(body): Json<serde_json::Value>| async move {
        send.send(body).unwrap();
        Json(json!({"id":"resp_demo","object":"response","created_at":1,"status":"completed","model":"gpt-4.1-mini",
            "output":[{"type":"message","id":"msg_demo","role":"assistant","status":"completed","content":[{"type":"output_text","annotations":[],"text":"{\"title\":\"Ledger\",\"markdown\":\"Balance 12\"}"}]}],
            "usage":{"input_tokens":101,"output_tokens":21,"total_tokens":122}}))
    }));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let file = tempfile::NamedTempFile::new()?;
    let db = schema::open(file.path())?;
    let id = Uuid::new_v4();
    db.execute("INSERT INTO provider_configurations(id,name,base_url,model,api_key) VALUES (?1,'Visual',?2,'gpt-4.1-mini','fixture')",params![id.as_bytes(),endpoint])?;
    db.execute(
        "INSERT INTO current_provider_configuration VALUES (1,?1)",
        [id.as_bytes()],
    )?;
    let snapshot = Settings::load(&db)?.admission_snapshot().unwrap();
    let provider = super::VisualTranscription;
    for model in ["unknown-vision-alias", "gpt-3.5-turbo"] {
        db.execute("UPDATE provider_configurations SET model=?1", [model])?;
        let unsupported = Settings::load(&db)?.admission_snapshot().unwrap();
        assert!(provider.limits(&unsupported).is_err());
    }
    let limit = provider.limits(&snapshot)?;
    let response = provider
        .transcribe(&snapshot, 2, vec![1, 2, 3], limit.output)
        .await;
    server.abort();
    let request = received.try_recv()?;
    assert_eq!(request["max_output_tokens"], 4096);
    assert_eq!(request["input"].as_array().unwrap().len(), 2);
    assert_eq!(request["store"], false);
    assert_eq!(
        request["input"][1]["content"][0]["image_url"],
        "data:image/png;base64,AQID"
    );
    assert!(request.get("tools").is_none());
    assert_eq!(response?.title, "Ledger");
    Ok(())
}

#[tokio::test]
async fn a_whole_completion_preserves_usage_and_the_token_limit_stop() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
    let completion = post(|Json(request): Json<serde_json::Value>| async move {
        assert_ne!(request["stream"], true);
        Json(json!({
            "object": "chat.completion", "id": "chatcmpl-usage", "model": request["model"], "created": 1,
            "choices": [{
                "index": 0, "finish_reason": "length",
                "message": {"role": "assistant", "content": "A short answer"}
            }],
            "usage": {"prompt_tokens": 17, "completion_tokens": 3, "total_tokens": 20}
        }))
    });
    let router = Router::new().route("/v1/chat/completions", completion);
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let connection = super::connect_builtin(
        Provider::OpenAi,
        "gpt-4.1-mini",
        Some(&endpoint),
        &String::from("fixture-key").into(),
        ModelTokenLimits::default(),
    )
    .unwrap();
    let reply = connection
        .handler
        .0
        .handle(
            EffectKind::Completion {
                request: CompletionRequest::new("Hello").into(),
                stream: true,
            },
            Dispatch::new(EffectId::from_raw(1), true),
        )
        .await
        .into_outcome()
        .await
        .unwrap();
    server.abort();
    let rig_core::effect::Answered::Completion(response) = reply else {
        panic!("expected a completion");
    };
    assert_eq!(response.usage.input_tokens, Some(17));
    assert_eq!(response.usage.output_tokens, Some(3));
    assert_eq!(response.usage.total_tokens, Some(20));
    assert_eq!(response.stop(), rig_core::message::StopReason::Length);
}

#[tokio::test]
async fn an_admitted_turn_uses_its_original_key_on_a_cache_miss_after_rotation() {
    const MODEL: &str = "test-rotation";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let (called, mut calls) = mpsc::unbounded_channel();
    let router = Router::new()
        .route("/models", get(|| async {
            Json(json!({"data": [{"id": MODEL, "max_input_tokens": 8192, "max_output_tokens": 1024}]}))
        }))
        .route("/responses", post(move |headers: HeaderMap| async move {
            called.send(headers["authorization"].to_str().unwrap().to_owned()).unwrap();
            axum::http::StatusCode::BAD_REQUEST
        }));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let file = tempfile::NamedTempFile::new().unwrap();
    let configuration = Uuid::new_v4();
    {
        let db = schema::open(file.path()).unwrap();
        db.execute(
            "INSERT INTO provider_configurations (id, name, base_url, model, api_key)
             VALUES (?1, 'Rotation fixture', ?2, ?3, 'fixture-first')",
            params![configuration.as_bytes(), base_url, MODEL],
        )
        .unwrap();
        db.execute(
            "INSERT INTO current_provider_configuration VALUES (1, ?1)",
            [configuration.as_bytes()],
        )
        .unwrap();
    }
    let store = Store::open(file.path()).unwrap();
    let bot = store.create_bot("Rotation Bot".into()).await.unwrap().id;
    let admit = async || {
        store
            .accept_message(
                bot,
                MessageInput::Text {
                    request_id: None,
                    text: "Hello".into(),
                    submissions: vec![],
                },
                None,
                History::Live,
            )
            .await
            .unwrap()
    };
    let before = admit().await;
    let input = serde_json::from_value(json!({
        "name": "Rotation fixture", "model": MODEL, "revision": 0,
        "baseUrl": base_url, "authentication": "apiKey", "apiKey": "fixture-rotated",
    }))
    .unwrap();
    let prepared = store
        .prepare_provider_save(Some(configuration), input)
        .await
        .unwrap();
    let validated = validate_save(prepared).await.unwrap();
    store
        .mutate_provider(Mutation::Save(Box::new(validated)), Default::default())
        .await
        .unwrap();
    let after = admit().await;

    for (id, admission, key, input_limit, output_limit) in [
        (1, after, "Bearer fixture-rotated", Some(8192), Some(1024)),
        (2, before, "Bearer fixture-first", None, None),
    ] {
        let Admission::Accepted { model, .. } = admission else {
            panic!("configured provider accepts the message");
        };
        let connection = resolve(&model).unwrap();
        assert!(Arc::ptr_eq(
            &connection.spec,
            &resolve(&model).unwrap().spec
        ));
        assert_eq!(connection.spec.input_limit(), input_limit);
        assert_eq!(connection.spec.output_limit(), output_limit);
        let reply = tokio::time::timeout(Duration::from_secs(5), async {
            connection
                .handler
                .0
                .handle(
                    EffectKind::Completion {
                        request: CompletionRequest::new("Hello").into(),
                        stream: true,
                    },
                    Dispatch::new(EffectId::from_raw(id), true),
                )
                .await
                .into_outcome()
                .await
        })
        .await
        .unwrap();
        assert!(
            reply.is_err(),
            "the fixture rejects completion after receiving the header"
        );
        assert_eq!(calls.try_recv().unwrap(), key);
    }
    server.abort();
}

fn assert_limits(settings: &Settings, model: &str, limits: ModelTokenLimits) {
    let snapshot = settings.admission_snapshot().expect("active model");
    assert_eq!(snapshot.model().id(), model);
    assert_eq!(snapshot.model().limits, limits);
}

#[tokio::test]
async fn custom_limits_follow_saved_models_across_edits_and_restart() {
    const SAVED_MODEL: &str = "saved-alias";
    const FRESH_MODEL: &str = "new-alias";
    const VLLM_MODEL: &str = "local/vllm-model";
    const KEY: &str = "test-fixture-provider-key";
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let saved_base_url = format!("{base_url}/saved");
    let app = Router::new().route(
        "/{service}/models",
        get(|Path(service): Path<String>, headers: HeaderMap| async move {
            let auth = headers.get("authorization").map(|value| value.to_str().unwrap());
            match service.as_str() {
                "saved" => assert_eq!(auth, Some(format!("Bearer {KEY}").as_str())),
                "fresh" => assert_eq!(auth, None),
                _ => panic!("unexpected fixture provider: {service}"),
            }
            Json(json!({"data": [
                {"id": SAVED_MODEL, "context_window": "invalid", "context_length": 114_688,
                 "max_input_tokens": -5, "max_output_tokens": 0, "max_completion_tokens": 4_096},
                {"id": FRESH_MODEL, "context_window": 196_608, "context_length": 300_000,
                 "max_input_tokens": 131_072, "max_output_tokens": 32_768, "max_completion_tokens": 8_192},
                {"id": VLLM_MODEL, "object": "model", "owned_by": "vllm", "max_model_len": 8_192}
            ]}))
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let file = tempfile::NamedTempFile::new().unwrap();
    let mut db = schema::open(file.path()).unwrap();
    let saved_id = Uuid::new_v4();
    db.execute(
        "INSERT INTO provider_configurations (id, name, base_url, model, api_key)
         VALUES (?1, 'Saved provider', ?2, ?3, ?4)",
        params![saved_id.as_bytes(), saved_base_url, SAVED_MODEL, KEY],
    )
    .unwrap();
    db.execute(
        "INSERT INTO current_provider_configuration VALUES (1, ?1)",
        [saved_id.as_bytes()],
    )
    .unwrap();
    let mut settings = Settings::load(&db).unwrap();
    assert_limits(&settings, SAVED_MODEL, ModelTokenLimits::default());

    let saved_edit = serde_json::from_value(json!({
        "name": "Saved provider", "model": SAVED_MODEL, "baseUrl": saved_base_url,
        "authentication": "apiKey", "revision": 0,
    }))
    .unwrap();
    let edit = prepare_save(&db, Some(saved_id), saved_edit).unwrap();
    let edit = validate_save(edit).await.unwrap();
    settings
        .mutate_provider(
            &mut db,
            Mutation::Save(Box::new(edit)),
            Default::default(),
            0,
        )
        .unwrap();
    let saved_limits = ModelTokenLimits {
        context_window: Some(114_688),
        max_input_tokens: None,
        max_output_tokens: Some(4_096),
    };
    assert_limits(&settings, SAVED_MODEL, saved_limits);

    let fresh = serde_json::from_value(json!({
        "name": "New provider", "model": FRESH_MODEL, "baseUrl": format!("{base_url}/fresh"),
        "authentication": "none", "revision": null,
    }))
    .unwrap();
    let create = prepare_save(&db, None, fresh).unwrap();
    let create = validate_save(create).await.unwrap();
    let saved = settings
        .mutate_provider(
            &mut db,
            Mutation::Save(Box::new(create)),
            Default::default(),
            0,
        )
        .unwrap();
    let saved = serde_json::to_value(saved).unwrap();
    let fresh = saved["configurations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|config| config["model"] == FRESH_MODEL)
        .unwrap();
    let fresh_id = serde_json::from_value(fresh["id"].clone()).unwrap();
    assert_limits(&settings, SAVED_MODEL, saved_limits);
    assert!(matches!(
        settings.mutate_provider(&mut db, Mutation::Activate(fresh_id), Default::default(), 1),
        Err(Error::ConfirmationRequired)
    ));
    settings
        .mutate_provider(&mut db, Mutation::Activate(fresh_id), Default::default(), 0)
        .unwrap();
    let fresh_limits = ModelTokenLimits {
        context_window: Some(196_608),
        max_input_tokens: Some(131_072),
        max_output_tokens: Some(32_768),
    };
    assert_limits(&settings, FRESH_MODEL, fresh_limits);

    drop(settings);
    drop(db);
    let mut db = schema::open(file.path()).unwrap();
    let mut restored = Settings::load(&db).unwrap();
    assert_limits(&restored, FRESH_MODEL, fresh_limits);
    restored
        .mutate_provider(&mut db, Mutation::Activate(saved_id), Default::default(), 0)
        .unwrap();
    assert_limits(&restored, SAVED_MODEL, saved_limits);

    let vllm_edit = serde_json::from_value(json!({
        "name": "vLLM provider", "model": VLLM_MODEL, "baseUrl": format!("{base_url}/fresh"),
        "authentication": "none", "revision": 1,
    }))
    .unwrap();
    let edit = prepare_save(&db, Some(saved_id), vllm_edit).unwrap();
    let edit = validate_save(edit).await.unwrap();
    restored
        .mutate_provider(
            &mut db,
            Mutation::Save(Box::new(edit)),
            Default::default(),
            0,
        )
        .unwrap();
    assert_limits(
        &restored,
        VLLM_MODEL,
        ModelTokenLimits {
            context_window: Some(8_192),
            ..Default::default()
        },
    );
    server.abort();
}
