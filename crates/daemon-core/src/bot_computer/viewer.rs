//! Viewer and help leases share the inherited channel. Dropping the retain
//! call releases the lease, including when cancellation races its first reply.

use metheus_bot_screen_protocol::{LeaseKind, Operation, State};
use tokio::io::{AsyncRead, AsyncWrite};
use uuid::Uuid;

use super::{BotComputer, executor::Call};

impl BotComputer {
    pub(super) async fn retain_help(
        &self,
        bot: Uuid,
        revision: Uuid,
    ) -> Option<impl Future<Output = ()> + use<>> {
        let (mut lease, _) = self.retain(bot, revision, LeaseKind::Help).await?;
        Some(async move { lease.lost().await })
    }

    async fn retain(
        &self,
        bot: Uuid,
        revision: Uuid,
        kind: LeaseKind,
    ) -> Option<(Call, Option<std::path::PathBuf>)> {
        let operation = Operation::Retain {
            revision,
            lease: Uuid::new_v4(),
            kind,
        };
        let (State::Available { observation, .. }, call) = self
            .controls
            .as_ref()?
            .client
            .call(bot, operation)
            .await
            .ok()?
        else {
            return None;
        };
        Some((call, observation.rfb_socket))
    }

    /// Never promote an existing viewer. A controller opens its own display
    /// after the stop acknowledgment and loses it with that exact grant.
    pub async fn watch_screen(
        &self,
        bot: Uuid,
        device: Uuid,
        grant: Option<(Uuid, Uuid)>,
        client: impl AsyncRead + AsyncWrite + Unpin,
    ) {
        #[cfg(unix)]
        if let Some((connection, revision)) = grant {
            self.while_controlled(bot, device, connection, revision, async {
                self.view(bot, Some(revision), client).await;
            })
            .await;
        } else if let Some(control) = self.automation_revision(bot) {
            self.while_running(bot, control, self.view(bot, None, client))
                .await;
        }
        #[cfg(not(unix))]
        let _ = (bot, device, grant, client); // The graphical executor requires a Unix socket.
    }

    #[cfg(unix)]
    async fn view(
        &self,
        bot: Uuid,
        grant: Option<Uuid>,
        mut client: impl AsyncRead + AsyncWrite + Unpin,
    ) -> Option<()> {
        use tokio::io::AsyncReadExt;
        let acquire = async {
            let (revision, kind) = if let Some(revision) = grant {
                (revision, LeaseKind::Controller)
            } else {
                let (revision, Some(super::ScreenState::Active)) =
                    self.screen_state(bot).await.ok()?
                else {
                    return None;
                };
                (revision, LeaseKind::Viewer)
            };
            let (lease, path) = self.retain(bot, revision, kind).await?;
            let display = tokio::net::UnixStream::connect(path?).await.ok()?;
            Some((lease, display))
        };
        // RFB is server-first. EOF or unsolicited bytes while waiting for the
        // executor cancel even a retain which hasn't been acknowledged yet.
        let (mut lease, mut display) = tokio::select! {
            _ = client.read_u8() => return None,
            result = acquire => result?,
        };
        let (reader, mut writer) = tokio::io::split(client);
        let (mut updates, requests) = display.split();
        tokio::select! {
            _ = lease.lost() => (),
            _ = tokio::io::copy(&mut updates, &mut writer) => (),
            _ = super::rfb::watch(reader, requests) => (),
        }
        Some(())
    }
}
