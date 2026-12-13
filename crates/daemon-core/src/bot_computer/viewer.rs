//! Viewer and help leases share the inherited channel. Dropping the retain
//! call releases the lease, including when cancellation races its first reply.

use futures::{Stream, stream};
use metheus_bot_screen_protocol::{LeaseKind, Operation, State};
use serde_json::json;
use std::time::Duration;
use tokio::time::{Instant, sleep_until};
use uuid::Uuid;

use super::{BotComputer, ScreenState, executor::Call, jpeg_dimensions};
use crate::stream_event::StreamEvent;

impl BotComputer {
    pub(super) async fn retain_help(
        &self,
        bot: Uuid,
        revision: Uuid,
    ) -> Option<impl Future<Output = ()> + use<>> {
        let mut lease = self
            .retain(bot, revision, Uuid::new_v4(), LeaseKind::Help)
            .await?;
        Some(async move { lease.lost().await })
    }

    async fn retain(
        &self,
        bot: Uuid,
        revision: Uuid,
        lease: Uuid,
        kind: LeaseKind,
    ) -> Option<Call> {
        let operation = Operation::Retain {
            revision,
            lease,
            kind,
        };
        let (State::Available { .. }, call) = self
            .controls
            .as_ref()?
            .client
            .call(bot, operation)
            .await
            .ok()?
        else {
            return None;
        };
        Some(call)
    }

    /// Watch only an already open screen. Pull on demand without queueing frames.
    pub fn watch_screen(&self, bot: Uuid) -> impl Stream<Item = StreamEvent> + use<> {
        let computer = self.clone();
        let control = self.automation_revision(bot);
        stream::unfold(None, move |viewer| {
            let computer = computer.clone();
            async move {
                computer
                    .while_running(bot, control?, async {
                        let mut viewer = match viewer {
                            Some(viewer) => viewer,
                            None => {
                                let (revision, Some(ScreenState::Active)) =
                                    computer.screen_state(bot).await.ok()?
                                else {
                                    return None;
                                };
                                let lease = Uuid::new_v4();
                                let retain = computer
                                    .retain(bot, revision, lease, LeaseKind::Viewer)
                                    .await?;
                                Viewer {
                                    revision,
                                    lease,
                                    retain,
                                    due: Instant::now(),
                                    previous: None,
                                }
                            }
                        };
                        let frame = viewer.next(&computer, bot).await?;
                        Some((frame, Some(viewer)))
                    })
                    .await
                    .flatten()
            }
        })
    }
}

struct Viewer {
    revision: Uuid,
    lease: Uuid,
    retain: Call,
    due: Instant,
    previous: Option<String>,
}

impl Viewer {
    async fn next(&mut self, computer: &BotComputer, bot: Uuid) -> Option<StreamEvent> {
        let frame = Operation::Frame {
            revision: self.revision,
            lease: self.lease,
        };
        let reply = tokio::select! {
            biased;
            _ = self.retain.lost() => return None,
            reply = async {
                sleep_until(self.due).await;
                self.due = Instant::now()+Duration::from_millis(250);
                computer.exchange(bot,frame).await
            } => reply?,
        };
        let State::Available { observation, .. } = reply else {
            return None;
        };
        let jpeg = observation.jpeg?;
        if self.previous.as_ref() == Some(&jpeg) {
            return Some(StreamEvent::json("unchanged", json!({})));
        }
        if jpeg_dimensions(&jpeg) != Some((1280, 800)) {
            return None;
        }
        self.previous = Some(jpeg);
        Some(StreamEvent::json("frame", json!({"jpeg":self.previous})))
    }
}
