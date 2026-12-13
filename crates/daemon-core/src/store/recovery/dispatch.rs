//! Dispatch admission and settlement for mutating external effects.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::sync::Mutex;

use chrono::Utc;
use metheus_protocol::target_device::Operation;
use rusqlite::{Connection, Transaction, params};
use serde_json::Value;
use tokio::runtime::Handle;
use uuid::Uuid;

use super::{EffectKey, EffectReceipt, EffectScope, GuardId, GuardState, ReceiptOwner, Store};
use crate::approvals::{Check, credentials::HTTP_REQUEST};
use crate::credential_attachments::Attachment;
use crate::host_tools::{EDIT, SHELL, WRITE, WorkspaceEdit, WorkspaceShell, WorkspaceWrite};

pub enum DispatchError {
    InvalidArguments,
    AlreadyRunning,
    OutcomeUnknown,
    CardTargetUnavailable,
    Stale,
    Storage(anyhow::Error),
}

impl fmt::Debug for DispatchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidArguments => "InvalidArguments",
            Self::AlreadyRunning => "AlreadyRunning",
            Self::OutcomeUnknown => "OutcomeUnknown",
            Self::CardTargetUnavailable => "CardTargetUnavailable",
            Self::Stale => "Stale",
            Self::Storage(_) => "Storage(..)",
        })
    }
}

impl fmt::Display for DispatchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidArguments => "Invalid desktop edit. Supply nonempty matches and replacements that change the text.",
            Self::AlreadyRunning => "An identical operation is already running. Wait for it to settle.",
            Self::OutcomeUnknown => "The operation may already have taken effect. Verify external state or consult the user in chat. Invoking the same operation again requires fresh manual approval.",
            Self::CardTargetUnavailable => "The selected Bot Card target or operation is no longer available as shown. Do not retry. Check the current record, explain what changed and ask for a fresh decision if applicable.",
            Self::Stale => "The operation's approval or credential binding changed before dispatch. Review the Credential Vault in Desktop Settings or make a fresh Credential Request if needed.",
            Self::Storage(_) => "The Agent Daemon could not verify external effect recovery state.",
        })
    }
}

impl std::error::Error for DispatchError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(cause) => Some(cause.as_ref()),
            _ => None,
        }
    }
}

impl DispatchError {
    pub fn storage(cause: anyhow::Error) -> Self {
        crate::logging::failure(
            "effect_storage_unavailable",
            "Could not access external effect recovery state",
            &cause,
        );
        Self::Storage(cause)
    }

    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidArguments => "invalid_arguments",
            Self::AlreadyRunning => "already_running",
            Self::OutcomeUnknown => "outcome_unknown",
            Self::CardTargetUnavailable => "card_target_unavailable",
            Self::Stale => "effect_approval_stale",
            Self::Storage(_) => "effect_storage_unavailable",
        }
    }
}

/// Tracks reported unknown outcomes and cancellations waiting for durable recovery.
#[derive(Default)]
pub(crate) struct EffectRecovery {
    reported: Mutex<HashSet<(Uuid, GuardId)>>,
    abandoned: Mutex<HashSet<GuardId>>,
}

impl EffectRecovery {
    fn persist_abandoned(&self, db: &mut Connection) -> anyhow::Result<()> {
        let ids: Vec<_> = self
            .abandoned
            .lock()
            .expect("effect recovery lock poisoned")
            .iter()
            .copied()
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        let tx = db.transaction()?;
        for &id in &ids {
            super::mark_guard_unknown(&tx, id)?;
        }
        tx.commit()?;
        let mut abandoned = self
            .abandoned
            .lock()
            .expect("effect recovery lock poisoned");
        for id in ids {
            abandoned.remove(&id);
        }
        Ok(())
    }
}

