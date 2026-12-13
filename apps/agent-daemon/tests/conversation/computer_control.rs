use super::{
    BOOTSTRAP_KEY, DEADLINE, Daemon, MODEL, Provider, ReplyStream, bot_id, host_tools::pair,
    http_client, unauthenticated_client,
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    sync::mpsc,
    time::timeout,
};
use uuid::Uuid;

mod application;
mod browser_control;
pub(crate) mod help;
mod scheduled_control;

type Screens = Arc<Mutex<HashMap<String, Value>>>;
struct Request(Value, UnixStream, Screens);

impl Request {
    async fn reply(mut self, fields: Value) {
        let mut reply = json!({"version":1,"bot":self.0["bot"]});
        reply
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        if self.0["op"] == "resume" || self.0["op"] == "stop" {
            let status = if self.0["op"] == "resume" && reply["status"] == "available" {
                "available"
            } else {
                "paused"
            };
            self.2.lock().unwrap().insert(
                self.0["bot"].as_str().unwrap().to_owned(),
                json!({"status":status,"revision":self.0["next_revision"]}),
            );
        }
        let _ = self.1.write_all(format!("{reply}\n").as_bytes()).await;
    }

    // Model an executor that checks ownership again at actual delivery, after
    // an outstanding input operation has been released by the test.
    async fn deliver(self) -> Option<String> {
        let revision = self.0["revision"].clone();
        let text = {
            let screens = self.2.lock().unwrap();
            let screen = &screens[self.0["bot"].as_str().unwrap()];
            (screen["status"] == "paused" && screen["revision"] == revision)
                .then(|| self.0["text"].as_str().unwrap().to_owned())
        };
        let status = if text.is_some() {
            "delivered"
        } else {
            "temporarily_unavailable"
        };
        self.reply(json!({"status":status,"revision":revision}))
            .await;
        text
    }

    async fn windows(self, title: &str) {
        let revision = self.0["revision"].clone();
        self.reply(json!({"status":"available","revision":revision,"windows":[title]}))
            .await;
    }

    async fn stopped(self) {
        let revision = self.0["next_revision"].clone();
        self.reply(json!({"status":"stopped","revision":revision,"input_idle":true,"observation_idle":true,"cleanup_complete":true,"target_verified":true})).await;
    }
}

