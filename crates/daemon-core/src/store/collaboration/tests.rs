use super::*;
mod answer;
mod deadlines;
mod lifecycle;
mod reports;
mod review;
use crate::conversation_writer::{self, ConversationWriter};
use crate::recall::Recall;
use crate::runtime_port::{RuntimeCommand, test_support::NoPlanning};
use crate::store::{Admission, History, MessageInput, work::UserMessageSource};
use tokio::sync::mpsc;

impl Store {
    // Crash fixtures commit without the writer's subsequent scheduling step.
    async fn apply_collaboration(
        &self,
        command: Command,
    ) -> Result<(Outcome, Option<Vec<Scheduled>>)> {
        self.apply_collaboration_at(command, Deadlines::new()).await
    }
}

async fn pair(store: &Store) -> Result<Uuid> {
    use ring::digest::{SHA256, digest};
    let code = digest(&SHA256, Uuid::new_v4().as_bytes());
    let token = digest(&SHA256, Uuid::new_v4().as_bytes());
    store
        .issue_pairing_code(code, "Laptop".into(), 1, 3)
        .await?;
    Ok(store
        .exchange_pairing_code(code, token, None, 2)
        .await?
        .unwrap()
        .id)
}

struct Session {
    store: Store,
    writer: ConversationWriter,
    runtime: mpsc::UnboundedReceiver<RuntimeCommand>,
    task: tokio::task::JoinHandle<()>,
}

impl Session {
    async fn open(path: &std::path::Path) -> Result<Self> {
        Self::start(Store::open(path)?).await
    }

    async fn start(store: Store) -> Result<Self> {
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
        // Unlike production admission, origin writes directly to the Store.
        // Its transient queued message must never enter startup recovery.
        writer.wait_until_ready().await?;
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
        let desktop = pair(&self.store).await?;
        let input = MessageInput::Text {
            request_id: Some(Uuid::new_v4()),
            text: "Ask the other Bot about the vote".into(),
            submissions: vec![],
        };
        let Admission::Accepted { message_id, .. } = self
            .store
            .accept_message(sender, input, Some(desktop), History::Live)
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
            devices: vec![desktop],
        })
    }

    async fn apply(&self, command: Command) -> Result<Request, Rejection> {
        self.writer.collaborate(command).await.unwrap()
    }
}

