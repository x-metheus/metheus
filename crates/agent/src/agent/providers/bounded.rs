//! A stateless, single-attempt Rig completion, separate from chat history.
use super::*;
use anyhow::{Context, ensure};
use rig_core::{
    completion::CompletionRequest,
    effect::{Answered, EffectId},
    message::StopReason,
};
use rig_harness::rig_memory::summary_text;
use std::sync::atomic::{AtomicBool, Ordering};

pub(in crate::agent) async fn bounded_text(
    snapshot: &ModelAdmissionSnapshot,
    instruction: &str,
    input: &str,
    output: u32,
) -> anyhow::Result<String> {
    let request = CompletionRequest::new(input.to_owned()).preamble(instruction);
    let reply = complete(
        snapshot,
        request,
        output,
        Input::Text {
            bytes: instruction.len() + input.len(),
        },
    )
    .await?;
    Ok(summary_text(&reply, "bounded completion")?)
}

pub(super) enum Input {
    Text { bytes: usize },
    Page,
}

pub(super) async fn complete(
    snapshot: &ModelAdmissionSnapshot,
    request: CompletionRequest,
    output: u32,
    input: Input,
) -> anyhow::Result<Arc<rig_core::completion::CompletionResponse>> {
    let http = SingleAttempt::new(output)?;
    let model = snapshot.model();
    let connection = match &model.transport {
        ModelTransport::Builtin {
            provider,
            endpoint,
            key,
        } => builtin_with_http(
            *provider,
            model.id(),
            endpoint.as_deref(),
            key,
            model.limits,
            http_client::DynHttpClient::new(http),
        )?,
        ModelTransport::Responses {
            target,
            configuration,
            revision,
        } => responses_with_http(
            client(target, http),
            model.id(),
            *configuration,
            *revision,
            model.limits,
        ),
    };
    if let Input::Text { bytes } = input {
        // Conservative byte bound for byte-level tokenizers, with space for
        // the two role envelopes and assistant prefix. Unknown aliases fail closed.
        const FRAMING: u32 = 128;
        let spec = &connection.spec;
        let input = u32::try_from(bytes)?
            .checked_add(FRAMING)
            .context("input overflow")?;
        ensure!(
            output > 0 && spec.output_limit().is_none_or(|max| output <= max),
            "invalid output limit"
        );
        ensure!(
            input <= spec.input_limit().context("no model input bound")?
                && spec
                    .context_window
                    .is_none_or(|window| input <= window.saturating_sub(output)),
            "model context exceeded"
        );
    }
    let mut request = request.max_tokens(u64::from(output));
    if matches!(model.transport, ModelTransport::Responses { .. }) {
        request = request.additional_params(serde_json::json!({"store":false}));
    }
    let kind = EffectKind::Completion {
        request: request.into(),
        stream: true,
    };
    let reply = connection
        .handler
        .0
        .handle(kind, Dispatch::new(EffectId::from_raw(1), true))
        .await
        .into_outcome()
        .await?;
    let Answered::Completion(reply) = reply else {
        anyhow::bail!("unexpected completion response")
    };
    ensure!(
        matches!(reply.stop(), StopReason::Stop) && reply.error.is_none(),
        "incomplete completion"
    );
    Ok(reply)
}

/// Verify the final wire request. Some dialects omit an unsupported token
/// ceiling. Never follow a redirect or resend an uncertain POST.
#[derive(Clone)]
struct SingleAttempt {
    client: ReqwestClient,
    sent: Arc<AtomicBool>,
    output: u32,
}

impl SingleAttempt {
    fn new(output: u32) -> anyhow::Result<Self> {
        let client = network::public_service_client(network::Redirects::None, |builder| {
            builder
                .connect_timeout(DISCOVERY_TIMEOUT)
                .retry(reqwest::retry::never())
        })?;
        Ok(Self {
            client: ReqwestClient::from(client),
            sent: Arc::default(),
            output,
        })
    }
}

fn unbounded() -> http_client::Error {
    http_client::Error::permanent(std::io::Error::other(
        "unbounded or repeated completion request",
    ))
}

impl HttpClientExt for SingleAttempt {
    fn send(
        &self,
        _: Request<Bytes>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody>>> + Send + 'static {
        std::future::ready(Err(unbounded()))
    }
    fn send_multipart(
        &self,
        _: Request<MultipartForm>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody>>> + Send + 'static {
        std::future::ready(Err(unbounded()))
    }
    async fn send_streaming(
        &self,
        request: Request<Bytes>,
    ) -> http_client::Result<StreamingResponse> {
        let body: Value = serde_json::from_slice(request.body()).map_err(|_| unbounded())?;
        if request.method() != Method::POST
            || self.sent.swap(true, Ordering::AcqRel)
            || !["max_tokens", "max_completion_tokens", "max_output_tokens"]
                .iter()
                .any(|key| body[*key] == self.output)
        {
            return Err(unbounded());
        }
        self.client.send_streaming(request).await
    }
}