struct Executor {
    screens: Screens,
    incoming: mpsc::Receiver<Request>,
    help_leases: mpsc::Receiver<UnixStream>,
    submissions: Arc<Mutex<Vec<Value>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Executor {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Executor {
    fn start(path: &Path) -> Self {
        let listener = UnixListener::bind(path).unwrap();
        let (tx, incoming) = mpsc::channel(32);
        let (leases, help_leases) = mpsc::channel(8);
        let registry = Screens::default();
        let screens = registry.clone();
        let submissions = Arc::new(Mutex::new(Vec::new()));
        let received = submissions.clone();
        let task = tokio::spawn(async move {
            loop {
                let (socket, _) = listener.accept().await.unwrap();
                let mut socket = BufReader::new(socket);
                let mut line = String::new();
                if socket.read_line(&mut line).await.unwrap() == 0 {
                    continue;
                }
                let request = Request(
                    serde_json::from_str(&line).unwrap(),
                    socket.into_inner(),
                    screens.clone(),
                );
                let bot = request.0["bot"].as_str().unwrap().to_owned();
                let current = screens
                    .lock()
                    .unwrap()
                    .entry(bot)
                    .or_insert_with(|| json!({"status":"available","revision":Uuid::new_v4(),"screen":"active"}))
                    .clone();
                if request.0["op"] == "retain" && request.0["kind"] == "help" {
                    assert_eq!(request.0["stream"], true);
                    assert_eq!(request.0["revision"], current["revision"]);
                    let mut reply = current;
                    reply["version"] = json!(1);
                    reply["bot"] = request.0["bot"].clone();
                    let mut socket = request.1;
                    socket
                        .write_all(format!("{reply}\n").as_bytes())
                        .await
                        .unwrap();
                    leases.send(socket).await.unwrap();
                } else if request.0["op"] == "probe" {
                    let mut capabilities = current;
                    if capabilities["device"] != request.0["device"] {
                        capabilities.as_object_mut().unwrap().remove("request");
                    }
                    capabilities["application"] = json!(true);
                    capabilities["browser_actions"] = json!(true);
                    request.reply(capabilities).await;
                } else {
                    assert_eq!(request.0["revision"], current["revision"]);
                    if matches!(
                        request.0["op"].as_str(),
                        Some("web_click" | "web_upload" | "click")
                    ) {
                        received.lock().unwrap().push(request.0.clone());
                    }
                    tx.send(request).await.unwrap();
                }
            }
        });
        Self {
            screens: registry,
            submissions,
            incoming,
            help_leases,
            task,
        }
    }

    async fn expect(&mut self, bot: &str, op: &str) -> Request {
        let request = timeout(DEADLINE, self.incoming.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(request.0["bot"], bot);
        assert_eq!(request.0["op"], op);
        request
    }
}

async fn start(dir: &Path, provider: &Provider) -> Daemon {
    Daemon::launch(command(dir, provider)).await
}

fn command(dir: &Path, provider: &Provider) -> std::process::Command {
    let mut command = Daemon::command(&dir.join("conversation/.metheus/metheus.sqlite3"), provider);
    command
        .env("METHEUS_AGENT_MODEL", MODEL)
        .env("OPENAI_API_KEY", BOOTSTRAP_KEY)
        .env("METHEUS_BOT_COMPUTER", "official")
        .env("METHEUS_BOT_COMPUTER_SOCKET", dir.join("executor.sock"));
    command
}

struct Control {
    url: String,
    token: String,
    events: ReplyStream,
    state: Value,
}

impl Control {
    async fn open(daemon: &Daemon, bot: &str, token: &str) -> Self {
        Self::subscribe(daemon, bot, token, "control").await
    }

    async fn subscribe(daemon: &Daemon, bot: &str, token: &str, route: &str) -> Self {
        let url = format!("{}/bots/{bot}/computer/control", daemon.url);
        let mut events = ReplyStream::new(
            http_client()
                .get(format!("{}/bots/{bot}/computer/{route}", daemon.url))
                .bearer_auth(token)
                .send()
                .await
                .unwrap(),
        );
        let state = events.expect("control").await;
        Self {
            url,
            token: token.to_owned(),
            events,
            state,
        }
    }

    async fn change(&self, action: &str) -> StatusCode {
        let mut body = json!({"connection":self.state["connection"],"revision":self.state["revision"],"action":action});
        if action == "input" {
            body["text"] = json!("synthetic");
        }
        http_client()
            .post(&self.url)
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .unwrap()
            .status()
    }

    async fn takeover(&mut self, executor: &mut Executor, bot: &str) {
        assert_eq!(self.change("takeover").await, StatusCode::ACCEPTED);
        self.expect("stopping").await;
        executor.expect(bot, "stop").await.stopped().await;
        self.expect("controlled").await;
    }

    async fn reopen_lost(&mut self, executor: &mut Executor, bot: &str) -> Request {
        assert_eq!(self.change("takeover").await, StatusCode::ACCEPTED);
        self.expect("stopping").await;
        executor
            .expect(bot, "stop")
            .await
            .reply(json!({"status":"temporarily_unavailable","screen":"lost"}))
            .await;
        self.expect("failed_to_stop").await;
        assert_eq!(self.state["reason"], "screen_lost");
        assert_eq!(self.change("input").await, StatusCode::CONFLICT);
        assert_eq!(self.change("reopen").await, StatusCode::ACCEPTED);
        self.expect("stopping").await;
        executor.expect(bot, "open").await
    }

    async fn queue_reopen(&mut self, executor: &mut Executor, bot: &str) -> Value {
        let open = self.reopen_lost(executor, bot).await;
        let revision = open.0["revision"].clone();
        let queued = json!({"status":"paused","revision":revision,"screen":"queued","reason":"screen_limit"});
        executor
            .screens
            .lock()
            .unwrap()
            .insert(bot.into(), queued.clone());
        open.reply(queued).await;
        self.expect("stopping").await;
        assert_eq!(self.state["reason"], "screen_limit");
        revision
    }

    async fn handback(&mut self, executor: &mut Executor, bot: &str) {
        assert_eq!(self.change("handback").await, StatusCode::ACCEPTED);
        self.expect("handing_back").await;
        let resume = executor.expect(bot, "resume").await;
        let revision = resume.0["next_revision"].clone();
        resume
            .reply(json!({"status":"available","revision":revision}))
            .await;
        self.expect("running").await;
    }

    async fn expect(&mut self, status: &str) {
        self.state = self.events.until("control").await;
        assert_eq!(self.state["status"], status, "{}", self.state);
    }
}

#[tokio::test]
async fn screen_open_requires_a_paired_device_and_only_targets_the_requested_bot() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "viewer").await;
    let url = format!("{}/bots/{id}/computer/open", daemon.url);
    assert_eq!(
        client.post(&url).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let missing = format!("{}/bots/{}/computer/open", daemon.url, Uuid::new_v4());
    assert_eq!(
        client
            .post(missing)
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let (response, ()) = tokio::join!(client.post(url).bearer_auth(&token).send(), async {
        let open = executor.expect(id, "open").await;
        let revision = open.0["revision"].clone();
        open.reply(json!({"status":"available","revision":revision,"screen":"active"}))
            .await;
    });
    assert_eq!(
        response.unwrap().json::<Value>().await.unwrap(),
        json!({"botComputer":"available","screen":"active"})
    );
    daemon.stop().await;
}

#[tokio::test]
async fn queued_open_cancellation_is_bound_to_the_paired_device_request_and_revision() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let owner = pair(&daemon, &client, "owner").await;
    let other = pair(&daemon, &client, "other").await;
    let url = format!("{}/bots/{id}/computer", daemon.url);
    let (response, open) = tokio::join!(
        client
            .post(format!("{url}/open"))
            .bearer_auth(&owner)
            .send(),
        async {
            let open = executor.expect(id, "open").await;
            let args = open.0.clone();
            open.reply(json!({"status":"available","screen":"queued","revision":args["revision"],"request":args["request"]})).await;
            args
        }
    );
    let queued = response.unwrap().json::<Value>().await.unwrap();
    assert!(queued["queue"]["request"].is_string(), "{queued}");
    let ticket = json!({"request":open["request"],"revision":open["revision"]});
    assert_eq!(queued["queue"], ticket);
    assert!(open["device"].is_string());
    // The caller may never receive the open response. A read-only status
    // request recovers that exact ticket only for the requesting device.
    executor.screens.lock().unwrap().insert(
        id.into(),
        json!({
            "status":"available", "screen":"queued", "revision":open["revision"],
            "request":open["request"], "device":open["device"]
        }),
    );
    for token in [&other, &owner] {
        let capabilities = client
            .get(format!("{}/bots/{id}/capabilities", daemon.url))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        let mut expected = json!({"botComputer":"available", "screen":"queued"});
        if token == &owner {
            expected["queue"] = ticket.clone();
        }
        assert_eq!(capabilities, expected);
    }
    for (token, accepted) in [(&other, false), (&owner, true), (&owner, false)] {
        let (reply, expected) = tokio::join!(
            client
                .post(format!("{url}/cancel"))
                .bearer_auth(token)
                .json(&ticket)
                .send(),
            async {
                let cancel = executor.expect(id, "cancel_open").await;
                assert_eq!(cancel.0["request"], open["request"]);
                assert_eq!(cancel.0["device"] == open["device"], token == &owner);
                if accepted {
                    cancel.reply(json!({"status":"available","screen":"idle","revision":Uuid::new_v4(),"cancelled":true})).await;
                    StatusCode::NO_CONTENT
                } else {
                    cancel
                        .reply(json!({"status":"temporarily_unavailable"}))
                        .await;
                    StatusCode::CONFLICT
                }
            }
        );
        assert_eq!(reply.unwrap().status(), expected);
    }
}

#[tokio::test]
async fn live_view_is_paired_read_only_and_revocation_closes_the_lease() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "viewer").await;
    let url = format!("{}/bots/{id}/computer/watch", daemon.url);
    assert_eq!(
        client.get(&url).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let mut view = ReplyStream::new(client.get(&url).bearer_auth(&token).send().await.unwrap());
    let Request(retain, socket, _) = executor.expect(id, "retain").await;
    assert_eq!(retain["kind"], "viewer");
    assert_eq!(retain["stream"], true);
    let mut socket = BufReader::new(socket);
    let mut reply = json!({"version":1,"bot":id,"revision":retain["revision"],"status":"available","screen":"active"});
    socket
        .write_all(format!("{reply}\n").as_bytes())
        .await
        .unwrap();
    let mut line = String::new();
    socket.read_line(&mut line).await.unwrap();
    let frame: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(frame["op"], "frame");
    assert_eq!(frame["lease"], retain["lease"]);
    assert_eq!(frame["revision"], retain["revision"]);
    reply["jpeg"] = json!(test_jpeg(1280, 800));
    socket
        .write_all(format!("{reply}\n").as_bytes())
        .await
        .unwrap();
    assert_eq!(view.until("frame").await, json!({"jpeg":reply["jpeg"]}));
    line.clear();
    socket.read_line(&mut line).await.unwrap();
    socket
        .write_all(format!("{reply}\n").as_bytes())
        .await
        .unwrap();
    assert_eq!(view.expect("unchanged").await, json!({}));
    let control = Control::open(&daemon, id, &token).await;
    assert_eq!(control.state["status"], "running");
    assert_eq!(control.change("input").await, StatusCode::CONFLICT);
    for action in ["keyboard", "pointer", "clipboard"] {
        let response = client
            .post(&url)
            .bearer_auth(&token)
            .json(&json!({"action":action,"text":"fixture"}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    }
    line.clear();
    socket.read_line(&mut line).await.unwrap();
    let devices = format!("{}/api/devices/paired", daemon.url);
    let paired: Value = client
        .get(&devices)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let device = paired["devices"][0]["id"].as_str().unwrap();
    client
        .post(format!("{devices}/{device}/revoke"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(timeout(DEADLINE, view.next()).await.unwrap().is_none());
    assert_eq!(
        timeout(DEADLINE, socket.read_line(&mut line))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    daemon.stop().await;
}

#[tokio::test]
async fn cancelling_a_pending_view_and_taking_control_close_only_their_own_viewer_sockets() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "viewer").await;
    let url = format!("{}/bots/{id}/computer/watch", daemon.url);
    let open = || client.get(&url).bearer_auth(&token).send();
    let cancelled = ReplyStream::new(open().await.unwrap());
    let Request(first, mut pending, _) = executor.expect(id, "retain").await;
    let mut active = ReplyStream::new(open().await.unwrap());
    let Request(second, socket, _) = executor.expect(id, "retain").await;
    assert_ne!(first["lease"], second["lease"]);
    drop(cancelled);
    let mut byte = [0];
    assert_eq!(
        timeout(
            DEADLINE,
            tokio::io::AsyncReadExt::read(&mut pending, &mut byte)
        )
        .await
        .unwrap()
        .unwrap(),
        0
    );
    let mut socket = BufReader::new(socket);
    let reply = json!({"version":1,"bot":id,"revision":second["revision"],"status":"available","screen":"active"});
    socket
        .write_all(format!("{reply}\n").as_bytes())
        .await
        .unwrap();
    let mut line = String::new();
    socket.read_line(&mut line).await.unwrap();
    assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["op"], "frame");
    let mut control = Control::open(&daemon, id, &token).await;
    control.takeover(&mut executor, id).await;
    assert!(timeout(DEADLINE, active.next()).await.unwrap().is_none());
    assert_eq!(
        timeout(DEADLINE, socket.read_line(&mut line))
            .await
            .unwrap()
            .unwrap(),
        0
    );
    daemon.stop().await;
}

fn test_thumbnail() -> String {
    test_jpeg(320, 200)
}

fn test_jpeg(width: u32, height: u32) -> String {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut bytes)
        .encode_image(&image::RgbImage::new(width, height))
        .unwrap();
    STANDARD.encode(bytes)
}

#[tokio::test]
async fn screen_thumbnail_requires_the_current_owner_and_is_discarded_on_takeover() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "viewer").await;
    let url = format!("{}/bots/{id}/computer/thumbnail", daemon.url);
    assert_eq!(
        client.get(&url).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let mut control = Control::open(&daemon, id, &token).await;
    let thumbnail = || client.get(&url).bearer_auth(&token).send();
    let jpeg = test_thumbnail();
    for change in [
        json!({}),
        json!({"bot":Uuid::new_v4()}),
        json!({"revision":Uuid::new_v4()}),
        json!({"screen":"lost"}),
        json!({"jpeg":"invalid"}),
        json!({"jpeg":"A".repeat(62 * 1024)}),
    ] {
        let (response, ()) = tokio::join!(thumbnail(), async {
            let frame = executor.expect(id, "thumbnail").await;
            let mut result = json!({"status":"available", "screen":"active", "revision":frame.0["revision"], "jpeg":jpeg});
            result
                .as_object_mut()
                .unwrap()
                .extend(change.as_object().unwrap().clone());
            frame.reply(result).await;
        });
        let body = response.unwrap().json::<Value>().await.unwrap();
        if change == json!({}) {
            assert_eq!(body, json!({"botComputer":"available","jpeg":jpeg}));
        } else {
            assert_eq!(body, json!({"botComputer":"temporarily_unavailable"}));
        }
    }
    let (late, ()) = tokio::join!(thumbnail(), async {
        let frame = executor.expect(id, "thumbnail").await;
        let revision = frame.0["revision"].clone();
        control.takeover(&mut executor, id).await;
        frame
            .reply(json!({"status":"available","screen":"active","revision":revision,"jpeg":jpeg}))
            .await;
    });
    for response in [
        late,
        thumbnail().await,
        client
            .post(format!("{}/bots/{id}/computer/open", daemon.url))
            .bearer_auth(&token)
            .send()
            .await,
    ] {
        assert_eq!(
            response.unwrap().json::<Value>().await.unwrap(),
            json!({"botComputer":"paused"})
        );
    }
    let timeline = client
        .get(format!("{}/bots/{id}", daemon.url))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(timeline["items"], json!([]));
    control.handback(&mut executor, id).await;
    daemon.stop().await;
}

#[tokio::test]
async fn revocation_during_a_thumbnail_discards_the_in_flight_frame() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "viewer").await;
    let devices = format!("{}/api/devices/paired", daemon.url);
    let paired: Value = client
        .get(&devices)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let device = paired["devices"][0]["id"].as_str().unwrap();
    let url = format!("{}/bots/{id}/computer/thumbnail", daemon.url);
    let (response, ()) = tokio::join!(client.get(url).bearer_auth(token).send(), async {
        let frame = executor.expect(id, "thumbnail").await;
        let revision = frame.0["revision"].clone();
        client
            .post(format!("{devices}/{device}/revoke"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        frame.reply(json!({"status":"available", "screen":"active", "revision":revision, "jpeg":test_thumbnail()})).await;
    });
    assert_eq!(response.unwrap().status(), StatusCode::UNAUTHORIZED);
    daemon.stop().await;
}

#[tokio::test]
async fn controller_frames_follow_only_the_granted_connection_until_handback() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    let mut owner = Control::subscribe(&daemon, id, &token, "controller").await;
    let mut other = Control::subscribe(&daemon, id, &token, "controller").await;
    assert_eq!(owner.change("takeover").await, StatusCode::ACCEPTED);
    owner.expect("stopping").await;
    other.expect("stopping").await;
    executor.expect(id, "stop").await.stopped().await;
    owner.expect("controlled").await;
    other.expect("controlled").await;
    assert_eq!(other.state["controller"], false);
    let jpeg = test_jpeg(1280, 800);
    let revision = &owner.state["revision"];
    let frame = executor.expect(id, "control_frame").await;
    assert_eq!(&frame.0["revision"], revision);
    frame
        .reply(json!({"status":"control_frame","jpeg":jpeg,"revision":revision}))
        .await;
    assert_eq!(owner.events.expect("frame").await, json!({"jpeg":jpeg}));
    let late = executor.expect(id, "control_frame").await;
    assert_eq!(owner.change("handback").await, StatusCode::ACCEPTED);
    late.reply(json!({"status":"control_frame","jpeg":jpeg,"revision":revision}))
        .await;
    for session in [&mut owner, &mut other] {
        assert_eq!(
            session.events.expect("control").await["status"],
            "handing_back"
        );
    }
    executor.expect(id, "resume").await;
    daemon.stop().await;
}