#[tokio::test]
async fn paired_decisions_bind_visible_participant_version_and_replay() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    let sender = session.store.create_bot("Sender".into()).await?.id;
    let recipient = session.store.create_bot("Reader".into()).await?.id;
    let input = session.origin(sender, recipient).await?;
    let proposal = session.apply(Command::Submit(input)).await.unwrap();
    assert_eq!(proposal.version, 1);
    let first = pair(&session.store).await?;
    let second = pair(&session.store).await?;
    let act = async |desktop, bot, version, action| {
        session
            .writer
            .collaboration_action(desktop, bot, proposal.id, version, action)
            .await
            .map_err(|e| anyhow::anyhow!("{e:?}"))
    };
    assert!(act(first, recipient, 1, Action::Approve).await?.is_err());
    assert!(act(first, recipient, 1, Action::Cancel).await?.is_err());
    assert!(act(first, sender, 0, Action::Approve).await?.is_err());
    let (one, two) = tokio::join!(
        act(first, sender, 1, Action::Approve),
        act(second, sender, 1, Action::Approve)
    );
    let sent = one?.unwrap();
    assert_eq!(sent.version, 2);
    assert_eq!(two?, Ok(sent.clone()));
    assert_eq!(session.store.collaboration_queue().await?.len(), 1);
    assert_eq!(
        act(first, sender, 1, Action::Decline).await?,
        Err(Rejection::Stale)
    );
    // Keep the approving device paired. Revoking it now retires the work
    // before a different desktop can cancel the same version.
    let (first, second) = if sent.progress.authority == Some(Authority::Paired { desktop: first }) {
        (second, first)
    } else {
        (first, second)
    };
    session.store.revoke_device(first, 4).await?;
    assert!(act(first, sender, 1, Action::Approve).await?.is_err());
    assert!(act(first, sender, 2, Action::Cancel).await?.is_err());
    assert!(
        act(second, Uuid::new_v4(), 2, Action::Cancel)
            .await?
            .is_err()
    );
    let cancelled = act(second, recipient, 2, Action::Cancel).await?.unwrap();
    assert_eq!(cancelled.version, 3);
    assert_eq!(cancelled.progress.state, State::Stopped(Reason::Cancelled));
    assert_eq!(
        act(second, recipient, 2, Action::Cancel).await?,
        Ok(cancelled)
    );
    assert!(session.store.collaboration_queue().await?.is_empty());
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn group_limits_and_closure_survive_restart_and_late_requests() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    let sender = session.store.create_bot("Sender".into()).await?.id;
    let first = session.store.create_bot("First".into()).await?.id;
    let second = session.store.create_bot("Second".into()).await?.id;
    let third = session.store.create_bot("Third".into()).await?.id;
    let fourth = session.store.create_bot("Fourth".into()).await?.id;
    let desktop = pair(&session.store).await?;
    let mut input = session.origin(sender, first).await?;
    let first_request = session.apply(Command::Submit(input.clone())).await.unwrap();
    let sent = session
        .writer
        .collaboration_action(desktop, sender, first_request.id, 1, Action::Approve)
        .await
        .unwrap()
        .unwrap();
    input.recipient = second;
    let other = session.apply(Command::Submit(input.clone())).await.unwrap();
    let closed = session
        .writer
        .collaboration_action(desktop, sender, sent.id, sent.version, Action::CancelGroup)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(closed.progress.state, State::Stopped(Reason::Cancelled));
    assert_eq!(
        session
            .store
            .collaboration(other.id)
            .await?
            .unwrap()
            .progress
            .state,
        State::Stopped(Reason::Cancelled)
    );
    input.recipient = third;
    assert!(session.apply(Command::Submit(input.clone())).await.is_err());
    let mut repeat = session.origin(sender, first).await?;
    for recipient in [first, second, third] {
        repeat.recipient = recipient;
        let proposed = session
            .apply(Command::Submit(repeat.clone()))
            .await
            .unwrap();
        let declined = session
            .writer
            .collaboration_action(desktop, sender, proposed.id, 1, Action::Decline)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(declined.progress.state, State::Stopped(Reason::Declined));
    }
    repeat.recipient = fourth;
    assert!(
        session
            .apply(Command::Submit(repeat.clone()))
            .await
            .is_err()
    );
    session.close().await;
    let session = Session::open(file.path()).await?;
    let another = pair(&session.store).await?;
    assert_eq!(
        session
            .writer
            .collaboration_action(another, sender, sent.id, sent.version, Action::CancelGroup)
            .await
            .unwrap(),
        Ok(closed)
    );
    assert!(session.store.collaboration_queue().await?.is_empty());
    for mut resumed in [input, repeat] {
        resumed.turn = Uuid::new_v4();
        let source = UserMessageSource {
            bot: sender,
            message_id: resumed.action,
        };
        assert_eq!(
            session.store.retry(source).await?,
            crate::store::work::Retry::Queued
        );
        session
            .store
            .start_work(sender, resumed.turn, vec![source], vec![])
            .await?;
        assert_eq!(
            session.apply(Command::Submit(resumed)).await,
            Err(Rejection::Conflict)
        );
    }
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn cancelling_remaining_targets_from_a_finished_card_is_idempotent() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    let sender = session.store.create_bot("Sender".into()).await?.id;
    let first = session.store.create_bot("First".into()).await?.id;
    let second = session.store.create_bot("Second".into()).await?.id;
    let desktop = pair(&session.store).await?;
    let mut input = session.origin(sender, first).await?;
    let proposal = session.apply(Command::Submit(input.clone())).await.unwrap();
    let sent = session.apply(approve(&proposal)).await.unwrap();
    let work = session.store.collaboration_queue().await?[0];
    let owner = attempt(session.apply(Command::Claim(work)).await.unwrap());
    let failed = session
        .apply(Command::Fail(owner, Reason::Failed))
        .await
        .unwrap();
    input.recipient = second;
    let pending = session.apply(Command::Submit(input)).await.unwrap();
    for _ in 0..2 {
        assert_eq!(
            session
                .writer
                .collaboration_action(
                    desktop,
                    sender,
                    sent.id,
                    failed.version,
                    Action::CancelGroup
                )
                .await
                .unwrap(),
            Ok(failed.clone())
        );
    }
    let stopped = session.store.collaboration(pending.id).await?.unwrap();
    assert_eq!(stopped.version, 2);
    assert_eq!(stopped.progress.state, State::Stopped(Reason::Cancelled));
    session.close().await;
    Ok(())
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

