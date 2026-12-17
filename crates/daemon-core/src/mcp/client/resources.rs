//! Discover resources and receive notifications on a connection dedicated to a subscription.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};

use rmcp::ClientHandler;
use rmcp::model::{
    ClientConfig, ClientRequest, ListResourcesRequest, PaginatedRequestParams, ProtocolVersion,
    Request, ResourceUpdatedNotificationParam, ServerNotification, ServerResult,
    SubscribeRequestParams, SubscriptionFilter, UnsubscribeRequestParams,
};
use rmcp::service::{NotificationContext, RoleClient, RunningService, Subscription};
use serde::Serialize;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, timeout};

use super::http::{Http, LegacyStream};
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

struct Client {
    updates: mpsc::Sender<String>,
    subscribed: AtomicBool,
}

impl ClientHandler for Client {
    fn get_info(&self) -> ClientConfig {
        client_info()
    }

    async fn on_resource_updated(
        &self,
        params: ResourceUpdatedNotificationParam,
        _context: NotificationContext<RoleClient>,
    ) {
        if self.subscribed.load(Ordering::Acquire) && valid_resource_uri(&params.uri) {
            // Keep the receive path bounded when a provider sends bursts.
            let _ = self.updates.try_send(params.uri);
        }
    }
}

pub(in crate::mcp) struct ResourceSession {
    service: RunningService<RoleClient, Client>,
    modern: bool,
    legacy_stream: watch::Receiver<LegacyStream>,
    updates: mpsc::Receiver<String>,
}

pub(in crate::mcp) enum ActiveSubscription {
    Modern(Box<Subscription>),
    Legacy(String),
}

impl ResourceSession {
    pub(in crate::mcp) async fn connect(url: &str, token: Option<&str>) -> Result<Self, Error> {
        let url = endpoint(url).ok_or(Error::Unavailable)?;
        let (lifecycle, legacy_stream) = watch::channel(LegacyStream::Pending);
        let http = Http::with_stream(token, REQUEST_TIMEOUT, Some(lifecycle))?;
        let (tx, updates) = mpsc::channel(32);
        let client = Client {
            updates: tx,
            subscribed: AtomicBool::new(false),
        };
        let service = timeout(REQUEST_TIMEOUT, connect_client(client, &http, &url))
            .await
            .map_err(|_| Error::Unavailable)??;
        let info = service.peer_info().ok_or(Error::Unavailable)?;
        let modern = info.protocol_version >= ProtocolVersion::NO_INITIALIZE;
        let resources = info
            .capabilities
            .resources
            .as_ref()
            .ok_or(Error::Unavailable)?;
        if !modern && resources.subscribe != Some(true) {
            return Err(Error::Unavailable);
        }
        Ok(Self {
            service,
            modern,
            legacy_stream,
            updates,
        })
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

    pub(in crate::mcp) async fn subscribe(
        &mut self,
        uri: &str,
    ) -> Result<ActiveSubscription, Error> {
        if self.modern {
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
            return Ok(ActiveSubscription::Modern(Box::new(subscription)));
        }

        // Older servers send resource notifications on the session's separate GET stream.
        let mut lifecycle = self.legacy_stream.clone();
        let _ = timeout(
            REQUEST_TIMEOUT,
            lifecycle.wait_for(|state| *state != LegacyStream::Pending),
        )
        .await
        .map_err(|_| Error::Unavailable)?
        .map_err(|_| Error::Unavailable)?;
        ensure_stream_open(*lifecycle.borrow())?;
        let request = Request::new(SubscribeRequestParams::new(uri));
        // The first GET notification can overtake the subscribe POST response.
        // Buffer it now. Only a successful subscription lets the caller drain
        // the queue, and a failed attempt discards this dedicated session.
        self.service
            .service()
            .subscribed
            .store(true, Ordering::Release);
        request_peer(
            &self.service,
            ClientRequest::SubscribeRequest(request),
            Instant::now() + REQUEST_TIMEOUT,
        )
        .await?;
        ensure_stream_open(*lifecycle.borrow())?;
        Ok(ActiveSubscription::Legacy(uri.to_owned()))
    }

    pub(in crate::mcp) async fn next_update(
        &mut self,
        subscription: &mut ActiveSubscription,
    ) -> Result<Option<String>, Error> {
        match subscription {
            ActiveSubscription::Modern(subscription) => {
                while let Some(notification) = subscription.next().await.map_err(request_error)? {
                    if let ServerNotification::ResourceUpdatedNotification(update) = notification {
                        return Ok(Some(update.params.uri));
                    }
                }
                Ok(None)
            }
            ActiveSubscription::Legacy(_) => {
                ensure_stream_open(*self.legacy_stream.borrow_and_update())?;
                tokio::select! {
                    biased;
                    _ = self.legacy_stream.changed() => {
                        ensure_stream_open(*self.legacy_stream.borrow_and_update())?;
                        Ok(None)
                    }
                    update = self.updates.recv() => Ok(update),
                }
            }
        }
    }

    pub(in crate::mcp) async fn unsubscribe(&self, subscription: ActiveSubscription) {
        match subscription {
            ActiveSubscription::Modern(mut subscription) => {
                let _ = timeout(REQUEST_TIMEOUT, subscription.cancel()).await;
            }
            ActiveSubscription::Legacy(uri) => {
                self.service
                    .service()
                    .subscribed
                    .store(false, Ordering::Release);
                let request = Request::new(UnsubscribeRequestParams::new(uri));
                let _ = request_peer(
                    &self.service,
                    ClientRequest::UnsubscribeRequest(request),
                    Instant::now() + REQUEST_TIMEOUT,
                )
                .await;
            }
        }
    }
}

fn ensure_stream_open(state: LegacyStream) -> Result<(), Error> {
    match state {
        LegacyStream::Open => Ok(()),
        LegacyStream::Closed(error) => Err(error),
        LegacyStream::Pending => Err(Error::Unavailable),
    }
}