#[tokio::test]
async fn only_a_live_grant_can_deliver_pointer_wheel_and_keyboard_events() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    let other = pair(&daemon, &client, "second").await;
    let mut owner = Control::open(&daemon, id, &token).await;
    let url = owner.url.clone();
    let send = async |token: &str, state: &Value, event: &Value| {
        client.post(&url).bearer_auth(token).json(&json!({
            "connection":state["connection"], "revision":state["revision"], "action":"event", "event":event,
        })).send().await.unwrap().status()
    };
    let key = json!({"kind":"key", "code":"ControlLeft", "pressed":true});
    assert_eq!(send(&token, &owner.state, &key).await, StatusCode::CONFLICT);
    owner.takeover(&mut executor, id).await;
    assert_eq!(send(&other, &owner.state, &key).await, StatusCode::CONFLICT);
    assert!(
        send(
            &token,
            &owner.state,
            &json!({"kind":"move","x":1280,"y":10})
        )
        .await
        .is_client_error()
    );
    for event in [
        key.clone(),
        json!({"kind":"button","x":1279,"y":799,"button":1,"pressed":true}),
        json!({"kind":"wheel","x":12,"y":30,"dx":0,"dy":-1}),
    ] {
        let (status, ()) = tokio::join!(send(&token, &owner.state, &event), async {
            let input = executor.expect(id, "input").await;
            assert_eq!(input.0["event"], event);
            input
                .reply(json!({"status":"delivered","revision":owner.state["revision"]}))
                .await;
        });
        assert_eq!(status, StatusCode::NO_CONTENT);
    }
    let stale = owner.state.clone();
    owner.handback(&mut executor, id).await;
    owner.takeover(&mut executor, id).await;
    assert_eq!(send(&token, &stale, &key).await, StatusCode::CONFLICT);
    daemon.stop().await;
}

