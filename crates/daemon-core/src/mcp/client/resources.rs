//! Discover resources and receive notifications on a connection dedicated to a subscription.

use std::collections::HashSet;

use rmcp::model::{
    ClientConfig, ClientRequest, ListResourcesRequest, PaginatedRequestParams, ServerNotification,
    ServerResult, SubscriptionFilter,
};
use rmcp::service::{RoleClient, RunningService, Subscription};
use serde::Serialize;
use tokio::time::{Instant, timeout};

use super::http::Http;
use super::{
    Error, REQUEST_TIMEOUT, client_info, connect_client, endpoint, request_error, request_peer,
};

const MAX_RESOURCE_PAGES: usize = 16;

#[derive(Debug, Serialize)]
pub(in crate::mcp) struct Resource {
    pub(in crate::mcp) uri: String,
    pub(in crate::mcp) name: String,
}

pub(in crate::mcp) fn valid_resource_uri(uri: &str) -> bool {
    uri.len() <= 4096
        && !uri.chars().any(|c| c.is_control() || c.is_whitespace())
        && url::Url::parse(uri)
            .is_ok_and(|url| url.username().is_empty() && url.password().is_none())
}

pub(in crate::mcp) struct ResourceSession {
    service: RunningService<RoleClient, ClientConfig>,
}

impl ResourceSession {
    pub(in crate::mcp) async fn connect(url: &str, token: Option<&str>) -> Result<Self, Error> {
        let url = endpoint(url).ok_or(Error::Unavailable)?;
        let http = Http::new(token, REQUEST_TIMEOUT, None)?;
        let service = timeout(REQUEST_TIMEOUT, connect_client(client_info(), http, &url))
            .await
            .map_err(|_| Error::Unavailable)??;
        if service
            .peer_info()
            .is_none_or(|info| info.capabilities.resources.is_none())
        {
            return Err(Error::Unavailable);
        }
        Ok(Self { service })
    }

    pub(in crate::mcp) async fn list(&self) -> Result<Vec<Resource>, Error> {
        let mut resources = Vec::new();
        let mut uris = HashSet::new();
        let mut cursors = HashSet::new();
        let mut request = ListResourcesRequest::default();
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        for _ in 0..MAX_RESOURCE_PAGES {
            let result = request_peer(
                &self.service,
                ClientRequest::ListResourcesRequest(request),
                deadline,
            )
            .await?;
            let ServerResult::ListResourcesResult(page) = result else {
                return Err(Error::Unavailable);
            };
            for resource in page.resources {
                if valid_resource_uri(&resource.uri) && uris.insert(resource.uri.clone()) {
                    resources.push(Resource {
                        uri: resource.uri,
                        name: resource.name,
                    });
                }
            }
            let Some(cursor) = page.next_cursor else {
                return Ok(resources);
            };
            if !cursors.insert(cursor.clone()) {
                return Err(Error::Unavailable);
            }
            request = ListResourcesRequest::with_param(
                PaginatedRequestParams::default().with_cursor(Some(cursor)),
            );
        }
        Err(Error::Unavailable)
    }

    pub(in crate::mcp) async fn subscribe(&mut self, uri: &str) -> Result<Subscription, Error> {
        let filter = SubscriptionFilter::builder()
            .resource_subscriptions([uri])
            .build();
        let subscription = timeout(REQUEST_TIMEOUT, self.service.listen(filter))
            .await
            .map_err(|_| Error::Unavailable)?
            .map_err(request_error)?;
        let accepted = subscription
            .acknowledged()
            .resource_subscriptions
            .as_deref();
        if !matches!(accepted, Some([accepted_uri]) if accepted_uri == uri) {
            return Err(Error::Unavailable);
        }
        Ok(subscription)
    }

    pub(in crate::mcp) async fn next_update(
        &mut self,
        subscription: &mut Subscription,
    ) -> Result<Option<String>, Error> {
        while let Some(notification) = subscription.next().await.map_err(request_error)? {
            if let ServerNotification::ResourceUpdatedNotification(update) = notification {
                return Ok(Some(update.params.uri));
            }
        }
        Ok(None)
    }

    pub(in crate::mcp) async fn unsubscribe(&self, mut subscription: Subscription) {
        let _ = timeout(REQUEST_TIMEOUT, subscription.cancel()).await;
    }
}