#[tokio::test]
async fn even_trusted_submissions_respect_limits_and_current_pairing() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    let sender = session.store.create_bot("A".into()).await?.id;
    let recipient = session.store.create_bot("B".into()).await?.id;
    let input = session.origin(sender, recipient).await?;
    for budget in [
        Budget {
            review_tokens: 257,
            ..Budget::default()
        },
        Budget {
            answer_tokens: 1537,
            ..Budget::default()
        },
        Budget {
            report_tokens: 769,
            ..Budget::default()
        },
        Budget {
            duration_ms: 600_001,
            ..Budget::default()
        },
        Budget {
            answer_tokens: 0,
            ..Budget::default()
        },
    ] {
        let mut changed = input.clone();
        changed.budget = budget;
        assert_eq!(
            session.apply(Command::Submit(changed)).await,
            Err(Rejection::Unavailable)
        );
    }
    for task in ["  ".into(), "x".repeat(1025)] {
        let mut changed = input.clone();
        changed.task = task;
        assert_eq!(
            session.apply(Command::Submit(changed)).await,
            Err(Rejection::Unavailable)
        );
    }
    let proposal = session.apply(Command::Submit(input)).await.unwrap();
    let forged = Command::Decide(Box::new(Decision {
        request: proposal.id,
        scope: proposal.scope,
        authority: Authority::Paired {
            desktop: Uuid::new_v4(),
        },
    }));
    assert!(session.apply(forged).await.is_err());
    assert!(session.store.collaboration_queue().await?.is_empty());
    session.close().await;
    Ok(())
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
    let local = pair(store).await?;
    let remote = pair(store).await?;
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
    let revoked = pair(store).await?;
    store.revoke_device(revoked, 3).await?;
    assert!(
        act(revoked, sender, sent.version, Action::Cancel)
            .await
            .is_err()
    );
    let changes = store.watch_events();
    act(remote, sender, sent.version, Action::CancelGroup)
        .await
        .unwrap();
    assert!(changes.has_changed()?);
    assert!(store.collaboration_queue().await?.is_empty());
    let snapshot = store.conversation_snapshot(sender).await?.unwrap();
    let items = serde_json::to_value(snapshot.page.items)?;
    for (id, version) in [(sent.id, 3), (sibling.id, 2)] {
        let item = items
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["collaboration"]["id"] == id.to_string())
            .unwrap();
        assert_eq!(item["settled"], true);
        assert_eq!(item["collaboration"]["version"], version);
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

async fn reviewed_proposal(session: &Session, sender: Uuid, recipient: Uuid) -> Result<Request> {
    use crate::approvals::{LaterInstruction, RuleMatch};

    let store = &session.store;
    let input = session.origin(sender, recipient).await?;
    let action = UserMessageSource {
        bot: sender,
        message_id: input.action,
    };
    let begin = async || {
        session
            .writer
            .begin_collaboration(
                Root {
                    turn: input.turn,
                    action,
                    authored: vec![action],
                },
                Question {
                    recipient,
                    task: input.task.clone(),
                    output: input.output,
                    source: None,
                },
            )
            .await
            .unwrap()
            .unwrap()
    };
    let mut changes = store.watch_events();
    let Start::Review(review) = begin().await else {
        anyhow::bail!("missing review")
    };
    assert!(changes.has_changed()?);
    changes.borrow_and_update();
    let reviewing = native_item(store, sender).await?;
    assert_eq!(review.request().version, 2);
    assert_eq!(reviewing["collaboration"]["version"], 2);
    assert_eq!(
        reviewing["collaboration"]["progress"]["status"],
        "reviewing"
    );
    let Start::Existing(existing) = begin().await else {
        anyhow::bail!("duplicate review")
    };
    assert_eq!(*existing, *review.request());
    assert!(!changes.has_changed()?);
    let proposal = session
        .apply(review.finish(Assessment {
            intent: Intent::Proposal,
            later_instruction: LaterInstruction::NoConflict,
            always_ask: RuleMatch::NoMatch,
        }))
        .await
        .unwrap();
    assert!(changes.has_changed()?);
    let proposed = native_item(store, sender).await?;
    assert_eq!(proposal.version, 3);
    assert_eq!(proposed["collaboration"]["version"], 3);
    assert_eq!(
        proposed["collaboration"]["progress"]["status"],
        "awaiting_approval"
    );
    assert!(
        store
            .conversation_snapshot(recipient)
            .await?
            .unwrap()
            .page
            .items
            .is_empty()
    );
    Ok(proposal)
}

