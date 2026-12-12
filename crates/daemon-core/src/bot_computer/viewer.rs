//! A viewer owns one private socket. Dropping it releases the lease at the
//! executor, even if cancellation races with the retain acknowledgement.

use futures::{Stream, stream};
use uuid::Uuid;

use super::BotComputer;
use crate::stream_event::StreamEvent;

impl BotComputer {
    /// Watch an already open screen until disconnect, failure or control change.
    /// This stream cannot start a desktop, grant control or replay any frames.
    pub fn watch_screen(&self, bot: Uuid) -> impl Stream<Item = StreamEvent> + use<> {
        #[cfg(unix)]
        {
            let computer = self.clone();
            let control = self.automation_revision(bot);
            stream::unfold(None, move |viewer| {
                let computer = computer.clone();
                async move {
                    computer
                        .while_running(bot, control?, async {
                            let mut viewer = match viewer {
                                Some(viewer) => viewer,
                                None => unix::Viewer::connect(&computer, bot).await?,
                            };
                            let frame = viewer.next().await?;
                            Some((frame, Some(viewer)))
                        })
                        .await
                        .flatten()
                }
            })
        }
        #[cfg(not(unix))]
        {
            let _ = bot;
            stream::empty()
        }
    }
}

#[cfg(unix)]
mod unix {
    use std::time::Duration;

    use serde_json::json;
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::UnixStream,
        time::{Instant, sleep_until, timeout},
    };
    use uuid::Uuid;

    use super::{BotComputer, StreamEvent};
    use crate::bot_computer::{Observation, Reply, ScreenState, State, VERSION, jpeg_dimensions};

    #[derive(serde::Serialize)]
    struct Frame {
        jpeg: String,
    }

    pub(super) struct Viewer {
        peer: BufReader<UnixStream>,
        bot: Uuid,
        revision: Uuid,
        lease: Uuid,
        due: Instant,
        previous: Option<Frame>,
    }

    impl Viewer {
        pub(super) async fn connect(computer: &BotComputer, bot: Uuid) -> Option<Self> {
            let BotComputer::Official {
                socket: Some(path), ..
            } = computer
            else {
                return None;
            };
            let (revision, Some(ScreenState::Active)) = computer.screen_state(bot).await.ok()?
            else {
                return None;
            };
            let socket = timeout(Duration::from_secs(1), UnixStream::connect(path))
                .await
                .ok()?
                .ok()?;
            let mut viewer = Self {
                peer: BufReader::new(socket),
                bot,
                revision,
                lease: Uuid::new_v4(),
                due: Instant::now(),
                previous: None,
            };
            viewer.request("retain").await?;
            Some(viewer)
        }

        async fn request(&mut self, op: &str) -> Option<Observation> {
            let mut request = json!({"version":VERSION, "bot":self.bot, "op":op,
                "revision":self.revision, "lease":self.lease});
            if op == "retain" {
                request["kind"] = json!("viewer");
                request["stream"] = json!(true);
            }
            timeout(Duration::from_secs(2), async {
                self.peer
                    .write_all(format!("{request}\n").as_bytes())
                    .await
                    .ok()?;
                let mut bytes = Vec::new();
                (&mut self.peer)
                    .take(1_400_000)
                    .read_until(b'\n', &mut bytes)
                    .await
                    .ok()?;
                let reply: Reply = serde_json::from_slice(bytes.strip_suffix(b"\n")?).ok()?;
                let State::Available {
                    revision,
                    observation,
                } = reply.state
                else {
                    return None;
                };
                (reply.version == VERSION
                    && reply.bot == self.bot
                    && revision == self.revision
                    && observation.screen == Some(ScreenState::Active))
                .then_some(observation)
            })
            .await
            .ok()?
        }

        pub(super) async fn next(&mut self) -> Option<StreamEvent> {
            // Pull only on demand. Never queue or catch up after backpressure.
            sleep_until(self.due).await;
            self.due = Instant::now() + Duration::from_millis(250);
            let jpeg = self.request("frame").await?.jpeg?;
            if self
                .previous
                .as_ref()
                .is_some_and(|frame| jpeg == frame.jpeg)
            {
                return Some(StreamEvent::json("unchanged", json!({})));
            }
            if jpeg.len() > 1_398_104 || jpeg_dimensions(&jpeg) != Some((1280, 800)) {
                return None;
            }
            let frame = self.previous.insert(Frame { jpeg });
            Some(StreamEvent::json("frame", frame))
        }
    }
}
