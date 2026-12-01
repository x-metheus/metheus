//! Join OAuth, the connection registry, and the SQLite Store protected by OS permissions.

use metheus_daemon_instance::{McpOAuthApp, McpOAuthRegistration};
use rig_core::wire::Secret;
use serde_json::{Map, Value};
use url::Url;
use uuid::Uuid;

use crate::mcp::{Binding, Entry, Registry, SettingsError, Status};
use crate::store::mcp::GrantSave;

use super::attempts::{
    AuthorizationStart, AuthorizationStatus, AuthorizationTarget, Ingress, PendingExchange,
};
use super::identity::from_token_fields;
use super::{CallbackMode, Error, Grant, Initiator, Network, Registration, Start, Target};

const INVALID_RESPONSE: SettingsError =
    SettingsError::Invalid("Invalid or expired MCP authorization response.");
const DEVICE_REQUIRED: SettingsError =
    SettingsError::Invalid("A paired device is required for MCP authorization.");

impl Registry {
    pub(crate) async fn start_authorization(
        &self,
        app: Uuid,
        connection: Option<Uuid>,
        device: Option<Uuid>,
        relay_redirect: Option<String>,
    ) -> Result<AuthorizationStart, SettingsError> {
        let device = device.ok_or(DEVICE_REQUIRED)?;
        let catalog = self.official_app(app).ok_or(SettingsError::Missing)?;
        let settings = self.oauth_settings();
        let application = settings.app(catalog).ok_or(SettingsError::Invalid(
            "Set up OAuth for this app on the Agent Daemon before connecting.",
        ))?;
        let existing = if let Some(connection) = connection {
            let entry = self
                .store()
                .mcp_entry(connection)
                .await?
                .filter(|entry| entry.belongs_to(app))
                .ok_or(SettingsError::Missing)?;
            if entry.configuration.endpoint != catalog.endpoint() {
                return Err(SettingsError::Invalid(
                    "This connection uses a previous endpoint. Disconnect it before connecting the current app.",
                ));
            }
            Some((entry.binding, entry.revision))
        } else {
            None
        };
        let relay = relay_redirect.is_some();
        let redirect =
            settings
                .redirect(relay_redirect.as_deref())
                .ok_or(SettingsError::Invalid(
                    "The selected OAuth callback is unavailable for this Agent Daemon.",
                ))?;
        let target = Target {
            app,
            connection: existing.map_or_else(Uuid::new_v4, |(binding, _)| binding.connection),
            revision: existing.map_or(0, |(_, revision)| revision),
            endpoint: Url::parse(catalog.endpoint())
                .map_err(|_| SettingsError::Invalid("Invalid MCP endpoint."))?,
        };
        let target = AuthorizationTarget {
            flow_target: target,
            existing,
            device,
            relay,
        };
        let attempts = self.authorization_attempts();
        let _setup = attempts.setup.try_lock().map_err(|_| {
            SettingsError::Invalid("Another MCP authorization is starting. Try again shortly.")
        })?;
        if !attempts.can_start(&target).await {
            return Err(SettingsError::Invalid(
                "An authorization is already pending or there are too many active attempts.",
            ));
        }
        let flow = super::start(Start {
            target: target.flow_target.clone(),
            initiator: Initiator { device, mode: if relay { CallbackMode::Relay } else { CallbackMode::Direct } },
            redirect_uri: redirect,
            registration: registration(application)?,
            scopes: application.scopes.clone(),
            challenge: None,
            expected_issuer: catalog.oauth_issuer(),
            network: network(application, &target.flow_target.endpoint).map_err(|_| SettingsError::Invalid("Invalid MCP OAuth network configuration."))?,
        }).await.map_err(|_| SettingsError::Invalid("Could not start authorization with the MCP provider. Check its registration and callback settings."))?;
        let authorization_url = flow.authorization_url().as_str().to_owned();
        let id = attempts.insert(target, flow).await;
        Ok(AuthorizationStart {
            id,
            authorization_url,
        })
    }

    pub(crate) async fn authorization_status(
        &self,
        id: Uuid,
        device: Option<Uuid>,
    ) -> Result<AuthorizationStatus, SettingsError> {
        self.authorization_attempts()
            .status(id, device.ok_or(DEVICE_REQUIRED)?)
            .await
            .ok_or(SettingsError::Missing)
    }

    pub(crate) async fn cancel_authorization(
        &self,
        id: Uuid,
        device: Option<Uuid>,
    ) -> Result<(), SettingsError> {
        self.authorization_attempts()
            .cancel(id, device.ok_or(DEVICE_REQUIRED)?)
            .await
            .then_some(())
            .ok_or(SettingsError::Missing)
    }

    pub(crate) async fn browser_callback(
        &self,
        query: &str,
        authority: &str,
    ) -> Result<(), SettingsError> {
        self.complete_authorization(query, Ingress::Browser { authority })
            .await
    }

    pub(crate) async fn relay_callback(
        &self,
        id: Uuid,
        device: Uuid,
        query: String,
    ) -> Result<(), SettingsError> {
        self.complete_authorization(&query, Ingress::Relay { id, device })
            .await
    }

