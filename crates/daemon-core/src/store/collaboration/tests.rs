use super::*;
use crate::conversation_writer::{self, ConversationWriter};
use crate::recall::Recall;
use crate::runtime_port::{RuntimeCommand, test_support::NoPlanning};
use crate::store::{Admission, History, MessageInput, work::UserMessageSource};
use tokio::sync::mpsc;

struct Session {
    store: Store,
    writer: ConversationWriter,
    runtime: mpsc::UnboundedReceiver<RuntimeCommand>,
    task: tokio::task::JoinHandle<()>,
}

impl Session {
    async fn open(path: &std::path::Path) -> Result<Self> {
        let store = Store::open(path)?;
        if store.foreground_model()?.is_none() {
            store
                .update_settings(
                    serde_json::from_value(serde_json::json!({
                        "provider":"openai", "model":"gpt-4o", "apiKey":"test-key"
                    }))?,
                    Default::default(),
                )
                .await?;
        }
        let (writer, commands) = conversation_writer::channel();
        let (submit, runtime) = mpsc::unbounded_channel();
        let recall = Recall::start(&tokio::runtime::Handle::current(), None, store.clone());
        let task = tokio::spawn(conversation_writer::run(
            store.clone(),
            std::sync::Arc::new(submit),
            NoPlanning,
            commands,
            recall,
            Default::default(),
        ));
        Ok(Self {
            store,
            writer,
            runtime,
            task,
        })
    }

    async fn interrupt(self) {
        self.task.abort();
        assert!(self.task.await.unwrap_err().is_cancelled());
    }

    async fn close(self) {
        self.writer.drain();
        self.task.await.unwrap();
    }

    async fn origin(&self, sender: Uuid, recipient: Uuid) -> Result<Submission> {
        let input = MessageInput::Text {
            request_id: Some(Uuid::new_v4()),
            text: "Ask the other Bot about the vote".into(),
            submissions: vec![],
        };
        let Admission::Accepted { message_id, .. } = self
            .store
            .accept_message(sender, input, None, History::Live)
            .await?
        else {
            anyhow::bail!("chat refused")
        };
        let turn = Uuid::new_v4();
        self.store
            .start_work(
                sender,
                turn,
                vec![UserMessageSource {
                    bot: sender,
                    message_id,
                }],
                vec![],
            )
            .await?;
        Ok(Submission {
            turn,
            action: message_id,
            recipient,
            task: "Summarize the voting changes".into(),
            output: Output::Summary,
            source: None,
            budget: Budget::default(),
            intake: Intake::Proposal,
        })
    }

    async fn apply(&self, command: Command) -> Result<Request, Rejection> {
        self.writer.collaborate(command).await.unwrap()
    }
}

#[tokio::test]
async fn collaboration_navigation_resolves_only_sent_requests_between_live_participants()
-> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    let store = &session.store;
    let sender = store.create_bot("Same".into()).await?.id;
    let recipient = store.create_bot("Same".into()).await?.id;
    let other = store.create_bot("Other".into()).await?.id;
    let input = session.origin(sender, recipient).await?;
    let proposal = session.apply(Command::Submit(input)).await.unwrap();
    for bot in [sender, recipient] {
        assert!(
            store
                .collaboration_destination(bot, proposal.id)
                .await?
                .is_none()
        );
    }
    let sent = session.apply(approve(&proposal)).await.unwrap();
    for (bot, expected) in [(sender, recipient), (recipient, sender)] {
        let link = store
            .collaboration_destination(bot, sent.id)
            .await?
            .unwrap();
        assert_eq!(
            (link.id, link.bot_id, link.message_id),
            (sent.id, expected, None)
        );
    }
    assert!(
        store
            .collaboration_destination(other, sent.id)
            .await?
            .is_none()
    );
    assert!(
        store
            .collaboration_destination(sender, Uuid::new_v4())
            .await?
            .is_none()
    );
    session.close().await;
    Ok(())
}

async fn pair_desktop(store: &Store, name: &str) -> Result<Uuid> {
    use ring::digest::{SHA256, digest};
    let code = digest(&SHA256, name.as_bytes());
    let token = digest(&SHA256, Uuid::new_v4().as_bytes());
    store.issue_pairing_code(code, name.into(), 1, 10).await?;
    Ok(store
        .exchange_pairing_code(code, token, None, 2)
        .await?
        .unwrap()
        .id)
}

