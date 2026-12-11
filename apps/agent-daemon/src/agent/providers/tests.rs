use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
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
use crate::settings::providers::Mutation;
use crate::settings::{AdmittedModel, ModelTokenLimits, Provider, Update};
use crate::store::{Admission, History, MessageInput, Store, schema};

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