#[tokio::test]
async fn takeover_waits_for_cleanup_and_rejects_early_or_stale_input() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    let mut session = Control::open(&daemon, id, &token).await;
    assert_eq!(
        unauthenticated_client()
            .get(&session.url)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(session.state["status"], "running");
    assert_eq!(session.change("takeover").await, StatusCode::ACCEPTED);
    assert_eq!(session.change("takeover").await, StatusCode::CONFLICT);
    session.expect("stopping").await;
    let stop = executor.expect(id, "stop").await;
    assert_eq!(session.change("input").await, StatusCode::CONFLICT);
    stop.stopped().await;
    session.expect("controlled").await;
    let other = Control::open(&daemon, id, &token).await;
    assert_eq!(other.change("input").await, StatusCode::CONFLICT);
    assert_eq!(other.change("handback").await, StatusCode::CONFLICT);
    let (status, ()) = tokio::join!(session.change("input"), async {
        let input = executor.expect(id, "input").await;
        assert_eq!(input.deliver().await.as_deref(), Some("synthetic"));
    });
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(session.change("handback").await, StatusCode::ACCEPTED);
    assert_eq!(session.change("input").await, StatusCode::CONFLICT);
    session.expect("handing_back").await;
    let resume = executor.expect(id, "resume").await;
    let revision = resume.0["next_revision"].clone();
    resume
        .reply(json!({"status":"available","revision":revision}))
        .await;
    session.expect("running").await;
    assert_eq!(other.change("takeover").await, StatusCode::CONFLICT);
    daemon.stop().await;
}

async fn capability(daemon: &Daemon, bot: &str) -> Value {
    let body: Value = http_client()
        .get(format!("{}/bots/{bot}/capabilities", daemon.url))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    body["botComputer"].clone()
}

#[tokio::test]
async fn losing_the_desktop_during_handback_keeps_the_pause_until_explicit_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    let mut session = Control::open(&daemon, id, &token).await;
    session.takeover(&mut executor, id).await;
    let (one, two) = tokio::join!(session.change("handback"), session.change("handback"));
    assert!([one, two].contains(&StatusCode::ACCEPTED));
    assert!([one, two].contains(&StatusCode::CONFLICT));
    session.expect("handing_back").await;
    executor
        .expect(id, "resume")
        .await
        .reply(json!({"status":"temporarily_unavailable","screen":"lost"}))
        .await;
    session.expect("failed_to_stop").await;
    assert_eq!(session.state["reason"], "screen_lost");
    assert_eq!(capability(&daemon, id).await, "paused");
    assert_eq!(session.change("handback").await, StatusCode::CONFLICT);
    assert_eq!(session.change("reopen").await, StatusCode::ACCEPTED);
    session.expect("stopping").await;
    let open = executor.expect(id, "open").await;
    let revision = open.0["revision"].clone();
    open.reply(json!({"status":"paused", "revision":revision, "screen":"active"}))
        .await;
    executor.expect(id, "stop").await.stopped().await;
    session.expect("controlled").await;
    session.handback(&mut executor, id).await;
    daemon.stop().await;
}

#[tokio::test]
async fn lost_desktop_requires_explicit_reopen_and_a_new_stop_before_input() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    let mut session = Control::open(&daemon, id, &token).await;
    let open = session.reopen_lost(&mut executor, id).await;
    let revision = open.0["revision"].clone();
    open.reply(json!({"status":"paused", "revision":revision, "screen":"active"}))
        .await;
    let stop = executor.expect(id, "stop").await;
    assert_eq!(session.change("input").await, StatusCode::CONFLICT);
    stop.stopped().await;
    session.expect("controlled").await;
    session.handback(&mut executor, id).await;
    daemon.stop().await;
}