#[tokio::test]
async fn paired_decisions_update_the_same_cards_across_desktops_and_group_cancellation()
-> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    let store = &session.store;
    let sender = store.create_bot("Writer".into()).await?.id;
    let first = store.create_bot("Reader".into()).await?.id;
    let second = store.create_bot("Reader".into()).await?.id;
    let local = pair_desktop(store, "Local").await?;
    let remote = pair_desktop(store, "Remote").await?;
    let input = session.origin(sender, first).await?;
    let pending = session.apply(Command::Submit(input.clone())).await.unwrap();
    let sibling = session
        .apply(Command::Submit(Submission {
            recipient: second,
            ..input
        }))
        .await
        .unwrap();
    let act = async |device, bot, version, action| {
        session
            .writer
            .collaboration_action(device, bot, pending.id, version, action)
            .await
            .unwrap()
    };
    assert!(act(local, second, 1, Action::Approve).await.is_err());
    assert!(act(local, sender, 2, Action::Approve).await.is_err());
    assert!(store.collaboration_queue().await?.is_empty());
    let sent = act(local, sender, 1, Action::Approve).await.unwrap();
    assert!(act(remote, sender, 1, Action::Decline).await.is_err());
    assert!(act(remote, sender, 1, Action::CancelGroup).await.is_err());
    assert_eq!(store.collaboration_queue().await?.len(), 1);
    store.revoke_device(local, 3).await?;
    assert!(
        act(local, sender, sent.version, Action::Cancel)
            .await
            .is_err()
    );
    act(remote, sender, sent.version, Action::CancelGroup)
        .await
        .unwrap();
    assert!(store.collaboration_queue().await?.is_empty());
    let snapshot = store.conversation_snapshot(sender).await?.unwrap();
    let items = serde_json::to_value(snapshot.page.items)?;
    for id in [sent.id, sibling.id] {
        let item = items
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["collaboration"]["id"] == id.to_string())
            .unwrap();
        assert_eq!(item["settled"], true);
        assert_eq!(item["collaboration"]["progress"]["reason"], "cancelled");
    }
    assert_eq!(native_item(store, first).await?["settled"], true);
    assert!(
        store
            .conversation_snapshot(second)
            .await?
            .unwrap()
            .page
            .items
            .is_empty()
    );
    session.close().await;
    Ok(())
}

async fn native_item(store: &Store, bot: Uuid) -> Result<serde_json::Value> {
    let snapshot = store.conversation_snapshot(bot).await?.unwrap();
    let items = serde_json::to_value(snapshot.page.items)?;
    let cards = items
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["kind"] == "collaboration")
        .collect::<Vec<_>>();
    assert_eq!(cards.len(), 1);
    Ok(cards[0].clone())
}

#[tokio::test]
async fn native_collaboration_replays_in_place_only_after_dispatch_to_the_recipient() -> Result<()>
{
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    let store = &session.store;
    let sender = store.create_bot("Same".into()).await?.id;
    let recipient = store.create_bot("Same".into()).await?.id;
    let input = session.origin(sender, recipient).await?;
    let proposal = session.apply(Command::Submit(input.clone())).await.unwrap();
    let item = native_item(store, sender).await?;
    let card = &item["collaboration"];
    assert_eq!(card["version"], 1);
    assert_eq!(card["sender"], sender.to_string());
    assert_eq!(card["recipient"], recipient.to_string());
    assert_eq!(card["direction"], "outgoing");
    assert_eq!(card["task"], input.task);
    assert_eq!(card["output"], "summary");
    assert_eq!(card["progress"]["status"], "awaiting_approval");
    assert_eq!(
        card["budget"]["answer"],
        serde_json::json!({"calls":1,"outputTokens":1536})
    );
    assert!(card.get("model").is_none());
    assert!(!item.as_object().unwrap().contains_key("message"));
    assert!(
        store
            .conversation_snapshot(recipient)
            .await?
            .unwrap()
            .page
            .items
            .is_empty()
    );
    assert!(
        store
            .events_after(recipient, 0)
            .await?
            .iter()
            .all(|event| !event.data.contains(&input.task))
    );
    let after = store
        .conversation_snapshot(sender)
        .await?
        .unwrap()
        .cursor
        .parse()?;
    session.apply(Command::Submit(input)).await.unwrap();
    assert!(store.events_after(sender, after).await?.is_empty());
    let changes = store.watch_events();
    session.apply(approve(&proposal)).await.unwrap();
    assert!(changes.has_changed()?);
    let sent = native_item(store, sender).await?;
    assert_eq!(sent["position"], item["position"]);
    assert_eq!(sent["collaboration"]["version"], 2);
    assert_eq!(sent["collaboration"]["progress"]["status"], "queued");
    assert!(sent["collaboration"].get("authority").is_none());
    let received = native_item(store, recipient).await?;
    assert_eq!(received["collaboration"]["direction"], "incoming");
    for (bot, cursor, expected) in [(sender, after, sent), (recipient, 0, received)] {
        let events = store.events_after(bot, cursor).await?;
        let items = events
            .iter()
            .filter(|event| event.name == "item")
            .collect::<Vec<_>>();
        assert_eq!(items.len(), 1);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&items[0].data)?,
            expected
        );
    }
    session.close().await;
    Ok(())
}