/// Validated HTTP template before expanding any credential fields. The parsed
/// destination scopes the binding, while the supplied URL stays exact.
pub struct HttpMutation<'a> {
    pub method: &'a reqwest::Method,
    pub destination: &'a url::Url,
    pub url: &'a str,
    pub headers: &'a BTreeMap<String, String>,
    pub query: &'a BTreeMap<String, String>,
    pub body: Option<&'a str>,
    pub credentials: &'a [String],
}

impl Store {
    pub async fn prepare_http_mutation(
        &self,
        bot: Uuid,
        owner: Option<ReceiptOwner>,
        request: HttpMutation<'_>,
    ) -> Result<EffectPermit, DispatchError> {
        let arguments = serde_json::json!({
            "method": request.method.as_str(), "url": request.url,
            "headers": request.headers, "query": request.query,
            "body": request.body, "credentials": request.credentials,
        });
        let destination = request.destination.clone();
        let credentials = request.credentials.to_vec();
        self.prepare_effect_with(bot, owner, move |db| {
            let handles = credentials.iter().map(String::as_str).collect::<Vec<_>>();
            let scope = super::http_scope(db, &destination, &handles)?;
            super::effect_key(db, scope, HTTP_REQUEST, arguments)
        })
        .await
    }

    /// File numbers follow the supplied order, even when fields share a handle.
    pub async fn prepare_workspace_shell(
        &self,
        bot: Uuid,
        owner: Option<ReceiptOwner>,
        shell: &WorkspaceShell,
        credentials: &[Attachment],
    ) -> Result<EffectPermit, DispatchError> {
        let shell = shell.args();
        let arguments = serde_json::json!({
            "command": shell.command, "cwd": shell.cwd,
            "timeout_secs": shell.timeout_secs, "credentials": credentials,
        });
        self.prepare_effect_with(bot, owner, move |db| {
            super::effect_key(db, EffectScope::Daemon, SHELL, arguments)
        })
        .await
    }

    /// Preserve the exact file contents, including line endings.
    pub async fn prepare_workspace_write(
        &self,
        bot: Uuid,
        owner: Option<ReceiptOwner>,
        write: &WorkspaceWrite,
    ) -> Result<EffectPermit, DispatchError> {
        let write = write.args();
        let arguments = serde_json::json!({"path": write.path, "content": write.content});
        self.prepare_effect_with(bot, owner, move |db| {
            super::effect_key(db, EffectScope::Daemon, WRITE, arguments)
        })
        .await
    }

    /// Fingerprint the ordered replacements the Agent Workspace will execute.
    pub async fn prepare_workspace_edit(
        &self,
        bot: Uuid,
        owner: Option<ReceiptOwner>,
        edit: &WorkspaceEdit,
    ) -> Result<EffectPermit, DispatchError> {
        let edit = edit.args();
        let replacements = edit
            .edits
            .iter()
            .map(|replacement| {
                (
                    &replacement.old_text,
                    &replacement.new_text,
                    replacement.replace_all,
                )
            })
            .collect::<Vec<_>>();
        let arguments = serde_json::to_value((&edit.path, replacements))
            .map_err(|error| DispatchError::storage(error.into()))?;
        self.prepare_effect_with(bot, owner, move |db| {
            super::effect_key(db, EffectScope::Daemon, EDIT, arguments)
        })
        .await
    }

