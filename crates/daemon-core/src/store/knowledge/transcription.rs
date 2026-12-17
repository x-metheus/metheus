//! On-demand transcription. Both entry points must pass through a fresh human
//! decision. No approval or network work is restored on restart.

mod ledger;

use super::{BotLibrary, Document, assets};
use crate::{
    activity_problems,
    approvals::{self, Check, Event, Status},
    attachments::{decode_static_image, image_format},
    settings::{ModelAdmissionSnapshot, ModelTransport},
};
use anyhow::{Context, Result, ensure};
use metheus_protocol::{
    Problem,
    library::{TranscriptionPlan, TranscriptionRequest, TranscriptionStatus},
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::{Semaphore, watch};
use uuid::Uuid;

/// Bump when the transcription instructions or expected response change.
const PROMPT_VERSION: u32 = 1;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transcript {
    pub title: String,
    pub markdown: String,
}

#[derive(Clone, Copy)]
pub struct VisionLimits {
    /// Conservative hard upper bound including the image and instructions.
    pub input: u32,
    pub output: u32,
}

/// A single bounded completion. Implementations must not retry or follow redirects.
pub trait Vision: Sync {
    fn limits(&self, model: &ModelAdmissionSnapshot) -> Result<VisionLimits>;
    fn transcribe(
        &self,
        model: &ModelAdmissionSnapshot,
        page: u32,
        png: Vec<u8>,
        output: u32,
    ) -> impl Future<Output = Result<Transcript>> + Send;
}

struct Active {
    bot: Uuid,
    document: Uuid,
    cancel: watch::Sender<bool>,
}

pub(in crate::store) struct Requests {
    active: Mutex<HashMap<Uuid, Active>>,
    slot: Semaphore,
    page_limit: u32,
    token_limit: u32,
}

impl Requests {
    pub(in crate::store) fn from_env() -> Result<Self> {
        fn limit(key: &str, default: u32) -> Result<u32> {
            match std::env::var(key) {
                Err(std::env::VarError::NotPresent) => Ok(default),
                value => value?.parse().with_context(|| format!("invalid {key}")),
            }
        }
        let page_limit = limit("METHEUS_VLM_DOCUMENT_PAGES", 100)?;
        let token_limit = limit(
            "METHEUS_VLM_DOCUMENT_TOKENS",
            page_limit.saturating_mul(1_100_000),
        )?;
        Ok(Self::with_limits(page_limit, token_limit))
    }

    pub(super) fn with_limits(page_limit: u32, token_limit: u32) -> Self {
        Self {
            active: Mutex::default(),
            slot: Semaphore::new(1),
            page_limit,
            token_limit,
        }
    }
}

struct Registration<'a>(&'a Requests, Uuid);
impl Drop for Registration<'_> {
    fn drop(&mut self) {
        if let Some(active) = self.0.active.lock().unwrap().remove(&self.1) {
            active.cancel.send_replace(true);
        }
    }
}

struct Proposal {
    plan: TranscriptionPlan,
    snapshot: ModelAdmissionSnapshot,
    model_key: String,
    limits: VisionLimits,
    approval_revision: i64,
    bot_name: String,
    doc: Document,
    attempts: HashMap<u32, Uuid>,
}

impl Proposal {
    fn event(&self, id: Uuid) -> Event {
        let p = &self.plan;
        let operation = format!(
            "Send {} page image(s) {:?} off this host to {} / {} for visual transcription. Maximum {} input + output tokens. Selected {:?} of {}. Previously attempted pages {:?} may be charged again. File {:?}, document {} revision {}, Bot {}.",
            p.send_pages.len(),
            p.send_pages,
            p.provider,
            p.model,
            p.max_tokens,
            p.selected_pages,
            p.total_pages,
            p.retry_pages,
            p.filename,
            p.document_id,
            p.document_revision,
            p.bot_id
        );
        Event {
            id,
            bot: p.bot_id,
            bot_name: self.bot_name.clone(),
            target: p.provider.clone().into(),
            tool: "library_transcribe".into(),
            operation,
            display: Some(approvals::ApprovalDisplay::LibraryTranscription {
                plan: Box::new(p.clone()),
            }),
            status: Status::Pending,
            reason: activity_problems::problem(
                Problem::ApprovalRequestUnverified,
                "Visual transcription requires separate approval.",
            )
            .into(),
            resolution: None,
            credential_detail: None,
            outcome_unknown: None,
        }
    }

    async fn image(&self, library: &BotLibrary, page: u32) -> Result<Vec<u8>> {
        if self.doc.media_type.as_deref() == Some("application/pdf") {
            return library
                .render_pdf_page(self.doc.id, self.doc.document_revision, page)
                .await?
                .context("page unavailable");
        }
        let format = self
            .doc
            .media_type
            .as_deref()
            .and_then(image_format)
            .context("expected image")?;
        let bytes = library.private_bytes(&self.doc).await?;
        tokio::task::spawn_blocking(move || {
            let image = decode_static_image(format, &bytes, assets::IMAGE_DIMENSION)
                .context("invalid image")?;
            let mut png = std::io::Cursor::new(Vec::new());
            image
                .thumbnail(2048, 2048)
                .write_to(&mut png, image::ImageFormat::Png)?;
            Ok(png.into_inner())
        })
        .await?
    }
}

