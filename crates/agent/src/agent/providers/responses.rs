//! Keep native Responses history scoped to the connection that produced it.

use std::sync::Arc;
use std::time::Instant;

use rig_core::completion::{CompletionResponse, UnsupportedOption};
use rig_core::effect::{Answered, EffectKind, HandlerDescriptor};
use rig_core::message::Message;
use rig_core::operation::Completion;
use rig_core::serve::{Dispatch, Reply, Serve, adapters::ModelAdapter};
use uuid::Uuid;

use super::WholeCompletions;

// Remove this wrapper once Rig can key native Responses replay by both connection ID
// and revision. Move the sanitized inference failure logging elsewhere before removal.
pub(super) struct ResponsesHandler {
    model: WholeCompletions<ModelAdapter<Completion>>,
    scope: String,
}

impl ResponsesHandler {
    pub(super) fn new(model: ModelAdapter<Completion>, id: Uuid, revision: i64) -> Self {
        Self {
            model: WholeCompletions::new(model),
            scope: format!("custom/{id}/{revision}"),
        }
    }
}

impl Serve for ResponsesHandler {
    type Family = <ModelAdapter<Completion> as Serve>::Family;

    fn descriptor(&self) -> HandlerDescriptor {
        self.model.descriptor()
    }

    fn check(&self, kind: &EffectKind) -> Vec<UnsupportedOption> {
        self.model.check(kind)
    }

    async fn serve(&self, mut kind: EffectKind, dispatch: Dispatch) -> Reply {
        let same_connection = |message: &Arc<Message>| {
            matches!(message.as_ref(), Message::Assistant(assistant)
                if assistant.origin.as_ref().is_some_and(|origin| origin.provider == self.scope))
        };
        if let EffectKind::Completion { request, .. } = &mut kind
            && let Some(first) = request.chat_history.iter().position(same_connection)
        {
            // Rig compares the wire's provider name, so re-enable native replay only for this revision.
            for message in &mut Arc::make_mut(request).chat_history[first..] {
                if same_connection(message)
                    && let Message::Assistant(assistant) = Arc::make_mut(message)
                    && let Some(origin) = &mut assistant.origin
                {
                    "openai".clone_into(&mut origin.provider);
                }
            }
        }

        let started = Instant::now();
        let mut reply = self.model.serve(kind, dispatch).await;
        match &mut reply {
            Reply::Outcome(Ok(Answered::Completion(response))) => {
                finish(response, &self.scope, started)
            }
            Reply::Outcome(Err(error)) => log_failure(error.http_status, started),
            _ => {}
        }
        reply
    }
}

fn finish(response: &mut Arc<CompletionResponse>, scope: &str, started: Instant) {
    if response.error.is_some() {
        log_failure(None, started);
    }
    scope.clone_into(&mut Arc::make_mut(response).origin.provider);
}

fn log_failure(upstream_status: Option<u16>, started: Instant) {
    let code = match upstream_status {
        Some(401 | 403) => "provider_authentication_failed",
        Some(429) => "provider_rate_limited",
        _ => "provider_inference_failed",
    };
    tracing::warn!(
        duration_ms = started.elapsed().as_millis() as u64,
        ?upstream_status,
        code,
        "Provider inference failed"
    );
}