    /// Bind a possible browser submission to the shared site and account. A
    /// fresh observation or handback changes every handle, even if the form
    /// and its effects are unchanged. Never use those handles as retry keys.
    pub async fn prepare_browser_effect(
        &self,
        bot: Uuid,
        owner: Option<ReceiptOwner>,
        action: &crate::bot_computer::browser::Action,
    ) -> Result<Option<EffectPermit>, DispatchError> {
        use crate::bot_computer::browser::Action;
        let operation = match action {
            Action::WebPages | Action::WebRead(_) => return Ok(None),
            Action::WebOpen { .. } => "bot_computer_browser_open",
            Action::WebClick { .. } => "bot_computer_browser_click",
            Action::WebDownload { .. } => "bot_computer_browser_download",
            Action::WebFill { .. } => "bot_computer_browser_fill",
            Action::WebUpload { .. } => "bot_computer_browser_upload",
        };
        let mut arguments =
            serde_json::to_value(action).map_err(|error| DispatchError::storage(error.into()))?;
        if let Some(fields) = arguments.as_object_mut() {
            fields.remove("page");
            fields.remove("element");
            fields.remove("identity_path");
        }
        self.prepare_effect_with(bot, owner, move |db| {
            super::effect_key(db, EffectScope::BotComputer, operation, arguments)
        })
        .await
        .map(Some)
    }

    /// Native element handles change on every inspection. Scope the effect to
    /// this Bot's screen and retain the exact text for an append.
    pub async fn prepare_application_effect(
        &self,
        bot: Uuid,
        owner: Option<ReceiptOwner>,
        action: &crate::bot_computer::ApplicationAction,
    ) -> Result<Option<EffectPermit>, DispatchError> {
        use crate::bot_computer::ApplicationAction;
        // Only the executor can validate the whole handle. Its prefix binds
        // app, role and label without volatile window or element IDs. Older
        // executors lack this distinction, so group their matching inputs.
        let target = |element: &str| element.split_once('.').map(|(key, _)| key.to_owned());
        let (operation, arguments) = match action {
            ApplicationAction::Controls | ApplicationAction::Screenshot => return Ok(None),
            ApplicationAction::Click { element } => (
                "bot_computer_click",
                serde_json::json!({"bot": bot, "target": target(element)}),
            ),
            ApplicationAction::TypeText { element, text } => (
                "bot_computer_type_text",
                serde_json::json!({"bot": bot, "target": target(element), "text": text}),
            ),
        };
        self.prepare_effect_with(bot, owner, move |db| {
            super::effect_key(db, EffectScope::BotComputer, operation, arguments)
        })
        .await
        .map(Some)
    }

    /// Shared-account effects survive a screen revision or a change of Bot.
    pub async fn prepare_computer_effect(
        &self,
        bot: Uuid,
        owner: Option<ReceiptOwner>,
        work: &crate::bot_computer::work::Work,
    ) -> Result<Option<EffectPermit>, DispatchError> {
        use crate::bot_computer::work::Work;
        let operation = match work {
            Work::Read(_) | Work::Attach(_) => return Ok(None),
            Work::Write(_) => "bot_computer_write",
            Work::Edit(_) => "bot_computer_edit",
            Work::Shell(_)
            | Work::Install { .. }
            | Work::Serve { .. }
            | Work::Wsgi { .. }
            | Work::Unserve { .. } => "bot_computer_shell",
        };
        let arguments =
            serde_json::to_value(work).map_err(|error| DispatchError::storage(error.into()))?;
        self.prepare_effect_with(bot, owner, move |db| {
            super::effect_key(db, EffectScope::BotComputer, operation, arguments)
        })
        .await
        .map(Some)
    }

    /// Use the resolved device and the decoded native request. Credential files
    /// are delivered separately but their ordered bindings belong to this call.
    pub async fn prepare_desktop_effect(
        &self,
        bot: Uuid,
        owner: Option<ReceiptOwner>,
        device: Uuid,
        operation: &Operation,
        credentials: &[Attachment],
    ) -> Result<Option<EffectPermit>, DispatchError> {
        let (name, arguments) = match operation {
            Operation::Read(_) => return Ok(None),
            Operation::Edit(args) => {
                // Validate text exactly as the native executor will, without applying
                // the daemon's filesystem policy to a path on another device.
                metheus_local_tools::EditArgs {
                    path: args.path.clone().into(),
                    edits: args
                        .edits
                        .iter()
                        .map(|edit| metheus_local_tools::Replacement {
                            old_text: edit.old_text.clone(),
                            new_text: edit.new_text.clone(),
                            replace_all: edit.replace_all,
                        })
                        .collect(),
                }
                .validate_replacements()
                .map_err(|_| DispatchError::InvalidArguments)?;
                ("desktop_edit", serde_json::json!(args))
            }
            Operation::Write(args) => ("desktop_write", serde_json::json!(args)),
            Operation::Shell(args) => {
                let mut arguments = serde_json::json!(args);
                if !credentials.is_empty() {
                    arguments["credentials"] = serde_json::json!(credentials);
                }
                ("desktop_shell", arguments)
            }
        };
        self.prepare_effect(
            bot,
            owner,
            EffectScope::Desktop { device },
            name.into(),
            arguments,
        )
        .await
        .map(Some)
    }

