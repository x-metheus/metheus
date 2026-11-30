//! Serialize refresh and client acquisition for each OAuth connection.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::SystemTime;

use rig_core::wire::Secret;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use url::Url;
use uuid::Uuid;

use crate::mcp::client::Error;
use crate::mcp::{Entry, Registry, Status};

use super::runtime::network;
use super::{Error as OAuthError, Grant, refresh};

#[derive(Default)]
pub(in crate::mcp) struct Refreshes(Mutex<HashMap<Uuid, Weak<AsyncMutex<()>>>>);

impl Refreshes {
    pub(in crate::mcp) async fn lock(&self, connection: Uuid) -> OwnedMutexGuard<()> {
        let mutex = {
            let mut locks = self.0.lock().expect("MCP refresh lock registry poisoned");
            locks.retain(|_, lock| lock.strong_count() > 0);
            if let Some(lock) = locks.get(&connection).and_then(Weak::upgrade) {
                lock
            } else {
                let lock = Arc::new(AsyncMutex::new(()));
                locks.insert(connection, Arc::downgrade(&lock));
                lock
            }
        };
        mutex.lock_owned().await
    }
}

impl Registry {
    pub(in crate::mcp) async fn oauth_access(&self, entry: &Entry) -> Result<Secret, Error> {
        let app = entry
            .official_app()
            .and_then(|id| self.official_app(id))
            .ok_or(Error::Authorization)?;
        let config = self.oauth_settings().app(app).ok_or(Error::Authorization)?;
        if app.endpoint() != entry.configuration.endpoint {
            return Err(Error::Authorization);
        }
        let binding = entry.binding;
        let (current, saved) = self
            .store()
            .mcp_snapshot(binding.connection)
            .await
            .map_err(|_| Error::Unavailable)?
            .filter(|(current, _)| current.binding == binding)
            .ok_or(Error::Unavailable)?;
        if !current.metadata.oauth_grant
            || (current.metadata.status == Status::AuthorizationRequired
                && !current.metadata.oauth_token_rejected)
        {
            return Err(Error::Authorization);
        }
        let saved = saved.ok_or(Error::Authorization)?;
        let mut grant: Grant =
            serde_json::from_str(saved.expose()).map_err(|_| Error::Authorization)?;
        if app
            .oauth_issuer()
            .as_ref()
            .is_some_and(|issuer| issuer != grant.issuer())
        {
            return Err(Error::Authorization);
        }
        let now = SystemTime::UNIX_EPOCH
            .elapsed()
            .map_err(|_| Error::Unavailable)?
            .as_secs();
        if current.metadata.oauth_token_rejected
            || grant.expires_at().is_some_and(|expiry| expiry <= now)
        {
            let endpoint = Url::parse(app.endpoint()).map_err(|_| Error::Unavailable)?;
            let network = network(config, &endpoint).map_err(|_| Error::Unavailable)?;
            grant = refresh(&grant, &network)
                .await
                .map_err(|error| match error {
                    OAuthError::ReauthorizationRequired => Error::Authorization,
                    _ => Error::Unavailable,
                })?;
            let rotated = serde_json::to_string(&grant)
                .map(Secret::from)
                .map_err(|_| Error::Unavailable)?;
            let current = self
                .store()
                .rotate_mcp_grant(binding, saved, rotated)
                .await
                .map_err(|_| Error::Unavailable)?;
            if !current {
                return Err(Error::Unavailable);
            }
            self.discard_transport(binding);
        }
        Ok(Secret::from(grant.access_token().to_owned()))
    }
}