    async fn complete_authorization(
        &self,
        query: &str,
        ingress: Ingress<'_>,
    ) -> Result<(), SettingsError> {
        let PendingExchange {
            id,
            target,
            existing,
            device,
            flow,
            callback,
        } = self
            .authorization_attempts()
            .take(query, ingress)
            .await
            .ok_or(INVALID_RESPONSE)?;
        let source = ingress.source();
        let registry = self.clone();
        tokio::spawn(async move {
            let prepared = match registry
                .store()
                .mcp_authorization_current(target.app, existing, device)
                .await
            {
                Ok(true) => match flow.complete(&target, source, callback).await {
                    Ok(grant) => registry.prepare_grant(&target, grant).await,
                    Err(Error::Denied) => Err(AuthorizationStatus::Denied {
                        message: "Authorization was declined.",
                    }),
                    Err(_) => Err(failure("The MCP provider rejected authorization.")),
                },
                Ok(false) => Err(failure(
                    "The MCP connection or paired device changed. Start again from Connect Apps.",
                )),
                Err(_) => Err(failure("Could not verify the MCP authorization target.")),
            };
            registry
                .authorization_attempts()
                .finish(id, async {
                    match prepared {
                        Ok((entry, credential)) => {
                            registry
                                .publish_grant(target.app, existing, device, entry, credential)
                                .await
                        }
                        Err(status) => status,
                    }
                })
                .await;
        });
        Ok(())
    }

    async fn prepare_grant(
        &self,
        target: &Target,
        grant: Grant,
    ) -> Result<(Entry, Secret), AuthorizationStatus> {
        let catalog = self
            .official_app(target.app)
            .ok_or_else(|| failure("This MCP app is unavailable."))?;
        let fields: Map<String, Value> = [
            "user_id",
            "account_id",
            "workspace_id",
            "user_name",
            "account_name",
            "user_email",
            "account_email",
            "workspace_name",
        ]
        .into_iter()
        .filter_map(|name| {
            grant
                .token_field(name)
                .map(|value| (name.to_owned(), value.clone()))
        })
        .collect();
        let identity = from_token_fields(&Value::Object(fields), catalog.requires_workspace())
            .ok_or_else(|| {
                failure(
                    "The MCP provider did not return a verifiable account and workspace identity.",
                )
            })?;
        let credential = serde_json::to_string(&grant)
            .map(Secret::from)
            .map_err(|_| failure("Could not protect the MCP authorization."))?;
        let mut entry = catalog.default_entry();
        entry.binding = Binding {
            connection: target.connection,
            connection_revision: 1,
        };
        entry.revision = 1;
        entry.configuration.official_app = Some(target.app);
        entry.configuration.account = Some(identity.label());
        entry.configuration.identity = Some(identity);
        entry.has_credential = true;
        entry.metadata.oauth_grant = true;
        entry.metadata.tools = self.probe_authorized(&entry, grant.access_token()).await
            .map_err(|_| failure("The authorized MCP endpoint could not be reached or did not provide its tools."))?;
        entry.metadata.status = Status::Connected;
        Ok((entry, credential))
    }

    async fn publish_grant(
        &self,
        app: Uuid,
        existing: Option<(Binding, i64)>,
        device: Uuid,
        entry: Entry,
        credential: Secret,
    ) -> AuthorizationStatus {
        match self
            .store()
            .save_mcp_grant(app, entry, existing, device, credential)
            .await
        {
            Ok(GrantSave::Saved) => {
                if let Some((binding, _)) = existing {
                    self.discard_transport(binding);
                }
                AuthorizationStatus::Connected
            }
            Ok(GrantSave::Changed) => {
                failure("The MCP connection changed. Refresh Connect Apps and try again.")
            }
            Ok(GrantSave::DifferentIdentity) => failure(
                "The provider returned a different account or workspace. Reconnect using the original account.",
            ),
            Err(_) => failure("Could not save the MCP authorization."),
        }
    }
}

fn registration(config: &McpOAuthApp) -> Result<Registration, SettingsError> {
    match config.registration {
        McpOAuthRegistration::Dcr => Ok(Registration::Dynamic),
        McpOAuthRegistration::Cimd => config
            .cimd_url
            .as_deref()
            .and_then(|value| Url::parse(value).ok())
            .map(Registration::ClientMetadata)
            .ok_or(SettingsError::Invalid(
                "Configure a valid client metadata URL.",
            )),
        McpOAuthRegistration::Preregistered | McpOAuthRegistration::ControlledFixture => {
            let client_id = config.client_id.clone().ok_or(SettingsError::Invalid(
                "Configure the registered OAuth client ID.",
            ))?;
            let client_secret = config
                .client_secret_env
                .as_ref()
                .map(|name| {
                    std::env::var(name).map_err(|_| {
                        SettingsError::Invalid(
                            "The OAuth client secret is missing from the Agent Daemon environment.",
                        )
                    })
                })
                .transpose()?;
            Ok(Registration::Preregistered {
                client_id,
                client_secret,
            })
        }
    }
}

pub(super) fn network(config: &McpOAuthApp, endpoint: &Url) -> Result<Network, Error> {
    let mut network = Network::default();
    if config.registration == McpOAuthRegistration::ControlledFixture {
        network.trust_origin(endpoint)?;
    }
    Ok(network)
}

fn failure(message: &'static str) -> AuthorizationStatus {
    AuthorizationStatus::Failed { message }
}
