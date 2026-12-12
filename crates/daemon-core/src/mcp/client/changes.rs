//! Keep changes scoped to the grant that opened the transport. Invalidation
//! clears local summaries and advances the generation checked at publication.

use rmcp::ClientHandler;
use rmcp::model::{ClientConfig, ProtocolVersion, ServerNotification, SubscriptionFilter};
use rmcp::service::{NotificationContext, RoleClient, RunningService};
use uuid::Uuid;

use super::client_info;
use crate::store::Store;

#[derive(Clone)]
pub(super) struct ToolChanges {
    store: Store,
    connection: Uuid,
    authorization: Uuid,
}

impl ToolChanges {
    pub(super) fn new(store: &Store, connection: Uuid, authorization: Uuid) -> Self {
        Self {
            store: store.clone(),
            connection,
            authorization,
        }
    }

    pub(super) async fn invalidate(&self) {
        if self
            .store
            .invalidate_mcp_tools(self.connection, self.authorization)
            .await
            .is_err()
        {
            tracing::warn!("Could not invalidate MCP tool summaries");
        }
    }
}

pub(super) struct Client(pub(super) Option<ToolChanges>);

impl ClientHandler for Client {
    fn get_info(&self) -> ClientConfig {
        client_info()
    }

    async fn on_tool_list_changed(&self, _context: NotificationContext<RoleClient>) {
        if let Some(changes) = &self.0 {
            changes.invalidate().await;
        }
    }
}

pub(super) struct Listener(tokio::task::JoinHandle<()>);

impl Drop for Listener {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(super) async fn listen(service: &RunningService<RoleClient, Client>) -> Option<Listener> {
    let changes = service.service().0.clone()?;
    let info = service.peer_info()?;
    if info.protocol_version < ProtocolVersion::NO_INITIALIZE
        || info.capabilities.tools.as_ref()?.list_changed != Some(true)
    {
        return None;
    }
    let filter = SubscriptionFilter::builder().tools_list_changed().build();
    let mut subscription = service.listen(filter).await.ok()?;
    if subscription.acknowledged().tools_list_changed != Some(true) {
        return None;
    }
    Some(Listener(tokio::spawn(async move {
        while let Ok(Some(notification)) = subscription.next().await {
            if matches!(
                notification,
                ServerNotification::ToolListChangedNotification(_)
            ) {
                changes.invalidate().await;
            }
        }
    })))
}