    pub(crate) async fn prepare_effect(
        &self,
        bot: Uuid,
        owner: Option<ReceiptOwner>,
        scope: EffectScope,
        operation: String,
        arguments: Value,
    ) -> Result<EffectPermit, DispatchError> {
        self.prepare_effect_with(bot, owner, move |db| {
            anyhow::ensure!(
                matches!(scope, EffectScope::Mcp { .. } | EffectScope::Desktop { .. }),
                "Daemon-host and HTTP operations require typed preparation"
            );
            super::effect_key(db, scope, &operation, arguments)
        })
        .await
    }

    pub(super) async fn prepare_effect_with(
        &self,
        bot: Uuid,
        owner: Option<ReceiptOwner>,
        key: impl FnOnce(&Connection) -> anyhow::Result<EffectKey> + Send + 'static,
    ) -> Result<EffectPermit, DispatchError> {
        let store = self.clone();
        self.with_connection(move |db| {
            store.effect_recovery.persist_abandoned(db)?;
            let effect = key(db)?;
            let guards = super::guards_for(db, &effect)?;
            if guards
                .iter()
                .any(|guard| guard.state == GuardState::InFlight)
            {
                return Ok(Err(DispatchError::AlreadyRunning));
            }
            let unknown: Vec<_> = guards.into_iter().map(|guard| guard.id).collect();
            if !unknown.is_empty() {
                let mut reported = store
                    .effect_recovery
                    .reported
                    .lock()
                    .expect("effect recovery lock poisoned");
                let mut first = false;
                for &id in &unknown {
                    first |= reported.insert((bot, id));
                }
                if first {
                    return Ok(Err(DispatchError::OutcomeUnknown));
                }
            }
            let completed = match owner {
                Some(owner) => super::completed_effect_needs_confirmation(db, bot, owner, &effect)?,
                None => false,
            };
            let tracked_turn = match owner {
                Some(ReceiptOwner::Turn(turn)) => match work_active(db, turn)? {
                    Some(true)
                        if !crate::store::card_responses::work_is_current(db, bot, turn)? =>
                    {
                        return Ok(Err(DispatchError::CardTargetUnavailable));
                    }
                    Some(true) => Some(turn),
                    Some(false) => return Ok(Err(DispatchError::Stale)),
                    None => None,
                },
                _ => None,
            };
            Ok(Ok(EffectPermit {
                bot,
                owner,
                effect,
                unknown,
                completed,
                tracked_turn,
            }))
        })
        .await
        .map_err(DispatchError::storage)?
    }
}

fn work_active(db: &Connection, turn: Uuid) -> rusqlite::Result<Option<bool>> {
    db.query_row(
        "SELECT max(status IN ('running', 'waiting')) FROM conversation_work WHERE turn_id = ?1",
        [turn.as_bytes()],
        |row| row.get(0),
    )
}

/// An effect inspected before approval. Only the dispatch transaction can consume its snapshot.
#[derive(Debug)]
pub struct EffectPermit {
    bot: Uuid,
    owner: Option<ReceiptOwner>,
    effect: EffectKey,
    unknown: Vec<GuardId>,
    completed: bool,
    tracked_turn: Option<Uuid>,
}

