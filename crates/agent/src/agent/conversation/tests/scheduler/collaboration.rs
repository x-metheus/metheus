//! Real writer, foreground scheduler, local Responses wire and private Library.
use super::*;
use axum::{Json, Router, routing::post};
use metheus_daemon_core::{
    approvals::{LaterInstruction, RuleMatch},
    conversation_writer::ConversationWriter,
    recall::RecallScope,
    store::{
        Admission,
        collaboration::*,
        knowledge::{LibraryEvidence, SourceSelection, assets::Upload},
        schema,
    },
};
use metheus_protocol::library::{LibraryFilter, UploadTarget};
use serde_json::Value;
use tokio::sync::oneshot;

struct Session {
    fixture: Fixture,
    writer: ConversationWriter,
    worker: tokio::task::JoinHandle<()>,
    server: tokio::task::JoinHandle<()>,
    calls: mpsc::UnboundedReceiver<(Value, oneshot::Sender<String>)>,
    sender: Uuid,
    desktop: Uuid,
    action: UserMessageSource,
    turn: Uuid,
    _home: metheus_daemon_instance::LockedDaemonHome,
}

impl Session {
    async fn open() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (send, calls) = mpsc::unbounded_channel();
        let router = Router::new().route(
            "/responses",
            post(move |Json(body): Json<Value>| async move {
                let (reply, response) = oneshot::channel::<String>();
                send.send((body, reply)).unwrap();
                (
                    [("content-type", "text/event-stream")],
                    response.await.unwrap_or_default(),
                )
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let home = steer::RecoveryHome::new();
        let locked = metheus_daemon_instance::DaemonHome::at(home.db.parent().unwrap())
            .unwrap()
            .lock()
            .unwrap();
        let db = schema::open(&home.db).unwrap();
        let id = Uuid::new_v4();
        db.execute("INSERT INTO provider_configurations(id,name,base_url,model,api_key) VALUES (?1,'Local',?2,'gpt-4.1-mini','fixture-key')",rusqlite::params![id.as_bytes(),endpoint]).unwrap();
        db.execute(
            "INSERT INTO current_provider_configuration VALUES (1,?1)",
            [id.as_bytes()],
        )
        .unwrap();
        let store = home.open();
        store.recover_library_deletions(&locked).await.unwrap();
        let bot = store.create_bot("B".into()).await.unwrap().id;
        let sender = store.create_bot("A".into()).await.unwrap().id;
        db.execute(
            "UPDATE bots SET duties = 'Check the quorum' WHERE id=?1",
            [bot.as_bytes()],
        )
        .unwrap();
        let desktop = steer::DeviceSender::pair(&store, "Laptop").await.id;
        let input = MessageInput::Text {
            request_id: None,
            text: "Ask B about voting rights. Private sender history".into(),
            submissions: vec![],
        };
        let Admission::Accepted { message_id, .. } = store
            .accept_message(sender, input, Some(desktop), History::Live)
            .await
            .unwrap()
        else {
            panic!()
        };
        let turn = Uuid::new_v4();
        let action = UserMessageSource {
            bot: sender,
            message_id,
        };
        store
            .start_work(sender, turn, vec![action], vec![])
            .await
            .unwrap();
        let mut fixture = Fixture::from_store(home, store, bot);
        let (writer, commands) = conversation_writer::channel();
        let worker = tokio::spawn(conversation_writer::run(
            fixture.store.clone(),
            Arc::new(fixture.commands.clone()),
            NoPlanning,
            commands,
            Recall::start(&Handle::current(), None, fixture.store.clone()),
            Default::default(),
        ));
        fixture
            .rig
            .app
            .insert_resource(Writer(writer.clone()))
            .insert_resource(TokioRuntime(Handle::current()));
        Self {
            fixture,
            writer,
            worker,
            server,
            calls,
            sender,
            desktop,
            action,
            turn,
            _home: locked,
        }
    }

    async fn document(&self, name: &str, text: &str) -> Uuid {
        let owner = self.fixture.store.knowledge_index(self.fixture.bot);
        let upload = Upload {
            target: UploadTarget::Library,
            key: Uuid::new_v4(),
            filename: name.into(),
            media_type: None,
        };
        let receipt = owner
            .upload(
                upload,
                futures::stream::iter([Ok::<_, ()>(text.as_bytes().to_vec())]),
            )
            .await
            .unwrap();
        let id = receipt.document_id.unwrap();
        timeout(Duration::from_secs(10), async {
            while owner
                .read_chunks(
                    id,
                    None,
                    metheus_daemon_core::store::knowledge::ReadTarget::Start,
                )
                .await
                .unwrap()
                .is_none()
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        id
    }

    async fn queue(&self, document: Option<Uuid>) -> Uuid {
        let store = &self.fixture.store;
        let recipient = self.fixture.bot;
        let source = if let Some(doc) = document {
            let evidence = LibraryEvidence::default();
            let found = store
                .search_library_provenance(
                    RecallScope {
                        bot_id: self.sender,
                        through: self.action.message_id,
                    },
                    "vote",
                    LibraryFilter::All,
                    &evidence,
                )
                .await
                .unwrap();
            let marker = found["hits"][0]["source_link"].as_str().unwrap();
            let link = Uuid::parse_str(
                marker
                    .trim_start_matches("[[source:")
                    .trim_end_matches("]]"),
            )
            .unwrap();
            let observed = store
                .collaboration_source(
                    self.sender,
                    recipient,
                    SourceSelection::Live {
                        evidence,
                        link,
                        authored_owner: None,
                    },
                )
                .await
                .unwrap()
                .unwrap();
            assert_eq!(observed.document_id(), doc);
            Some(observed)
        } else {
            None
        };
        let root = Root {
            turn: self.turn,
            action: self.action,
            authored: vec![self.action],
        };
        let question = Question {
            recipient,
            task: "Explain the voting changes".into(),
            output: Output::Answer,
            source,
        };
        let Start::Review(mut review) = self
            .writer
            .begin_collaboration(root, question)
            .await
            .unwrap()
            .unwrap()
        else {
            panic!()
        };
        let claim = review.take_claim().unwrap();
        let command = review.finish(Assessment {
            intent: Intent::Direct {
                message_id: self.action.message_id,
                quote: "Ask B".into(),
            },
            later_instruction: LaterInstruction::NoConflict,
            always_ask: RuleMatch::NoMatch,
        });
        let request = claim.settle(command).await.unwrap().unwrap();
        assert_eq!(request.progress.state, State::Queued(Phase::Answer));
        request.id
    }

    async fn request(&self, id: Uuid) -> Request {
        self.fixture.store.collaboration(id).await.unwrap().unwrap()
    }

    async fn wait_for(&self, id: Uuid, state: State) -> Request {
        timeout(Duration::from_secs(5), async {
            let mut changes = self.fixture.store.watch_events();
            loop {
                let request = self.request(id).await;
                if request.progress.state == state {
                    return request;
                }
                changes.changed().await.unwrap();
            }
        })
        .await
        .unwrap()
    }

    async fn close(self) {
        self.writer.drain();
        self.worker.await.unwrap();
        self.server.abort();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelling_a_reserved_answer_drops_the_stream_and_keeps_the_charge() {
    let mut session = Session::open().await;
    let id = session.queue(None).await;
    session.fixture.rig.app.update();
    let (_, mut release) = timeout(Duration::from_secs(5), session.calls.recv())
        .await
        .unwrap()
        .unwrap();
    let paid = session.request(id).await;
    let stopped = session
        .writer
        .collaboration_action(
            session.desktop,
            session.sender,
            id,
            paid.version,
            Action::Cancel,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stopped.progress.state, State::Stopped(Reason::Cancelled));
    assert_eq!(stopped.progress.calls, paid.progress.calls);
    timeout(Duration::from_secs(5), release.closed())
        .await
        .unwrap();
    session.fixture.card(88);
    session.fixture.rig.app.update();
    assert_eq!(session.fixture.inputs(), [88]);
    assert!(session.request(id).await.progress.answer.is_none());
    session.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn disconnect_is_uncertain_and_cannot_requeue_or_resend() {
    let mut session = Session::open().await;
    let id = session.queue(None).await;
    session.fixture.rig.app.update();
    let (_, release) = timeout(Duration::from_secs(5), session.calls.recv())
        .await
        .unwrap()
        .unwrap();
    drop(release);
    let stopped = session
        .wait_for(id, State::Stopped(Reason::Uncertain))
        .await;
    assert_eq!(stopped.progress.calls.len(), 2);
    assert!(
        session
            .fixture
            .store
            .collaboration_queue()
            .await
            .unwrap()
            .is_empty()
    );
    session.fixture.rig.app.update();
    assert!(session.calls.try_recv().is_err());
    session.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changing_models_before_the_foreground_slot_is_free_prevents_dispatch() {
    let mut session = Session::open().await;
    session.fixture.card(1);
    session.fixture.rig.app.update();
    let id = session.queue(None).await;
    session.fixture.rig.app.update();
    session.fixture.configure("gpt-4o").await;
    session.fixture.finish();
    let request = session
        .wait_for(id, State::Stopped(Reason::ModelChanged))
        .await;
    assert_eq!(request.progress.calls.len(), 1);
    assert!(session.calls.try_recv().is_err());
    session.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reference_outside_the_supplied_passages_fails_without_publication() {
    let mut session = Session::open().await;
    let doc = session
        .document("vote.md", "A change to quorum requirements")
        .await;
    let id = session.queue(Some(doc)).await;
    session.fixture.rig.app.update();
    let (_, release) = timeout(Duration::from_secs(5), session.calls.recv())
        .await
        .unwrap()
        .unwrap();
    release
        .send(completion(
            r#"{"answer":"Unverified statement","references":[2]}"#,
        ))
        .unwrap();
    let rejected = session.wait_for(id, State::Stopped(Reason::Failed)).await;
    assert!(rejected.progress.answer.is_none());
    assert!(session.calls.try_recv().is_err());
    session.close().await;
}

fn completion(text: &str) -> String {
    let frame = json!({"type":"response.completed","response":{"id":"resp_demo","object":"response","created_at":1,"status":"completed","model":"gpt-4.1-mini",
        "output":[{"type":"message","id":"msg_demo","role":"assistant","status":"completed","content":[{"type":"output_text","annotations":[],"text":text}]}],
        "usage":{"input_tokens":101,"output_tokens":21,"total_tokens":122}}});
    format!("data: {frame}\n\n")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn busy_recipient_answers_once_from_the_selected_revision_then_releases_chat() {
    let mut session = Session::open().await;
    let doc = session
        .document("vote.md", "Voting requires a majority of all shareholders.")
        .await;
    session.document("other.md", "Unrelated business").await;
    session.fixture.send(session.fixture.request(81));
    session.fixture.rig.app.update();
    let id = session.queue(Some(doc)).await;
    // The later chat must not steer the earlier turn across a queued Answer.
    session.fixture.send(session.fixture.request(82));
    session.fixture.rig.app.update();
    assert_eq!(
        session.request(id).await.progress.state,
        State::Queued(Phase::Answer)
    );
    session.fixture.finish();
    let (body, release) = timeout(Duration::from_secs(5), session.calls.recv())
        .await
        .unwrap()
        .unwrap();
    let request = session.request(id).await;
    assert_eq!(request.progress.calls.len(), 2);
    assert_eq!(request.progress.calls[1].attempt.phase, Phase::Answer);
    assert_eq!(body["model"], "gpt-4.1-mini");
    assert_eq!(body["max_output_tokens"], 1536);
    assert_eq!(body["store"], false);
    assert!(body.get("tools").is_none());
    let wire = body.to_string();
    for expected in [
        "Check the quorum",
        "Voting requires a majority",
        "Explain the voting changes",
    ] {
        assert!(wire.contains(expected), "{wire}");
    }
    for excluded in [
        "Unrelated business",
        "Private sender history",
        "Label 81",
        "fixture-key",
        "fixture_write",
    ] {
        assert!(!wire.contains(excluded));
    }
    session.fixture.send(session.fixture.request(83));
    session.fixture.rig.app.update();
    assert!(
        session
            .fixture
            .rig
            .app
            .world()
            .get::<ActiveTurn>(session.fixture.rig.root)
            .is_none()
    );
    release
        .send(completion(
            r#"{"answer":"A majority must vote in favor.","references":[1]}"#,
        ))
        .unwrap();
    timeout(Duration::from_secs(5), async {
        loop {
            session.fixture.rig.app.update();
            if session
                .fixture
                .rig
                .app
                .world()
                .get::<ActiveTurn>(session.fixture.rig.root)
                .is_some()
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(session.fixture.inputs(), [82, 83]);
    // A's originating turn is still busy. Delivery is durable, narration waits.
    let request = session.wait_for(id, State::Queued(Phase::Report)).await;
    assert!(request.progress.delivered_at.is_some());
    assert_eq!(request.progress.calls.len(), 2);
    let answer = request.progress.answer.unwrap().answer;
    assert_eq!(answer.text, "A majority must vote in favor.");
    assert_eq!(answer.citations[0].document_id, doc);
    assert_eq!(answer.citations[0].bot_id, session.fixture.bot);
    assert_eq!(
        answer.citations[0].document_revision,
        request.scope.source.unwrap().revision
    );
    assert!(session.calls.try_recv().is_err());
    session.close().await;
}