#[tokio::test]
async fn queued_reopen_waits_for_admission_and_a_fresh_stop_without_replaying_open() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    let mut session = Control::open(&daemon, id, &token).await;
    let revision = session.queue_reopen(&mut executor, id).await;
    assert_eq!(capability(&daemon, id).await, "paused");
    for action in ["input", "takeover", "reopen", "handback"] {
        assert_eq!(session.change(action).await, StatusCode::CONFLICT);
    }
    let other = Control::open(&daemon, id, &token).await;
    assert_eq!(other.state["reason"], "screen_limit");
    executor.screens.lock().unwrap().insert(
        id.into(),
        json!({"status":"paused","revision":revision,"screen":"active"}),
    );
    let stop = executor.expect(id, "stop").await;
    assert_eq!(session.change("input").await, StatusCode::CONFLICT);
    stop.stopped().await;
    session.expect("controlled").await;
    assert!(session.state["reason"].is_null());
    assert_eq!(session.state["controller"], true);
    assert_eq!(other.change("input").await, StatusCode::CONFLICT);
    session.handback(&mut executor, id).await;
    daemon.stop().await;
}

#[tokio::test]
async fn disconnect_cancels_only_the_pending_reopen_even_with_another_subscriber() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    let mut owner = Control::open(&daemon, id, &token).await;
    let revision = owner.queue_reopen(&mut executor, id).await;
    let mut observer = Control::open(&daemon, id, &token).await;
    assert_eq!(observer.state["controller"], false);
    drop(owner);
    let cancel = executor.expect(id, "cancel").await;
    assert_eq!(cancel.0["revision"], revision);
    let lost = json!({"status":"paused","revision":Uuid::new_v4(),"screen":"lost"});
    executor
        .screens
        .lock()
        .unwrap()
        .insert(id.into(), lost.clone());
    observer.expect("stopping").await;
    cancel.reply(lost).await;
    observer.expect("failed_to_stop").await;
    assert_eq!(observer.state["reason"], "screen_lost");
    assert_eq!(observer.change("input").await, StatusCode::CONFLICT);
    assert_eq!(capability(&daemon, id).await, "paused");
    daemon.stop().await;
}

#[tokio::test]
async fn admission_racing_disconnect_cannot_transfer_control_to_a_new_connection() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    let mut owner = Control::open(&daemon, id, &token).await;
    let revision = owner.queue_reopen(&mut executor, id).await;
    drop(owner);
    let cancel = executor.expect(id, "cancel").await;
    let mut next = Control::open(&daemon, id, &token).await;
    executor.screens.lock().unwrap().insert(
        id.into(),
        json!({"status":"paused","revision":revision,"screen":"active"}),
    );
    cancel
        .reply(json!({"status":"temporarily_unavailable"}))
        .await;
    executor.expect(id, "stop").await.stopped().await;
    next.expect("paused").await;
    assert_eq!(next.state["controller"], false);
    assert_eq!(next.change("input").await, StatusCode::CONFLICT);
    next.handback(&mut executor, id).await;
    daemon.stop().await;
}

#[tokio::test]
async fn missing_cleanup_or_timeout_keeps_only_the_requested_bot_paused() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let a = daemon.create(&client).await;
    let b = daemon.create(&client).await;
    let token = pair(&daemon, &client, "controller").await;
    let mut session = Control::open(&daemon, bot_id(&a), &token).await;
    assert_eq!(session.change("takeover").await, StatusCode::ACCEPTED);
    session.expect("stopping").await;
    let stop = executor.expect(bot_id(&a), "stop").await;
    assert_eq!(capability(&daemon, bot_id(&a)).await, "paused");
    assert_eq!(capability(&daemon, bot_id(&b)).await, "available");
    let revision = stop.0["next_revision"].clone();
    stop.reply(json!({"status":"stopped","revision":revision,"input_idle":true,"observation_idle":true,"cleanup_complete":false,"target_verified":true})).await;
    session.expect("failed_to_stop").await;
    assert_eq!(session.state["reason"], "stop_unconfirmed");
    assert_eq!(session.change("input").await, StatusCode::CONFLICT);
    assert_eq!(session.change("takeover").await, StatusCode::ACCEPTED);
    session.expect("stopping").await;
    let late = executor.expect(bot_id(&a), "stop").await;
    session.expect("failed_to_stop").await;
    assert_eq!(session.state["reason"], "stop_unconfirmed");
    late.stopped().await;
    assert_eq!(session.change("input").await, StatusCode::CONFLICT);
    assert_eq!(capability(&daemon, bot_id(&a)).await, "paused");
    daemon.stop().await;
}

const WINDOWS: &str = "bot_computer_windows";
const ALLOW: &str = r#"{"always_ask":"no_match","allow_without_asking":"no_match"}"#;

async fn observe(daemon: &Daemon, provider: &mut Provider, bot: &str) -> ReplyStream {
    let stream = ReplyStream::new(
        daemon
            .send(&http_client(), bot, "Read titles on my Bot Screen.")
            .await,
    );
    let first = provider.next().await;
    let call = super::tool_discovery_search::load_native(provider, first, WINDOWS).await;
    call.tools(&[("read", WINDOWS, json!({}))]).await;
    super::host_tools::review(provider, ALLOW).await;
    stream
}

#[tokio::test]
async fn file_read_rechecks_approval_on_transport_retry_without_repeating_writes() {
    use crate::{
        chat_reply,
        host_tools::{latest_result, review, set_permissions},
        tool_discovery_search::load_native,
    };
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut events = daemon.events(&client, id, 0).await;
    for case in ["read", "write", "revoked"] {
        let mut stream = ReplyStream::new(
            daemon
                .send(&client, id, "Check the project on the Bot Computer.")
                .await,
        );
        let first = provider.next().await;
        let (name, op, args) = if case == "write" {
            (
                "bot_computer_write",
                "write",
                json!({"path":"projects/demo/report.txt","content":"ok"}),
            )
        } else {
            (
                "bot_computer_read",
                "read",
                json!({"path":"projects/demo/report.txt"}),
            )
        };
        load_native(&mut provider, first, name)
            .await
            .tools(&[(case, name, args)])
            .await;
        review(&mut provider, ALLOW).await;
        if case == "write" {
            let approval = browser_control::pending(&mut events).await;
            assert_eq!(approval["tool"], name);
            browser_control::decide(&daemon, id, &approval, "approve").await;
        }
        let first = executor.expect(id, op).await;
        let request = first.0.clone();
        if case == "revoked" {
            set_permissions(&daemon, json!({"mode":"automatic_review","alwaysAsk":["Ask about project files"],"allowWithoutAsking":[]})).await;
        }
        drop(first);
        if case == "read" {
            let retry = tokio::select! {
                retry = executor.expect(id, op) => retry,
                call = provider.next() => panic!("read not retried: {}", latest_result(&call)),
            };
            assert_eq!(request, retry.0);
            retry.reply(json!({"status":"available","revision":request["revision"],"result":{"kind":"read","content":"fresh file"}})).await;
        }
        let call = tokio::select! {
            call = provider.next() => call,
            _ = executor.incoming.recv() => panic!("unsafe retry: {case}"),
        };
        assert_eq!(latest_result(&call).contains("fresh file"), case == "read");
        chat_reply(call, &mut stream, "Checked.").await;
    }
    daemon.stop().await;
}