#[tokio::test]
async fn paired_stops_settle_reviewed_proposals_without_publishing_to_the_recipient() -> Result<()>
{
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    let store = &session.store;
    let desktop = pair(store).await?;
    let recipient = store.create_bot("Reader".into()).await?.id;
    for (action, reason) in [
        (Action::Decline, "declined"),
        (Action::Cancel, "cancelled"),
        (Action::CancelGroup, "cancelled"),
    ] {
        let sender = store.create_bot("Writer".into()).await?.id;
        let proposal = reviewed_proposal(&session, sender, recipient).await?;
        let stopped = session
            .writer
            .collaboration_action(desktop, sender, proposal.id, proposal.version, action)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stopped.version, 4);
        let item = native_item(store, sender).await?;
        assert_eq!(item["settled"], true);
        assert_eq!(item["collaboration"]["version"], 4);
        assert_eq!(item["collaboration"]["progress"]["reason"], reason);
    }
    assert!(store.collaboration_queue().await?.is_empty());
    assert!(
        store
            .conversation_snapshot(recipient)
            .await?
            .unwrap()
            .page
            .items
            .is_empty()
    );
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn review_proposal_and_paired_approval_publish_each_version_once() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    let store = &session.store;
    let sender = store.create_bot("Writer".into()).await?.id;
    let recipient = store.create_bot("Reader".into()).await?.id;
    let desktop = pair(store).await?;
    let proposal = reviewed_proposal(&session, sender, recipient).await?;
    let mut changes = store.watch_events();
    let approve = async |version| {
        session
            .writer
            .collaboration_action(desktop, sender, proposal.id, version, Action::Approve)
            .await
            .unwrap()
    };
    assert_eq!(approve(2).await, Err(Rejection::Stale));
    assert!(!changes.has_changed()?);
    let sent = approve(3).await.unwrap();
    assert!(changes.has_changed()?);
    assert_eq!(sent.version, 4);
    assert_eq!(sent.progress.authority, Some(Authority::Paired { desktop }));
    changes.borrow_and_update();
    assert_eq!(approve(3).await, Ok(sent));
    assert!(!changes.has_changed()?);
    for (bot, versions) in [(sender, &[1, 2, 3, 4][..]), (recipient, &[4][..])] {
        let item = native_item(store, bot).await?;
        assert_eq!(item["collaboration"]["version"], 4);
        assert_eq!(item["collaboration"]["progress"]["status"], "queued");
        let mut published = vec![];
        for event in store.events_after(bot, 0).await? {
            if event.name == "item" {
                let data: serde_json::Value = serde_json::from_str(&event.data)?;
                if data["kind"] == "collaboration" {
                    assert_eq!(data["position"], item["position"]);
                    published.push(data["collaboration"]["version"].as_i64().unwrap());
                }
            }
        }
        assert_eq!(published, versions);
    }
    session.close().await;
    Ok(())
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

async fn claim_work(session: &Session) -> Result<conversation_writer::CollaborationClaim> {
    let request = queued(session).await?;
    let work = session
        .store
        .collaboration_queue()
        .await?
        .into_iter()
        .find(|work| work.request == request.id)
        .unwrap();
    let writer = session.writer.clone();
    Ok(
        tokio::task::spawn_blocking(move || writer.claim_collaboration(work))
            .await?
            .unwrap()
            .unwrap(),
    )
}

#[tokio::test]
async fn one_claim_cannot_stop_another_active_attempt() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    let first = claim_work(&session).await?;
    let second = claim_work(&session).await?;
    let attempt = second.attempt();
    let before = session.store.collaboration(attempt.request).await?.unwrap();
    assert_eq!(
        first
            .settle(Command::Fail(attempt, Reason::Failed))
            .await
            .unwrap(),
        Err(Rejection::Stale)
    );
    assert_eq!(
        session.store.collaboration(attempt.request).await?.unwrap(),
        before
    );
    assert!(second.reserve().await);
    second
        .settle(Command::Fail(attempt, Reason::Uncertain))
        .await
        .unwrap()
        .unwrap();
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn a_reservation_cannot_settle_a_claim_or_charge_a_dropped_worker() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    let claim = claim_work(&session).await?;
    let attempt = claim.attempt();
    let mut events = session.store.watch_events();
    assert_eq!(
        claim.settle(Command::Reserve(attempt)).await.unwrap(),
        Err(Rejection::Stale)
    );
    tokio::time::timeout(std::time::Duration::from_secs(2), events.changed()).await??;
    let saved = session.store.collaboration(attempt.request).await?.unwrap();
    assert_eq!(saved.progress.state, State::Stopped(Reason::Failed));
    assert!(saved.progress.calls.is_empty());
    session.close().await;
    let restored = Session::open(file.path()).await?;
    assert_eq!(
        restored
            .store
            .collaboration(attempt.request)
            .await?
            .unwrap(),
        saved
    );
    assert!(restored.store.collaboration_queue().await?.is_empty());
    restored.close().await;
    Ok(())
}