async fn queued(session: &Session) -> Result<Request> {
    let sender = session.store.create_bot("Writer".into()).await?.id;
    let recipient = session.store.create_bot("Reader".into()).await?.id;
    let submission = session.origin(sender, recipient).await?;
    let proposal = session.apply(Command::Submit(submission)).await.unwrap();
    Ok(session.apply(approve(&proposal)).await.unwrap())
}

fn attempt(request: Request) -> Attempt {
    let State::Claimed(attempt) = request.progress.state else {
        panic!("missing claim")
    };
    attempt
}

#[tokio::test]
async fn crash_reclaims_only_unreserved_attempts_and_fences_stale_workers() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    let request = queued(&session).await?;
    let work = session.store.collaboration_queue().await?[0];
    let first = attempt(session.apply(Command::Claim(work)).await.unwrap());
    assert_eq!(first.request, request.id);
    assert_eq!(
        session.apply(Command::Claim(work)).await,
        Err(Rejection::Stale)
    );
    session.close().await;

    let session = Session::open(file.path()).await?;
    assert_eq!(session.store.collaboration_queue().await?, [work]);
    let next = attempt(session.apply(Command::Claim(work)).await.unwrap());
    assert_ne!(next.id, first.id);
    assert_eq!(
        session.apply(Command::Reserve(first)).await,
        Err(Rejection::Stale)
    );
    assert_eq!(
        session.apply(Command::Fail(first, Reason::Failed)).await,
        Err(Rejection::Stale)
    );
    let reserved = session.apply(Command::Reserve(next)).await.unwrap();
    assert_eq!(reserved.progress.calls.len(), 1);
    assert_eq!(
        session.apply(Command::Reserve(next)).await,
        Err(Rejection::Stale)
    );
    assert_eq!(
        session.apply(Command::Release(next)).await,
        Err(Rejection::Stale)
    );
    session.close().await;

    let session = Session::open(file.path()).await?;
    assert!(session.store.collaboration_queue().await?.is_empty());
    let stopped = session.store.collaboration(request.id).await?.unwrap();
    assert_eq!(stopped.progress.state, State::Stopped(Reason::Uncertain));
    assert_eq!(stopped.progress.calls, reserved.progress.calls);
    assert_eq!(
        session.apply(Command::Claim(work)).await,
        Err(Rejection::Stale)
    );
    assert_eq!(
        session.apply(Command::Fail(next, Reason::Failed)).await,
        Err(Rejection::Stale)
    );
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn direct_authority_requires_the_reserved_review_and_recovery_never_repeats_it() -> Result<()>
{
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    let sender = session.store.create_bot("Sender".into()).await?.id;
    let recipient = session.store.create_bot("Reader".into()).await?.id;
    let mut input = session.origin(sender, recipient).await?;
    input.intake = Intake::Review;
    let mut spoof = input.clone();
    spoof.turn = Uuid::new_v4();
    assert_eq!(
        session.apply(Command::Submit(spoof)).await,
        Err(Rejection::InvalidOrigin)
    );
    let review = session.apply(Command::Submit(input.clone())).await.unwrap();
    let owner = attempt(review.clone());
    assert_eq!(owner.phase, Phase::Review);
    let decide = || {
        Command::Decide(Box::new(Decision {
            request: review.id,
            scope: review.scope.clone(),
            authority: Authority::Reviewed { attempt: owner },
        }))
    };
    assert_eq!(session.apply(decide()).await, Err(Rejection::Stale));
    session.apply(Command::Reserve(owner)).await.unwrap();
    let queued = session.apply(decide()).await.unwrap();
    assert_eq!(queued.progress.state, State::Queued(Phase::Answer));
    assert_eq!(session.apply(decide()).await, Err(Rejection::Stale));
    assert_eq!(session.apply(Command::Submit(input)).await.unwrap(), queued);
    let other = session.store.create_bot("Other".into()).await?.id;
    let mut next = session.origin(other, recipient).await?;
    next.intake = Intake::Review;
    let interrupted = attempt(session.apply(Command::Submit(next)).await.unwrap());
    session.apply(Command::Reserve(interrupted)).await.unwrap();
    session.close().await;
    let session = Session::open(file.path()).await?;
    assert_eq!(
        session
            .store
            .collaboration(interrupted.request)
            .await?
            .unwrap()
            .progress
            .state,
        State::Stopped(Reason::Uncertain)
    );
    assert_eq!(session.store.collaboration_queue().await?.len(), 1);
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn acceptance_and_delivery_survive_separate_crashes_without_repeating_answer() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    let request = queued(&session).await?;
    let work = session.store.collaboration_queue().await?[0];
    let stale = attempt(session.apply(Command::Claim(work)).await.unwrap());
    session.apply(Command::Release(stale)).await.unwrap();
    let current = attempt(session.apply(Command::Claim(work)).await.unwrap());
    session.apply(Command::Reserve(current)).await.unwrap();
    let accept = |attempt| {
        Command::Accept(ValidatedAnswer {
            attempt,
            answer: Answer {
                text: "A two-thirds vote is required.".into(),
                citations: vec![],
            },
        })
    };
    assert_eq!(session.apply(accept(stale)).await, Err(Rejection::Stale));
    let accepted = session.apply(accept(current)).await.unwrap();
    assert_eq!(accepted.progress.state, State::PendingDelivery);
    for bot in [request.scope.sender, request.scope.recipient] {
        let item = native_item(&session.store, bot).await?;
        assert_eq!(
            item["collaboration"]["progress"],
            serde_json::json!({"status":"pending_delivery"})
        );
        assert_eq!(item["settled"], false);
        assert!(
            session
                .store
                .events_after(bot, 0)
                .await?
                .iter()
                .all(|event| !event.data.contains("two-thirds"))
        );
    }
    assert!(session.store.collaboration_queue().await?.is_empty());
    session.close().await;

    let session = Session::open(file.path()).await?;
    assert_eq!(
        session.store.pending_collaboration_deliveries().await?,
        [request.id]
    );
    assert_eq!(session.apply(accept(current)).await, Err(Rejection::Stale));
    let delivered = session.apply(Command::Deliver(request.id)).await.unwrap();
    assert_eq!(delivered.progress.state, State::Queued(Phase::Report));
    assert!(delivered.progress.delivered_at.is_some());
    assert_eq!(
        session.apply(Command::Deliver(request.id)).await,
        Err(Rejection::Stale)
    );
    session.close().await;

    let session = Session::open(file.path()).await?;
    assert!(
        session
            .store
            .pending_collaboration_deliveries()
            .await?
            .is_empty()
    );
    let queue = session.store.collaboration_queue().await?;
    assert_eq!(queue.len(), 1);
    let report = queue[0];
    assert_eq!(
        (report.request, report.phase, report.bot),
        (request.id, Phase::Report, request.scope.sender)
    );
    assert!(report.order > work.order);
    assert_eq!(
        session
            .store
            .conversation(report.bot)
            .await?
            .unwrap()
            .messages
            .len(),
        1
    );
    assert!(session.store.pending_dispatch(report.bot).await?.is_none());
    let reporting = attempt(session.apply(Command::Claim(report)).await.unwrap());
    session.apply(Command::Reserve(reporting)).await.unwrap();
    session.close().await;

    let session = Session::open(file.path()).await?;
    let recovered = session.store.collaboration(request.id).await?.unwrap();
    assert_eq!(
        recovered.progress.delivered_at,
        delivered.progress.delivered_at
    );
    assert_eq!(recovered.progress.answer, accepted.progress.answer);
    assert_eq!(recovered.progress.calls.len(), 2);
    assert_eq!(recovered.progress.state, State::Stopped(Reason::Uncertain));
    for bot in [request.scope.sender, request.scope.recipient] {
        let item = native_item(&session.store, bot).await?;
        assert_eq!(item["settled"], true);
        assert_eq!(
            item["collaboration"]["progress"],
            serde_json::json!({
                "status":"completed", "text":"A two-thirds vote is required.", "citations":[],
                "report":{"status":"stopped", "reason":"uncertain"}
            })
        );
    }
    assert!(session.store.collaboration_queue().await?.is_empty());
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn busy_recipient_keeps_order_and_cancel_invalidates_a_paid_attempt() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    let sender = session.store.create_bot("Sender".into()).await?.id;
    let recipient = session.store.create_bot("Reader".into()).await?.id;
    let chat = session.origin(recipient, sender).await?;
    let input = session.origin(sender, recipient).await?;
    let proposal = session.apply(Command::Submit(input)).await.unwrap();
    let queued = session.apply(approve(&proposal)).await.unwrap();
    let work = session.store.collaboration_queue().await?[0];
    assert_eq!(
        session.apply(Command::Claim(work)).await,
        Err(Rejection::Busy)
    );
    session
        .store
        .commit_reply(
            recipient,
            chat.turn,
            "Done".into(),
            None,
            crate::store::work::Settlement {
                started: vec![chat.action],
                ..Default::default()
            },
        )
        .await?;
    let claimed = attempt(session.apply(Command::Claim(work)).await.unwrap());
    let paid = session.apply(Command::Reserve(claimed)).await.unwrap();
    let stop = Command::Stop(Stop {
        request: queued.id,
        reason: Reason::Cancelled,
    });
    let cancelled = session.apply(stop).await.unwrap();
    assert_eq!(cancelled.progress.state, State::Stopped(Reason::Cancelled));
    assert_eq!(cancelled.progress.calls, paid.progress.calls);
    let late = Command::Accept(ValidatedAnswer {
        attempt: claimed,
        answer: Answer {
            text: "Late".into(),
            citations: vec![],
        },
    });
    assert_eq!(session.apply(late).await, Err(Rejection::Stale));
    assert!(session.store.collaboration_queue().await?.is_empty());
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn failed_receipt_write_rolls_back_the_enqueued_work() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    let sender = session.store.create_bot("Sender".into()).await?.id;
    let recipient = session.store.create_bot("Reader".into()).await?.id;
    let input = session.origin(sender, recipient).await?;
    let proposal = session.apply(Command::Submit(input)).await.unwrap();
    let fault = Connection::open(file.path())?;
    fault.execute_batch(
        "CREATE TRIGGER refuse_receipt BEFORE UPDATE ON collaboration_requests
        BEGIN SELECT RAISE(ABORT, 'injected receipt failure'); END;",
    )?;
    assert_eq!(
        session.writer.collaborate(approve(&proposal)).await,
        Err(conversation_writer::WriterError::Storage)
    );
    assert_eq!(
        session.store.collaboration(proposal.id).await?.unwrap(),
        proposal
    );
    assert!(session.store.collaboration_queue().await?.is_empty());
    fault.execute_batch("DROP TRIGGER refuse_receipt")?;
    session.apply(approve(&proposal)).await.unwrap();
    assert_eq!(session.store.collaboration_queue().await?.len(), 1);
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn authorization_rechecks_the_selected_revision_and_rejects_changed_scope() -> Result<()> {
    use crate::store::knowledge::{
        KnowledgeIndex, LibraryEvidence, SourceSelection, TEXT_PARSER_VERSION,
        tests::upload_and_parse,
    };
    use metheus_protocol::library::LibraryFilter;
    let directory = tempfile::tempdir()?;
    let home = metheus_daemon_instance::DaemonHome::at(directory.path())?.lock()?;
    let file = tempfile::NamedTempFile::new_in(directory.path())?;
    let session = Session::open(file.path()).await?;
    session.store.recover_library_deletions(&home).await?;
    let sender = session.store.create_bot("Sender".into()).await?.id;
    let recipient = session.store.create_bot("Reader".into()).await?.id;
    let owner = session.store.knowledge_index(recipient);
    let doc = upload_and_parse(&owner, "vote.md", b"Private".to_vec()).await?;
    let mut input = session.origin(sender, recipient).await?;
    let evidence = LibraryEvidence::default();
    let found = session
        .store
        .search_library_provenance(
            crate::recall::RecallScope {
                bot_id: sender,
                through: input.action,
            },
            "vote",
            LibraryFilter::All,
            &evidence,
        )
        .await?;
    let marker = found["hits"][0]["source_link"].as_str().unwrap();
    let link = Uuid::parse_str(
        marker
            .trim_start_matches("[[source:")
            .trim_end_matches("]]"),
    )?;
    input.source = session
        .store
        .collaboration_source(
            sender,
            recipient,
            Some(doc.id),
            SourceSelection::Live { evidence, link },
        )
        .await?;
    let proposal = session.apply(Command::Submit(input.clone())).await.unwrap();
    assert_eq!(
        proposal.scope.source,
        Some(Document {
            id: doc.id,
            revision: doc.document_revision
        })
    );
    input.source = None;
    assert_eq!(
        session.apply(Command::Submit(input)).await,
        Err(Rejection::Conflict)
    );
    let mut changed = proposal.clone();
    changed.scope.budget.answer_tokens += 1;
    assert_eq!(
        session.apply(approve(&changed)).await,
        Err(Rejection::Conflict)
    );
    owner
        .reindex(doc.id, TEXT_PARSER_VERSION.into(), None)
        .await?;
    assert_eq!(
        session.apply(approve(&proposal)).await,
        Err(Rejection::Unavailable)
    );
    assert!(session.store.collaboration_queue().await?.is_empty());
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn foreground_order_distinguishes_chat_on_either_side_of_an_answer() -> Result<()> {
    use crate::store::work::QueuedWork;
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    let sender = session.store.create_bot("Sender".into()).await?.id;
    let recipient = session.store.create_bot("Reader".into()).await?.id;
    let input = session.origin(sender, recipient).await?;
    let proposal = session.apply(Command::Submit(input)).await.unwrap();
    let chat = async |text: &str| -> Result<i64> {
        let input = MessageInput::Text {
            request_id: None,
            text: text.into(),
            submissions: vec![],
        };
        let Admission::Accepted { message_id, .. } = session
            .store
            .accept_message(recipient, input, None, History::Live)
            .await?
        else {
            anyhow::bail!("chat refused")
        };
        Ok(message_id)
    };
    let first = chat("before").await?;
    session.apply(approve(&proposal)).await.unwrap();
    let last = chat("after").await?;
    let ordered = session.store.ordered_queue().await?;
    let [
        QueuedWork::Message(a),
        QueuedWork::Collaboration(work),
        QueuedWork::Message(b),
    ] = ordered.as_slice()
    else {
        anyhow::bail!("unexpected queue order")
    };
    assert_eq!(
        (a.message_id, work.request, b.message_id),
        (first, proposal.id, last)
    );
    assert_eq!(
        session.apply(Command::Claim(*work)).await,
        Err(Rejection::Busy)
    );
    assert_eq!(
        session
            .store
            .pending_dispatch(recipient)
            .await?
            .unwrap()
            .message_count,
        2
    );
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn restart_leaves_proposals_unsent_and_expires_work_from_dispatch_time() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    let sender = session.store.create_bot("Sender".into()).await?.id;
    let first = session.store.create_bot("Reader".into()).await?.id;
    let second = session.store.create_bot("Editor".into()).await?.id;
    let mut input = session.origin(sender, first).await?;
    let proposal = session.apply(Command::Submit(input.clone())).await.unwrap();
    assert!(proposal.progress.deadline.is_none());
    input.recipient = second;
    // Immediate deadline exercises restart without making the test sleep.
    input.budget.duration_ms = 0;
    let next = session.apply(Command::Submit(input)).await.unwrap();
    let queued = session.apply(approve(&next)).await.unwrap();
    assert_eq!(queued.progress.deadline, queued.progress.dispatched_at);
    session.interrupt().await;
    let session = Session::open(file.path()).await?;
    assert_eq!(
        session.store.collaboration(proposal.id).await?.unwrap(),
        proposal
    );
    let timed_out = session.store.collaboration(queued.id).await?.unwrap();
    assert_eq!(timed_out.progress.state, State::Stopped(Reason::TimedOut));
    assert!(timed_out.progress.calls.is_empty());
    assert!(session.store.collaboration_queue().await?.is_empty());
    session.close().await;
    Ok(())
}

fn approve(request: &Request) -> Command {
    Command::Decide(Box::new(Decision {
        request: request.id,
        scope: request.scope.clone(),
        authority: Authority::Paired {
            desktop: Uuid::new_v4(),
        },
    }))
}

#[tokio::test]
async fn proposals_stay_unsent_and_duplicate_decisions_commit_one_recoverable_answer() -> Result<()>
{
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    let sender = session.store.create_bot("Same".into()).await?.id;
    let recipient = session.store.create_bot("Same".into()).await?.id;
    let submission = session.origin(sender, recipient).await?;
    let proposal = session
        .apply(Command::Submit(submission.clone()))
        .await
        .unwrap();
    assert_eq!(proposal.scope.sender, sender);
    assert_eq!(proposal.progress.state, State::Proposed);
    assert!(session.store.collaboration_queue().await?.is_empty());
    assert_eq!(
        session
            .apply(Command::Submit(submission.clone()))
            .await
            .unwrap()
            .id,
        proposal.id
    );
    let mut changed = submission.clone();
    changed.output = Output::Answer;
    assert!(matches!(
        session.apply(Command::Submit(changed)).await,
        Err(Rejection::Conflict)
    ));
    let (a, b) = tokio::join!(
        session.apply(approve(&proposal)),
        session.apply(approve(&proposal))
    );
    let receipt = match (a, b) {
        (Ok(receipt), Err(Rejection::Stale)) | (Err(Rejection::Stale), Ok(receipt)) => receipt,
        _ => anyhow::bail!("exactly one decision should win"),
    };
    assert_eq!(receipt.progress.state, State::Queued(Phase::Answer));
    assert_eq!(
        session.apply(Command::Submit(submission)).await.unwrap().id,
        receipt.id
    );
    session.interrupt().await;

    // The writer was aborted after committing, without a runtime handoff.
    let mut restarted = Session::open(file.path()).await?;
    let queue = restarted.store.collaboration_queue().await?;
    assert_eq!(queue.len(), 1);
    assert_eq!(
        (queue[0].request, queue[0].bot, queue[0].phase),
        (receipt.id, recipient, Phase::Answer)
    );
    assert_eq!(
        restarted.store.collaboration(receipt.id).await?.unwrap(),
        receipt
    );
    assert!(
        restarted
            .store
            .conversation(recipient)
            .await?
            .unwrap()
            .messages
            .is_empty()
    );
    assert!(restarted.store.pending_dispatch(recipient).await?.is_none());
    assert!(
        restarted
            .store
            .memory_snapshot(recipient, &Default::default(), &[], |_| None)?
            .messages
            .is_empty()
    );
    let synthetic = UserMessageSource {
        bot: recipient,
        message_id: queue[0].order,
    };
    assert!(
        restarted
            .store
            .load_queued(synthetic, History::Live)
            .is_err()
    );
    assert_eq!(
        restarted.store.retry(synthetic).await?,
        crate::store::work::Retry::NotFound
    );
    assert!(restarted.store.recovery_queue().await?.is_empty());
    assert!(restarted.runtime.try_recv().is_err());
    let repeat = restarted.origin(sender, recipient).await?;
    assert_ne!(
        restarted.apply(Command::Submit(repeat)).await.unwrap().id,
        receipt.id
    );
    restarted.close().await;
    Ok(())
}