#[tokio::test]
async fn transient_disconnects_retry_only_verified_reads_of_the_same_active_screen() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let mut stream = observe(&daemon, &mut provider, id).await;
    let first = executor.expect(id, "windows").await;
    let original = first.0.clone();
    drop(first);
    for attempt in 2..=3 {
        let read = tokio::select! {
            read = executor.expect(id, "windows") => read,
            call = provider.next() => panic!("missing retry {attempt}: {}", call.last_message()),
        };
        assert_eq!(read.0, original);
        if attempt == 3 {
            read.windows("Recovered observation").await;
        }
    }
    let call = provider.next().await;
    assert!(
        call.last_message()
            .to_string()
            .contains("Recovered observation")
    );
    super::chat_reply(call, &mut stream, "Recovered.").await;
    for case in ["bounded", "invalid", "replaced", "idle"] {
        executor.screens.lock().unwrap().insert(id.to_owned(), json!({
            "status":"available", "revision":Uuid::new_v4(), "screen":if case == "idle" {"idle"} else {"active"}
        }));
        let mut stream = observe(&daemon, &mut provider, id).await;
        let read = executor.expect(id, "windows").await;
        match case {
            "invalid" => {
                read.reply(
                    json!({"status":"available","revision":Uuid::new_v4(),"windows":["wrong"]}),
                )
                .await
            }
            "replaced" => {
                executor.screens.lock().unwrap().get_mut(id).unwrap()["revision"] =
                    json!(Uuid::new_v4());
                drop(read);
            }
            "bounded" => {
                drop(read);
                drop(executor.expect(id, "windows").await);
                drop(executor.expect(id, "windows").await);
            }
            _ => drop(read),
        }
        let call = tokio::select! {
            call = provider.next() => call,
            _ = executor.incoming.recv() => panic!("unsafe or unbounded retry: {case}"),
        };
        assert!(!call.last_message().to_string().contains("wrong"));
        super::chat_reply(call, &mut stream, "Unavailable.").await;
    }
    daemon.stop().await;
}

#[tokio::test]
async fn late_observation_is_discarded_and_the_turn_survives_until_handback() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let a = daemon.create(&client).await;
    let b = daemon.create(&client).await;
    let token = pair(&daemon, &client, "controller").await;
    let mut control = Control::open(&daemon, bot_id(&a), &token).await;
    let mut stream_a = observe(&daemon, &mut provider, bot_id(&a)).await;
    let late = executor.expect(bot_id(&a), "windows").await;
    control.takeover(&mut executor, bot_id(&a)).await;
    late.windows("private stale result").await;
    let mut stream_b = observe(&daemon, &mut provider, bot_id(&b)).await;
    executor
        .expect(bot_id(&b), "windows")
        .await
        .windows("second screen")
        .await;
    let call = provider.next().await;
    assert!(call.last_message().to_string().contains("second screen"));
    super::chat_reply(call, &mut stream_b, "Second screen.").await;
    control.handback(&mut executor, bot_id(&a)).await;
    let call = provider.next().await;
    assert!(!call.body.to_string().contains("private stale result"));
    assert!(call.last_message().to_string().contains("interrupted"));
    let call = super::tool_discovery_search::load_native(&mut provider, call, WINDOWS).await;
    call.tools(&[("fresh", WINDOWS, json!({}))]).await;
    super::host_tools::review(&mut provider, ALLOW).await;
    executor
        .expect(bot_id(&a), "windows")
        .await
        .windows("fresh result")
        .await;
    let call = provider.next().await;
    assert!(call.last_message().to_string().contains("fresh result"));
    assert!(!call.body.to_string().contains("private stale result"));
    super::chat_reply(call, &mut stream_a, "Resumed.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn restart_fences_recovered_work_and_forgets_the_controller() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    let mut old = Control::open(&daemon, id, &token).await;
    old.takeover(&mut executor, id).await;
    daemon.stop().await;
    let daemon = start(dir.path(), &provider).await;
    old.url = format!("{}/bots/{id}/computer/control", daemon.url);
    assert_eq!(old.change("input").await, StatusCode::CONFLICT);
    assert_eq!(old.change("handback").await, StatusCode::CONFLICT);
    let recovery = executor.expect(id, "stop").await;
    assert_eq!(capability(&daemon, id).await, "paused");
    let mut new = Control::open(&daemon, id, &token).await;
    assert_eq!(new.state["status"], "stopping");
    recovery.stopped().await;
    new.expect("paused").await;
    assert_eq!(new.change("input").await, StatusCode::CONFLICT);
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Check titles again.").await);
    let call = provider.next().await;
    let (call, result) = super::scheduled_tasks::discovery::search(
        &mut provider,
        call,
        "retry",
        json!({"query":WINDOWS}),
    )
    .await;
    assert_eq!(result["status"], "no_match");
    super::chat_reply(call, &mut stream, "Waiting.").await;
    new.handback(&mut executor, id).await;
    daemon.stop().await;
    let daemon = start(dir.path(), &provider).await;
    assert_eq!(capability(&daemon, id).await, "available");
    daemon.stop().await;
}