#[tokio::test]
async fn restart_stops_unsafe_tasks_before_review_approval_or_recipient_work() -> Result<()> {
    for (intake, dispatch, task) in [
        (Intake::Review, false, "Compare accept/reject totals"),
        (Intake::Proposal, false, r"Compare accept\reject totals"),
        (Intake::Proposal, true, "Did 2/3 vote in favor?"),
    ] {
        let file = tempfile::NamedTempFile::new()?;
        let session = Session::open(file.path()).await?;
        let sender = session.store.create_bot("Writer".into()).await?.id;
        let recipient = session.store.create_bot("Reader".into()).await?.id;
        let mut input = session.origin(sender, recipient).await?;
        input.intake = intake;
        let request = session.apply(Command::Submit(input)).await.unwrap();
        if dispatch {
            session.apply(approve(&request)).await.unwrap();
        }
        session.close().await;
        // Exercise the recovery boundary independently of the live submission guard.
        assert_eq!(
            Connection::open(file.path())?.execute(
                "UPDATE collaboration_requests SET scope=json_set(scope, '$.task', ?1) WHERE id=?2",
                params![task, request.id.as_bytes()],
            )?,
            1
        );
        let session = Session::open(file.path()).await?;
        let stopped = session.store.collaboration(request.id).await?.unwrap();
        assert_eq!(
            stopped.progress.state,
            State::Stopped(Reason::Failed),
            "{task}"
        );
        assert!(stopped.progress.calls.is_empty());
        assert!(session.store.collaboration_queue().await?.is_empty());
        assert_eq!(
            native_item(&session.store, sender).await?["collaboration"]["task"],
            ""
        );
        if dispatch {
            assert_eq!(
                native_item(&session.store, recipient).await?["collaboration"]["task"],
                ""
            );
        }
        session.close().await;
    }
    Ok(())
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
        session.apply(Command::Abandon(first)).await,
        Err(Rejection::Stale)
    );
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
        session.apply(Command::Claim(work)).await,
        Err(Rejection::Stale)
    );
    session.close().await;

    let session = Session::open(file.path()).await?;
    assert!(session.store.collaboration_queue().await?.is_empty());
    let stopped = session.store.collaboration(request.id).await?.unwrap();
    assert_eq!(stopped.progress.state, State::Stopped(Reason::Uncertain));
    assert_eq!(stopped.progress.calls, reserved.progress.calls);
    assert_eq!(stopped.version, reserved.version + 1);
    for bot in [request.scope.sender, request.scope.recipient] {
        let item = native_item(&session.store, bot).await?;
        assert_eq!(item["collaboration"]["version"], stopped.version);
        assert_eq!(item["collaboration"]["progress"]["reason"], "uncertain");
    }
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
    session.close().await;
    let session = Session::open(file.path()).await?;
    let current = attempt(session.apply(Command::Claim(work)).await.unwrap());
    session.apply(Command::Reserve(current)).await.unwrap();
    let accept = |attempt| {
        Command::Accept(ValidatedAnswer {
            attempt,
            answer: Answer {
                text: "A two-thirds vote is required.".into(),
                citations: vec![],
                extraction_methods: vec![],
            },
        })
    };
    assert_eq!(session.apply(accept(stale)).await, Err(Rejection::Stale));
    // Commit only B's transaction. Simulate a crash before the writer can
    // observe the result and schedule delivery.
    let accepted = session
        .store
        .apply_collaboration(accept(current))
        .await?
        .0
        .unwrap();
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

    let mut session = Session::open(file.path()).await?;
    let wake = tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while let Some(command) = session.runtime.recv().await {
            if let RuntimeCommand::Collaboration(wake) = command {
                return wake;
            }
        }
        panic!("writer stopped before delivery")
    })
    .await?;
    assert_eq!(wake.work.request, request.id);
    assert_eq!(wake.work.phase, Phase::Report);
    assert_eq!(session.apply(accept(current)).await, Err(Rejection::Stale));
    let delivered = session.store.collaboration(request.id).await?.unwrap();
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
                "status":"completed", "text":"A two-thirds vote is required.", "citations":[], "extraction_methods":[],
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
    let cancelled = session
        .writer
        .collaboration_action(
            queued.scope.policy.devices[0],
            sender,
            queued.id,
            paid.version,
            Action::Cancel,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cancelled.progress.state, State::Stopped(Reason::Cancelled));
    assert_eq!(cancelled.progress.calls, paid.progress.calls);
    let late = Command::Accept(ValidatedAnswer {
        attempt: claimed,
        answer: Answer {
            text: "Late".into(),
            citations: vec![],
            extraction_methods: vec![],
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

async fn observed_vote(
    session: &Session,
    sender: Uuid,
    recipient: Uuid,
    document: Uuid,
) -> Result<Submission> {
    use crate::store::knowledge::{LibraryEvidence, SourceSelection};
    use metheus_protocol::library::LibraryFilter;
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
            SourceSelection::Live {
                evidence,
                link,
                authored_owner: None,
            },
        )
        .await?;
    assert_eq!(input.source.as_ref().unwrap().document_id(), document);
    Ok(input)
}

#[tokio::test]
async fn authorization_rechecks_the_selected_revision_and_rejects_changed_scope() -> Result<()> {
    use crate::store::knowledge::{KnowledgeIndex, TEXT_PARSER_VERSION, tests::upload_and_parse};
    let directory = tempfile::tempdir()?;
    let home = metheus_daemon_instance::DaemonHome::at(directory.path())?.lock()?;
    let file = tempfile::NamedTempFile::new_in(directory.path())?;
    let session = Session::open(file.path()).await?;
    session.store.recover_library_deletions(&home).await?;
    let sender = session.store.create_bot("Sender".into()).await?.id;
    let recipient = session.store.create_bot("Reader".into()).await?.id;
    let owner = session.store.knowledge_index(recipient);
    let doc = upload_and_parse(&owner, "vote.md", b"Private".to_vec()).await?;
    let mut input = observed_vote(&session, sender, recipient, doc.id).await?;
    let proposal = session.apply(Command::Submit(input.clone())).await.unwrap();
    assert_eq!(
        proposal.scope.source,
        Some(Document {
            id: doc.id,
            revision: doc.document_revision
        })
    );
    assert_eq!(
        native_item(&session.store, sender).await?["collaboration"]["source"]["title"],
        "vote.md"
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
    let changes = session.store.watch_events();
    owner
        .reindex(doc.id, TEXT_PARSER_VERSION.into(), None)
        .await?;
    assert_eq!(
        session.apply(approve(&proposal)).await,
        Err(Rejection::Stopped(Reason::SourceUnavailable))
    );
    assert!(changes.has_changed()?);
    let item = native_item(&session.store, sender).await?;
    assert_eq!(item["collaboration"]["version"], 2);
    assert_eq!(
        item["collaboration"]["progress"]["reason"],
        "source_unavailable"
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
    session.interrupt().await;
    let mut restored = Session::open(file.path()).await?;
    // Recovery must already have submitted the ordered queue before the
    // fixture can admit any new messages directly into the Store.
    assert!(
        matches!(restored.runtime.try_recv()?, RuntimeCommand::Recover(source) if source.bot == recipient && source.message_id == first)
    );
    assert!(
        matches!(restored.runtime.try_recv()?, RuntimeCommand::Collaboration(wake) if wake.work == *work)
    );
    assert!(
        matches!(restored.runtime.try_recv()?, RuntimeCommand::Recover(source) if source.bot == recipient && source.message_id == last)
    );
    restored.close().await;
    Ok(())
}

#[tokio::test]
async fn retrying_a_steer_moves_the_whole_batch_behind_an_admitted_answer() -> Result<()> {
    use crate::store::work::{QueuedWork, Retry, Settlement, TurnFailure};
    let file = tempfile::NamedTempFile::new()?;
    let session = Session::open(file.path()).await?;
    let sender = session.store.create_bot("Sender".into()).await?.id;
    let bot = session.store.create_bot("Reader".into()).await?.id;
    let first = session.origin(bot, sender).await?;
    let desktop = pair(&session.store).await?;
    let input = MessageInput::Text {
        request_id: Some(Uuid::new_v4()),
        text: "Include last quarter too".into(),
        submissions: vec![],
    };
    let Admission::Accepted { message_id, .. } = session
        .store
        .accept_message(bot, input, Some(desktop), History::Live)
        .await?
    else {
        anyhow::bail!("steer refused")
    };
    let steer = UserMessageSource { bot, message_id };
    session
        .store
        .start_work(bot, first.turn, vec![steer], vec![])
        .await?;
    session
        .store
        .fail_work(
            bot,
            first.turn,
            Settlement::default(),
            TurnFailure::ProviderUnavailable,
        )
        .await?;
    let input = session.origin(sender, bot).await?;
    let proposal = session.apply(Command::Submit(input)).await.unwrap();
    session.apply(approve(&proposal)).await.unwrap();
    assert_eq!(
        session.writer.retry_work(steer).await.unwrap(),
        Retry::Queued
    );
    assert_eq!(
        session
            .writer
            .retry_work(UserMessageSource {
                bot,
                message_id: first.action
            })
            .await
            .unwrap(),
        Retry::Unavailable
    );
    session.interrupt().await;

    let session = Session::open(file.path()).await?;
    let queue = session.store.ordered_queue().await?;
    let [
        QueuedWork::Collaboration(answer),
        QueuedWork::Message(leader),
    ] = queue.as_slice()
    else {
        anyhow::bail!("unexpected recovery order {queue:?}")
    };
    assert_eq!(answer.request, proposal.id);
    assert_eq!(leader.message_id, message_id);
    assert!(session.store.pending_dispatch(bot).await?.is_none());
    let retry = session
        .store
        .load_queued(*leader, History::Restore)?
        .unwrap();
    assert!(
        matches!(retry.admission, Admission::Accepted { desktop: Some(id), .. } if id == desktop)
    );
    assert_eq!(
        retry.continuation.unwrap().messages,
        [first.action, message_id]
    );
    // An earlier position for even the non-leader member blocks this claim.
    let owner = attempt(session.apply(Command::Claim(*answer)).await.unwrap());
    session
        .apply(Command::Fail(owner, Reason::Failed))
        .await
        .unwrap();
    let mut started = session
        .store
        .start_work(bot, Uuid::new_v4(), vec![*leader], vec![])
        .await?;
    started.sort_unstable();
    assert_eq!(started, [first.action, message_id]);
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn group_cancel_signals_running_and_waiting_targets_and_fences_late_workers() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let mut session = Session::open(file.path()).await?;
    let sender = session.store.create_bot("Sender".into()).await?.id;
    let first = session.store.create_bot("First".into()).await?.id;
    let second = session.store.create_bot("Second".into()).await?.id;
    let desktop = pair(&session.store).await?;
    let mut input = session.origin(sender, first).await?;
    for recipient in [first, second] {
        input.recipient = recipient;
        let proposal = session.apply(Command::Submit(input.clone())).await.unwrap();
        session.apply(approve(&proposal)).await.unwrap();
    }
    let RuntimeCommand::Collaboration(first) = session.runtime.try_recv()? else {
        anyhow::bail!("missing first wake")
    };
    let RuntimeCommand::Collaboration(second) = session.runtime.try_recv()? else {
        anyhow::bail!("missing second wake")
    };
    let claim = attempt(session.apply(Command::Claim(first.work)).await.unwrap());
    let paid = session.apply(Command::Reserve(claim)).await.unwrap();
    assert!(!first.stopped() && !second.stopped());
    session
        .writer
        .collaboration_action(desktop, sender, paid.id, paid.version, Action::CancelGroup)
        .await
        .unwrap()
        .unwrap();
    assert!(first.stopped() && second.stopped());
    assert_eq!(
        session.apply(Command::Claim(second.work)).await,
        Err(Rejection::Stale)
    );
    assert_eq!(
        session.apply(Command::Fail(claim, Reason::Uncertain)).await,
        Err(Rejection::Stale)
    );
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn active_expiry_keeps_the_reservation_and_signals_the_worker() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let mut session = Session::open(file.path()).await?;
    let request = queued(&session).await?;
    let RuntimeCommand::Collaboration(mut wake) = session.runtime.try_recv()? else {
        anyhow::bail!("missing answer wake")
    };
    let claim = attempt(session.apply(Command::Claim(wake.work)).await.unwrap());
    let paid = session.apply(Command::Reserve(claim)).await.unwrap();
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(600)).await;
    wake.cancelled().await;
    let timed_out = session.store.collaboration(request.id).await?.unwrap();
    assert_eq!(timed_out.progress.state, State::Stopped(Reason::TimedOut));
    assert_eq!(timed_out.progress.calls, paid.progress.calls);
    assert_eq!(
        session.apply(Command::Fail(claim, Reason::Failed)).await,
        Err(Rejection::Stale)
    );
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn failed_expiration_keeps_the_deadline_and_writer_alive() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let mut session = Session::open(file.path()).await?;
    let request = queued(&session).await?;
    let RuntimeCommand::Collaboration(mut wake) = session.runtime.recv().await.unwrap() else {
        anyhow::bail!("missing answer wake")
    };
    let claimed = session.apply(Command::Claim(wake.work)).await.unwrap();
    let claim = attempt(claimed.clone());
    assert_eq!(claimed.progress.deadline, request.progress.deadline);
    assert!(claimed.progress.deadline.is_some());
    assert!(claimed.progress.calls.is_empty());

    // Arm after claim on this fixture's writer connection. The only pending
    // transition is this request's timeout. Signal from SQLite without reentry.
    let (rolled_back, rollback) = tokio::sync::oneshot::channel();
    session
        .store
        .run(move |db| {
            db.connection.execute_batch(
                "CREATE TEMP TRIGGER refuse_expiration BEFORE UPDATE ON collaboration_requests
                 WHEN json_extract(NEW.progress,'$.state.kind')='stopped'
                  AND json_extract(NEW.progress,'$.state.value')='TimedOut'
                 BEGIN SELECT RAISE(ABORT,'temporary expiry failure'); END;",
            )?;
            let mut signal = Some(rolled_back);
            db.connection.rollback_hook(Some(move || {
                if let Some(signal) = signal.take() {
                    let _ = signal.send(());
                }
            }));
            Ok(())
        })
        .await?;
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(601)).await;
    tokio::time::resume();
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        tokio::select! {
            result = rollback => result?,
            _ = wake.cancelled() => anyhow::bail!("expiry settled without rollback"),
        }
        assert_eq!(
            session.store.collaboration(request.id).await?.unwrap(),
            claimed
        );
        assert!(wake.stopped());
        assert_eq!(
            session.apply(Command::Reserve(claim)).await,
            Err(Rejection::Stopped(Reason::TimedOut))
        );
        session
            .store
            .run(|db| {
                db.connection.rollback_hook(None::<fn()>);
                db.connection
                    .execute_batch("DROP TRIGGER refuse_expiration")?;
                Ok(())
            })
            .await?;
        wake.cancelled().await;
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    let stopped = session.store.collaboration(request.id).await?.unwrap();
    assert_eq!(stopped.progress.state, State::Stopped(Reason::TimedOut));
    assert_eq!(stopped.progress.calls, request.progress.calls);
    session.close().await;
    Ok(())
}

#[tokio::test]
async fn a_queued_answer_times_out_without_an_idle_recipient_or_new_input() -> Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let mut session = Session::open(file.path()).await?;
    let request = queued(&session).await?;
    let RuntimeCommand::Collaboration(mut wake) = session.runtime.recv().await.unwrap() else {
        anyhow::bail!("missing answer wake")
    };
    assert_eq!(wake.work.request, request.id);
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(600)).await;
    wake.cancelled().await;
    assert_eq!(
        session
            .store
            .collaboration(request.id)
            .await?
            .unwrap()
            .progress
            .state,
        State::Stopped(Reason::TimedOut)
    );
    assert!(session.store.collaboration_queue().await?.is_empty());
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
            desktop: request.scope.policy.devices[0],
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
    let RuntimeCommand::Collaboration(wake) = restarted.runtime.recv().await.unwrap() else {
        anyhow::bail!("missing recovered collaboration")
    };
    assert_eq!(wake.work, queue[0]);
    assert!(restarted.runtime.try_recv().is_err());
    let repeat = restarted.origin(sender, recipient).await?;
    assert_ne!(
        restarted.apply(Command::Submit(repeat)).await.unwrap().id,
        receipt.id
    );
    restarted.close().await;
    Ok(())
}