impl BotLibrary {
    pub async fn transcription_status(&self, document: Uuid) -> Result<TranscriptionStatus> {
        let mut status = self.published_pages(document).await?;
        status.active_requests = self
            .store
            .library_vision
            .active
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, a)| a.bot == self.bot && a.document == document)
            .map(|(&id, _)| id)
            .collect();
        Ok(status)
    }

    pub async fn cancel_transcription(&self, document: Uuid, request: Uuid) -> Result<bool> {
        self.store.watch_library_deletion(self.bot).await?;
        let active = self.store.library_vision.active.lock().unwrap();
        let Some(run) = active
            .get(&request)
            .filter(|a| a.bot == self.bot && a.document == document)
        else {
            return Ok(false);
        };
        run.cancel.send_replace(true);
        Ok(true)
    }

    pub async fn transcription_plan(
        &self,
        document: Uuid,
        request: TranscriptionRequest,
        provider: &impl Vision,
    ) -> Result<TranscriptionPlan> {
        Ok(self.propose(document, request, provider).await?.plan)
    }

    async fn propose(
        &self,
        document: Uuid,
        request: TranscriptionRequest,
        provider: &impl Vision,
    ) -> Result<Proposal> {
        let (approval_revision, _, bot_name, model, _) =
            self.store.approval_context(self.bot, None).await?;
        let snapshot = model.context("no active provider")?;
        let limits = provider.limits(&snapshot)?;
        ensure!(limits.input > 0 && limits.output > 0, "unbounded model");
        let model = snapshot.model();
        let (name, endpoint, identity) = match &model.transport {
            ModelTransport::Builtin {
                provider, endpoint, ..
            } => (
                provider.name(),
                endpoint.as_deref(),
                provider.name().to_owned(),
            ),
            ModelTransport::Responses {
                configuration,
                target,
                ..
            } => (
                "Responses",
                Some(target.base_url()),
                configuration.to_string(),
            ),
        };
        let provider = match endpoint {
            Some(url) => format!(
                "{name} ({})",
                url::Url::parse(url)?.origin().ascii_serialization()
            ),
            None => name.to_owned(),
        };
        // Do not copy a configured URL (possibly containing private path or
        // query information) into the Knowledge database.
        let endpoint_id =
            endpoint.map(|s| ring::digest::digest(&ring::digest::SHA256, s.as_bytes()));
        let model_key = serde_json::to_string(&(
            identity,
            endpoint_id.as_ref().map(AsRef::as_ref),
            model.id(),
        ))?;
        let plan = TranscriptionPlan {
            bot_id: self.bot,
            document_id: document,
            document_revision: request.document_revision,
            filename: String::new(),
            provider,
            model: model.id().to_owned(),
            total_pages: 0,
            selected_pages: vec![],
            send_pages: vec![],
            retry_pages: vec![],
            cached_pages: vec![],
            max_tokens: 0,
            document_page_limit: self.store.library_vision.page_limit,
            remaining_tokens: self.store.library_vision.token_limit,
        };
        let (doc, attempts, mut plan) = self.coverage(plan, &model_key, request.selection).await?;
        plan.max_tokens = limits
            .input
            .checked_add(limits.output)
            .and_then(|page| page.checked_mul(plan.send_pages.len() as u32))
            .context("token ceiling overflow")?;
        ensure!(
            plan.max_tokens <= request.max_tokens.unwrap_or(u32::MAX)
                && plan.max_tokens <= plan.remaining_tokens,
            "token limit exceeded"
        );
        Ok(Proposal {
            plan,
            snapshot,
            model_key,
            limits,
            approval_revision,
            bot_name,
            doc,
            attempts,
        })
    }

    /// Waits for a single manual decision. Dropping this future cancels the
    /// approval or provider request. Reconnect through `transcription_status`.
    pub async fn request_transcription(
        &self,
        document: Uuid,
        request: TranscriptionRequest,
        provider: &impl Vision,
    ) -> Result<TranscriptionStatus> {
        let mut deletion = self.store.watch_library_deletion(self.bot).await?;
        let mut proposal = self.propose(document, request, provider).await?;
        let requests = &self.store.library_vision;
        let id = Uuid::new_v4();
        let (cancel, mut cancelled) = watch::channel(false);
        requests.active.lock().unwrap().insert(
            id,
            Active {
                bot: self.bot,
                document,
                cancel,
            },
        );
        let registration = Registration(requests, id);
        let stop = cancelled.clone();
        let work = async {
            ensure!(
                approvals::ask(
                    &self.store,
                    proposal.event(id),
                    Some(proposal.approval_revision),
                    Check::bot_exists(self.bot)
                )
                .await?,
                "approval denied or expired"
            );
            let mut budget = proposal.plan.max_tokens;
            let pages = proposal.plan.selected_pages.clone();
            for batch in pages.chunks(5) {
                let _slot = requests.slot.acquire().await?;
                for &page in batch {
                    let image = if proposal.plan.send_pages.contains(&page) {
                        Some(proposal.image(self, page).await?)
                    } else {
                        None
                    };
                    let (attempt, cached) = proposal.reserve(self, page, id, budget).await?;
                    let result = match cached {
                        Some(result) => result,
                        None => {
                            ensure!(!*stop.borrow(), "transcription cancelled");
                            budget -= proposal.limits.input + proposal.limits.output;
                            let image = image.context("approved cache entry unavailable")?;
                            tokio::time::timeout(
                                Duration::from_secs(120),
                                provider.transcribe(
                                    &proposal.snapshot,
                                    page,
                                    image,
                                    proposal.limits.output,
                                ),
                            )
                            .await??
                        }
                    };
                    proposal.publish(self, page, id, attempt, result).await?;
                }
            }
            anyhow::Ok(())
        };
        tokio::select! {
            biased;
            _ = deletion.changed() => anyhow::bail!("Bot removed"),
            _ = cancelled.changed() => anyhow::bail!("transcription cancelled"),
            result = work => result?,
        }
        drop(registration);
        self.transcription_status(document).await
    }
}