#[tokio::test]
async fn scheduled_run_reports_takeover_and_cannot_observe_the_paused_bot() {
    use super::scheduled_tasks::{discovery::search, scheduled_result, webhooks::Webhook};
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let hook = Webhook::create(&daemon, &client, id, &mut provider).await;
    let token = pair(&daemon, &client, "controller").await;
    let mut control = Control::open(&daemon, id, &token).await;
    hook.accept(&daemon, &client, &json!({"build":1})).await;
    let first = provider.next().await;
    control.takeover(&mut executor, id).await;
    let (run, result) = search(&mut provider, first, "search", json!({"query":WINDOWS})).await;
    assert_eq!(result["status"], "no_match");
    assert_eq!(result["reason"], "paused", "{result}");
    assert!(super::scheduled_tasks::tool_definition(&run, WINDOWS).is_none());
    run.tools(&[("read", WINDOWS, json!({}))]).await;
    let run = provider.next().await;
    let blocked = super::host_tools::latest_result(&run);
    assert!(
        blocked.contains("paused") && blocked.contains("Takeover"),
        "{blocked}"
    );
    run.text("The Bot Computer is paused.").await;
    run.finish().await;
    let mut events = daemon.events(&client, id, 0).await;
    assert_eq!(
        scheduled_result(&mut events).await["text"],
        "The Bot Computer is paused."
    );
    assert!(executor.incoming.try_recv().is_err());
    assert_eq!(capability(&daemon, id).await, "paused");
    daemon.stop().await;
}

#[tokio::test]
async fn takeover_invalidates_a_queued_approval_before_dispatch() {
    use super::host_tools::{approval, set_permissions};
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    let mut session = Control::open(&daemon, id, &token).await;
    let url = format!("{}/bots/{id}", daemon.url);
    let mut events = ReplyStream::new(client.get(format!("{url}/events")).send().await.unwrap());
    set_permissions(&daemon,json!({"mode":"automatic_review","alwaysAsk":["Read window titles"],"allowWithoutAsking":[]})).await;
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Read titles.").await);
    let first = provider.next().await;
    let call = super::tool_discovery_search::load_native(&mut provider, first, WINDOWS).await;
    call.tools(&[("queued", WINDOWS, json!({}))]).await;
    super::host_tools::review(
        &mut provider,
        r#"{"always_ask":"match","allow_without_asking":"no_match"}"#,
    )
    .await;
    let pending = approval(&mut events).await;
    assert_eq!(pending["status"], "pending");
    session.takeover(&mut executor, id).await;
    let expired = approval(&mut events).await;
    assert_eq!(expired["id"], pending["id"]);
    assert_eq!(expired["status"], "stale");
    session.handback(&mut executor, id).await;
    let decision = client
        .post(format!(
            "{url}/approvals/{}",
            pending["id"].as_str().unwrap()
        ))
        .json(&json!({"decision":"approve"}))
        .send()
        .await
        .unwrap();
    assert_eq!(decision.status(), StatusCode::CONFLICT);
    let call = provider.next().await;
    assert!(call.last_message().to_string().contains("interrupted"));
    super::chat_reply(call, &mut stream, "Interrupted.").await;
    daemon.stop().await;
}

const SHELL: &str = "bot_computer_shell";