impl EffectPermit {
    pub fn requires_confirmation(&self) -> bool {
        !self.unknown.is_empty() || self.completed
    }

    /// Check and reserve inside the caller's transaction, after authorization succeeds.
    pub(crate) fn reserve_in(
        &self,
        tx: &Transaction<'_>,
        call: Uuid,
    ) -> anyhow::Result<Result<(), DispatchError>> {
        if let Some(turn) = self.tracked_turn {
            if work_active(tx, turn)? != Some(true) {
                return Ok(Err(DispatchError::Stale));
            }
            if !crate::store::card_responses::work_is_current(tx, self.bot, turn)? {
                return Ok(Err(DispatchError::CardTargetUnavailable));
            }
        }
        if let Some(ReceiptOwner::ScheduledRun(run)) = self.owner
            && !super::super::scheduled_tasks::run_is_active(tx, self.bot, run)?
        {
            return Ok(Err(DispatchError::Stale));
        }
        if let Some(owner) = self.owner
            && !self.completed
            && super::completed_effect_needs_confirmation(tx, self.bot, owner, &self.effect)?
        {
            return Ok(Err(DispatchError::OutcomeUnknown));
        }
        let id = GuardId {
            bot: self.bot,
            call,
        };
        if super::reserve_guard(tx, id, &self.effect, &self.unknown)? {
            if let Some(ReceiptOwner::Turn(turn)) = self.owner {
                tx.execute(
                    "UPDATE external_effect_guards SET receipt_turn_id = ?3 WHERE bot_id = ?1 AND call_id = ?2",
                    params![id.bot.as_bytes(), id.call.as_bytes(), turn.as_bytes()],
                )?;
            }
            return Ok(Ok(()));
        }
        let guards = super::guards_for(tx, &self.effect)?;
        Ok(Err(
            if guards
                .iter()
                .any(|guard| guard.state == GuardState::InFlight)
            {
                DispatchError::AlreadyRunning
            } else if guards.is_empty() {
                DispatchError::Stale
            } else {
                DispatchError::OutcomeUnknown
            },
        ))
    }

    /// Arm cancellation recovery immediately after the dispatch transaction commits.
    pub(crate) fn committed(self, store: Store, call: Uuid, runtime: Handle) -> Reservation {
        let replaced_unknown = !self.unknown.is_empty();
        if replaced_unknown {
            store
                .effect_recovery
                .reported
                .lock()
                .expect("effect recovery lock poisoned")
                .retain(|(_, id)| !self.unknown.contains(id));
        }
        Reservation {
            id: Some(GuardId {
                bot: self.bot,
                call,
            }),
            replaced_unknown,
            tracked_turn: self.tracked_turn.is_some(),
            owner: self.owner,
            effect: self.effect,
            store,
            runtime,
        }
    }

    pub async fn reserve_approved(
        self,
        store: &Store,
        revision: Option<i64>,
        check: Check,
    ) -> Result<Reservation, DispatchError> {
        if !check
            .filesystem_is_current()
            .await
            .map_err(DispatchError::storage)?
        {
            return Err(DispatchError::Stale);
        }
        self.reserve(store, move |tx| {
            Ok(super::super::approvals::stale_reason(tx, revision, &check, true)?.is_none())
        })
        .await
    }

    pub async fn reserve(
        self,
        store: &Store,
        check: impl FnOnce(&Transaction<'_>) -> anyhow::Result<bool> + Send + 'static,
    ) -> Result<Reservation, DispatchError> {
        let runtime = Handle::current();
        let recovery = store.clone();
        let call = Uuid::new_v4();
        store
            .with_connection(move |db| {
                let tx = db.transaction()?;
                if !check(&tx)? {
                    return Ok(Err(DispatchError::Stale));
                }
                if let Err(error) = self.reserve_in(&tx, call)? {
                    return Ok(Err(error));
                }
                tx.commit()?;
                // Construct the guard here so cancellation while waiting for SQLite also drops it.
                Ok(Ok(self.committed(recovery, call, runtime)))
            })
            .await
            .map_err(DispatchError::storage)?
    }
}

#[derive(Clone, Copy)]
pub enum Settlement {
    Completed,
    Rejected,
    Unknown,
}

/// Owns a committed reservation until a trusted execution result settles it.
pub struct Reservation {
    id: Option<GuardId>,
    replaced_unknown: bool,
    tracked_turn: bool,
    owner: Option<ReceiptOwner>,
    effect: EffectKey,
    store: Store,
    runtime: Handle,
}

impl Reservation {
    pub async fn settle(mut self, settlement: Settlement) -> Result<(), DispatchError> {
        let id = self.id.expect("reservation is live until settled");
        let owner = self.owner;
        let tracked_turn = self.tracked_turn;
        let effect = self.effect.clone();
        // A rejected repeat cannot establish what happened during the original attempt.
        let settlement = match settlement {
            Settlement::Rejected if self.replaced_unknown => Settlement::Unknown,
            settlement => settlement,
        };
        let result = self.store.with_connection(move |db| {
            let tx = db.transaction()?;
            match settlement {
                Settlement::Unknown => {
                    super::mark_guard_unknown(&tx, id)?;
                }
                Settlement::Completed | Settlement::Rejected => {
                    if let (Settlement::Completed, Some(owner)) = (settlement, owner) {
                        let current = match owner {
                            ReceiptOwner::Turn(original) => {
                                let turn = tx.query_row(
                                    "SELECT receipt_turn_id FROM external_effect_guards WHERE bot_id = ?1 AND call_id = ?2",
                                    params![id.bot.as_bytes(), id.call.as_bytes()],
                                    |row| row.get::<_, Option<[u8; 16]>>(0),
                                )?.map_or(original, Uuid::from_bytes);
                                // A late effect must follow a handoff without recreating a
                                // receipt after the last message has settled.
                                (!tracked_turn || crate::store::work::needs_receipts(&tx, turn)?)
                                    .then_some(ReceiptOwner::Turn(turn))
                            }
                            // An Action can settle late after its Run has already ended.
                            ReceiptOwner::ScheduledRun(run) => {
                                super::super::scheduled_tasks::run_is_active(&tx, id.bot, run)?.then_some(owner)
                            }
                        };
                        if let Some(current) = current {
                            let receipt = EffectReceipt {
                                effect,
                                completed_at: Utc::now().timestamp_millis(),
                            };
                            super::record_effect_receipt(&tx, id.bot, current, &receipt)?;
                            if current != owner {
                                super::require_confirmation(&tx, id.bot, current, &receipt.effect)?;
                            }
                        }
                    }
                    super::clear_guard(&tx, id)?;
                }
            }
            tx.commit()?;
            Ok(())
        })
        .await;
        if let Err(cause) = result {
            crate::logging::failure(
                "effect_storage_unavailable",
                "Could not settle an external effect",
                &cause,
            );
            // A failed receipt write rolls back guard removal. The next dispatch or restart
            // can persist the unknown outcome if storage remains unavailable during Drop.
            return Err(DispatchError::OutcomeUnknown);
        }
        self.id = None;
        Ok(())
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let Some(id) = self.id.take() else {
            return;
        };
        let recovery = self.store.effect_recovery.clone();
        recovery
            .abandoned
            .lock()
            .expect("effect recovery lock poisoned")
            .insert(id);
        let store = self.store.clone();
        self.runtime.spawn(async move {
            if store.with_connection(move |db| recovery.persist_abandoned(db)).await.is_err() {
                tracing::warn!(bot = %id.bot, call = %id.call, "Could not mark external effect outcome unknown");
            }
        });
    }
}