async fn approve_shell(daemon: &Daemon, id: &str, events: &mut ReplyStream) {
    let pending = super::host_tools::approval(events).await;
    assert_eq!(pending["tool"], SHELL);
    assert_eq!(pending["status"], "pending");
    let approval_id = pending["id"].as_str().unwrap();
    http_client()
        .post(format!("{}/bots/{id}/approvals/{approval_id}", daemon.url))
        .json(&json!({"decision":"approve"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
}

#[tokio::test]
async fn restart_after_a_stop_timeout_keeps_the_shell_effect_uncertain() {
    use super::tool_discovery_search::load_native;
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    let mut session = Control::open(&daemon, id, &token).await;
    let mut events = daemon.events(&client, id, 0).await;
    let prompt = "Run python submit.py on the Bot Computer";
    let args = json!({"command":"python submit.py"});
    let stream = daemon.send(&client, id, prompt).await;
    let first = provider.next().await;
    let call = load_native(&mut provider, first, SHELL).await;
    call.tools(&[("submit", SHELL, args.clone())]).await;
    approve_shell(&daemon, id, &mut events).await;
    let pending = executor.expect(id, "shell").await;
    assert_eq!(session.change("takeover").await, StatusCode::ACCEPTED);
    session.expect("stopping").await;
    let stop = executor.expect(id, "stop").await;
    session.expect("failed_to_stop").await;
    assert_eq!(session.state["reason"], "stop_unconfirmed");
    assert_eq!(session.change("input").await, StatusCode::CONFLICT);
    daemon.stop().await;
    drop((stream, pending, events, session));
    stop.stopped().await;

    let daemon = start(dir.path(), &provider).await;
    let recovery = executor.expect(id, "stop").await;
    let mut session = Control::open(&daemon, id, &token).await;
    recovery.stopped().await;
    session.expect("paused").await;
    session.handback(&mut executor, id).await;
    let mut stream = ReplyStream::new(daemon.send(&client, id, prompt).await);
    let first = provider.next().await;
    let call = load_native(&mut provider, first, SHELL).await;
    call.tools(&[("retry", SHELL, args)]).await;
    let blocked = provider.next().await;
    assert!(
        blocked
            .last_message()
            .to_string()
            .contains("may have taken effect")
    );
    super::chat_reply(blocked, &mut stream, "I need to verify the submission.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn takeover_interrupts_the_owning_bots_subagent_shell_and_discards_late_output() {
    use super::tool_discovery_search::load_native;
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    let mut session = Control::open(&daemon, id, &token).await;
    let mut events = daemon.events(&client, id, 0).await;
    let prompt = "Run python agent.py on the Bot Computer";
    let mut stream = ReplyStream::new(daemon.send(&client, id, prompt).await);
    provider
        .next()
        .await
        .tools(&[(
            "delegate",
            "task",
            json!({"description":"Coding task", "prompt":prompt}),
        )])
        .await;
    let (root, child) = provider.delegated_calls(prompt).await;
    let child = load_native(&mut provider, child, SHELL).await;
    super::chat_reply(root, &mut stream, "Starting the coding task.").await;
    child
        .tools(&[("run", SHELL, json!({"command":"python agent.py"}))])
        .await;
    approve_shell(&daemon, id, &mut events).await;
    let shell = executor.expect(id, "shell").await;
    assert_eq!(shell.0["command"], "python agent.py");
    let revision = shell.0["revision"].clone();
    session.takeover(&mut executor, id).await;
    shell
        .reply(json!({"status":"available", "revision":revision,
        "result":{"kind":"shell", "exit_code":0, "output":"obsolete-agent-result"}}))
        .await;
    session.handback(&mut executor, id).await;
    let child = provider.next().await;
    assert!(!child.body.to_string().contains("obsolete-agent-result"));
    assert!(child.last_message().to_string().contains("interrupted"));
    child.text("I will verify what changed.").await;
    child.finish().await;
    daemon.stop().await;
}

#[tokio::test]
async fn paused_subagent_can_be_cancelled_and_a_run_cannot_observe() {
    use super::scheduled_tasks::{discovery::search, webhooks::Webhook};
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let webhook = Webhook::create(&daemon, &client, id, &mut provider).await;
    let token = pair(&daemon, &client, "controller").await;
    let mut session = Control::open(&daemon, id, &token).await;
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, id, "Delegate reading window titles.")
            .await,
    );
    let prompt = "Read window titles on the Bot Computer";
    provider
        .next()
        .await
        .tools(&[(
            "delegate",
            "task",
            json!({"description":"Window titles","prompt":prompt}),
        )])
        .await;
    let (root, child) = provider.delegated_calls(prompt).await;
    let child_id = root.started_agent().to_owned();
    let child = super::tool_discovery_search::load_native(&mut provider, child, WINDOWS).await;
    super::chat_reply(root, &mut stream, "Reading titles.").await;
    webhook.accept(&daemon, &client, &json!({"build":1})).await;
    let run = provider.next().await;
    session.takeover(&mut executor, id).await;
    child.tools(&[("queued", WINDOWS, json!({}))]).await;
    let stop = "Stop reading window titles.";
    let mut stream = ReplyStream::new(daemon.send(&client, id, stop).await);
    let root = provider.next().await;
    root.tools(&[(
        "cancel",
        "stop_work",
        json!({"agent":child_id,"evidence":stop}),
    )])
    .await;
    let root = provider.next().await;
    assert!(root.body["messages"].to_string().contains("Stop requested"));
    super::chat_reply(root, &mut stream, "Stopped.").await;
    let mut events = daemon.events(&client, id, stream.cursor.unwrap()).await;
    let (run, result) = search(&mut provider, run, "retry", json!({"query":WINDOWS})).await;
    assert_eq!(result["status"], "no_match");
    run.text("Waiting for handback.").await;
    run.finish().await;
    events.until("committed").await;
    session.handback(&mut executor, id).await;
    let mut stream = ReplyStream::new(daemon.send(&client, id, "Continue chat.").await);
    let root = provider.next().await;
    assert!(root.last_message().to_string().contains("Continue chat."));
    super::chat_reply(root, &mut stream, "Ready.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn revocation_during_input_and_disconnect_require_new_control_grants() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "first").await;
    let url = format!("{}/api/devices/paired", daemon.url);
    let devices: Value = client.get(&url).send().await.unwrap().json().await.unwrap();
    let device = devices["devices"][0]["id"].as_str().unwrap();
    let mut session = Control::open(&daemon, id, &token).await;
    session.takeover(&mut executor, id).await;
    let second = pair(&daemon, &client, "second").await;
    let mut other = Control::open(&daemon, id, &second).await;
    assert_eq!(other.change("input").await, StatusCode::CONFLICT);
    let (status, ()) = tokio::join!(session.change("input"), async {
        let input = executor.expect(id, "input").await;
        let revoked = client
            .post(format!("{url}/{device}/revoke"))
            .send()
            .await
            .unwrap();
        assert_eq!(revoked.status(), StatusCode::NO_CONTENT);
        other.expect("stopping").await;
        executor.expect(id, "stop").await.stopped().await;
        other.expect("paused").await;
        input
            .reply(json!({"status":"delivered","revision":session.state["revision"]}))
            .await;
    });
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(session.change("handback").await, StatusCode::UNAUTHORIZED);
    other.takeover(&mut executor, id).await;
    let mut watcher = Control::open(&daemon, id, &second).await;
    drop(other);
    watcher.expect("stopping").await;
    executor.expect(id, "stop").await.stopped().await;
    watcher.expect("paused").await;
    assert_eq!(watcher.change("input").await, StatusCode::CONFLICT);
    watcher.handback(&mut executor, id).await;
    daemon.stop().await;
}

#[tokio::test]
async fn simultaneous_takeovers_and_pending_input_cannot_cross_handback() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    let a = Control::open(&daemon, id, &token).await;
    let b = Control::open(&daemon, id, &token).await;
    let (first, second) = tokio::join!(a.change("takeover"), b.change("takeover"));
    let (mut owner, mut viewer) = match (first, second) {
        (StatusCode::ACCEPTED, StatusCode::CONFLICT) => (a, b),
        (StatusCode::CONFLICT, StatusCode::ACCEPTED) => (b, a),
        _ => panic!("unexpected claims {first}, {second}"),
    };
    owner.expect("stopping").await;
    viewer.expect("stopping").await;
    executor.expect(id, "stop").await.stopped().await;
    owner.expect("controlled").await;
    viewer.expect("controlled").await;
    assert_eq!(owner.state["controller"], true);
    assert_eq!(viewer.state["controller"], false);
    let (status, ()) = tokio::join!(owner.change("input"), async {
        let delayed = executor.expect(id, "input").await;
        assert_eq!(owner.change("handback").await, StatusCode::ACCEPTED);
        viewer.expect("handing_back").await;
        assert_eq!(capability(&daemon, id).await, "paused");
        let resume = executor.expect(id, "resume").await;
        let revision = resume.0["next_revision"].clone();
        resume
            .reply(json!({"status":"available","revision":revision}))
            .await;
        viewer.expect("running").await;
        assert_eq!(delayed.deliver().await, None);
    });
    assert_eq!(status, StatusCode::CONFLICT);
    viewer.takeover(&mut executor, id).await;
    assert_eq!(owner.change("input").await, StatusCode::CONFLICT);
    assert_eq!(owner.change("handback").await, StatusCode::CONFLICT);
    daemon.stop().await;
}

#[tokio::test]
async fn completed_observations_are_redacted_from_follow_up_requests_after_takeover() {
    let dir = tempfile::tempdir().unwrap();
    let mut executor = Executor::start(&dir.path().join("executor.sock"));
    let mut provider = Provider::start().await;
    let daemon = start(dir.path(), &provider).await;
    let client = http_client();
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let token = pair(&daemon, &client, "controller").await;
    let mut session = Control::open(&daemon, id, &token).await;
    let mut stream = observe(&daemon, &mut provider, id).await;
    executor
        .expect(id, "windows")
        .await
        .windows("sensitive old title")
        .await;
    let call = provider.next().await;
    assert!(
        call.last_message()
            .to_string()
            .contains("sensitive old title")
    );
    session.takeover(&mut executor, id).await;
    session.handback(&mut executor, id).await;
    call.tools(&[("stale", WINDOWS, json!({}))]).await;
    let call = provider.next().await;
    assert!(!call.body.to_string().contains("sensitive old title"));
    assert!(call.last_message().to_string().contains("interrupted"));
    super::chat_reply(call, &mut stream, "Rechecking.").await;
    daemon.stop().await;
}
