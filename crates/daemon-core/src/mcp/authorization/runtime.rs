//! Join OAuth, the connection registry, and the SQLite Store protected by OS permissions.

use metheus_protocol::{Problem, ProblemBody};
use serde_json::{Map, Value};
use url::Url;
use uuid::Uuid;

use crate::config::{McpOAuthApp, McpOAuthRegistration};
use crate::ephemeral_credentials::SecretValue;
use crate::mcp::{Binding, Entry, Registry, SettingsError, Status};
use crate::store::mcp::GrantSave;

use super::attempts::{
    AuthorizationStart, AuthorizationStatus, AuthorizationTarget, Ingress, PendingExchange,
};
use super::identity::from_token_fields;
use super::{CallbackMode, Error, Grant, Initiator, Network, Registration, Start, Target};

impl Registry {
    pub async fn start_authorization(
        &self,
        app: Uuid,
        connection: Option<Uuid>,
        device: Option<Uuid>,
        relay_redirect: Option<String>,
    ) -> Result<AuthorizationStart, SettingsError> {
        let device = device.ok_or(SettingsError::PairedDeviceRequired)?;
        let catalog = self.official_app(app).ok_or(SettingsError::AppNotFound)?;
        let settings = self.oauth_settings();
        let application = settings
            .authorization_app(catalog)
            .map_err(SettingsError::AuthorizationUnavailable)?;
        let existing = if let Some(connection) = connection {
            let entry = self
                .store()
                .mcp_entry(connection)
                .await?
                .filter(|entry| entry.belongs_to(app))
                .ok_or(SettingsError::ConnectionNotFound)?;
            if entry.configuration.endpoint != catalog.endpoint() {
                return Err(SettingsError::ConnectionEndpointChanged);
            }
            Some((entry.binding, entry.revision))
        } else {
            None
        };
        let relay = relay_redirect.is_some();
        let redirect =
            settings
                .redirect(relay_redirect.as_deref())
                .ok_or(SettingsError::invalid(
                    Problem::McpCallbackAddressInvalid,
                    "redirectUri",
                    "The selected OAuth callback is unavailable for this Agent Daemon.",
                ))?;
        let target = Target {
            app,
            connection: existing.map_or_else(Uuid::new_v4, |(binding, _)| binding.connection),
            revision: existing.map_or(0, |(_, revision)| revision),
            endpoint: Url::parse(catalog.endpoint()).map_err(|_| {
                SettingsError::OauthConfigurationInvalid("Invalid official MCP endpoint.")
            })?,
        };
        let target = AuthorizationTarget {
            flow_target: target,
            existing,
            device,
            relay,
        };
        let attempts = self.authorization_attempts();
        let setup = attempts.setup.try_lock();
        attempts.check_start(&target).await?;
        let _setup = setup.map_err(|_| SettingsError::AuthorizationBusy)?;
        let flow = super::start(Start {
            target: target.flow_target.clone(),
            initiator: Initiator {
                device,
                mode: if relay {
                    CallbackMode::Relay
                } else {
                    CallbackMode::Direct
                },
            },
            redirect_uri: redirect,
            registration: registration(application)?,
            scopes: application.scopes.clone(),
            challenge: None,
            expected_issuer: catalog.oauth_issuer(),
            network: network(application, &target.flow_target.endpoint).map_err(|_| {
                SettingsError::OauthConfigurationInvalid("Invalid MCP OAuth network configuration.")
            })?,
        })
        .await
        .map_err(|error| {
            tracing::warn!(%error, "Could not start MCP authorization");
            match error {
                Error::InvalidSetup => SettingsError::OauthConfigurationInvalid(
                    "Invalid MCP OAuth registration or callback configuration.",
                ),
                _ => SettingsError::AuthorizationStartFailed,
            }
        })?;
        let authorization_url = flow.authorization_url().as_str().to_owned();
        let id = attempts.insert(target, flow).await;
        Ok(AuthorizationStart {
            id,
            authorization_url,
        })
    }

    pub async fn authorization_status(
        &self,
        id: Uuid,
        device: Option<Uuid>,
    ) -> Result<AuthorizationStatus, SettingsError> {
        self.authorization_attempts()
            .status(id, device.ok_or(SettingsError::PairedDeviceRequired)?)
            .await
            .ok_or(SettingsError::AttemptNotFound)
    }

    pub async fn cancel_authorization(
        &self,
        id: Uuid,
        device: Option<Uuid>,
    ) -> Result<(), SettingsError> {
        self.authorization_attempts()
            .cancel(id, device.ok_or(SettingsError::PairedDeviceRequired)?)
            .await
            .then_some(())
            .ok_or(SettingsError::AttemptNotFound)
    }

    pub async fn browser_callback(
        &self,
        query: &str,
        authority: &str,
    ) -> Result<(), SettingsError> {
        self.complete_authorization(query, Ingress::Browser { authority })
            .await
    }

    pub async fn relay_callback(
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
            .ok_or(SettingsError::CallbackInvalid)?;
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
                        problem: ProblemBody::new(
                            Problem::McpAuthorizationDenied,
                            "Authorization was declined.".into(),
                        ),
                    }),
                    Err(Error::Expired) => Err(AuthorizationStatus::failed(
                        Problem::McpAuthorizationExpired,
                        "MCP authorization expired.",
                    )),
                    Err(error) => {
                        tracing::warn!(%error, "Could not complete MCP authorization");
                        Err(AuthorizationStatus::failed(
                            Problem::McpAuthorizationFailed,
                            "The MCP provider did not complete authorization.",
                        ))
                    }
                },
                Ok(false) => Err(AuthorizationStatus::failed(
                    Problem::McpAuthorizationTargetChanged,
                    "The MCP connection or paired device changed during authorization.",
                )),
                Err(error) => Err(storage_failure(
                    &error,
                    "Could not verify the MCP authorization target.",
                )),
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
    ) -> Result<(Entry, SecretValue), AuthorizationStatus> {
        let catalog = self.official_app(target.app).ok_or_else(|| {
            AuthorizationStatus::failed(Problem::McpAppNotFound, "This MCP app is unavailable.")
        })?;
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
                AuthorizationStatus::failed(
                    Problem::McpAuthorizationIdentityMissing,
                    "The MCP provider did not return a verifiable account and workspace identity.",
                )
            })?;
        let credential = serde_json::to_string(&grant)
            .map(SecretValue::from)
            .map_err(|error| {
                storage_failure(&error.into(), "Could not protect the MCP authorization.")
            })?;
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
            .map_err(|_| AuthorizationStatus::failed(Problem::McpAuthorizedEndpointUnavailable, "The authorized MCP endpoint could not be reached or did not provide its tools."))?;
        entry.metadata.status = Status::Connected;
        Ok((entry, credential))
    }

    async fn publish_grant(
        &self,
        app: Uuid,
        existing: Option<(Binding, i64)>,
        device: Uuid,
        entry: Entry,
        credential: SecretValue,
    ) -> AuthorizationStatus {
        match self
            .store()
            .save_mcp_grant(
                app,
                entry,
                existing,
                device,
                credential,
                self.reviews().clone(),
            )
            .await
        {
            Ok(GrantSave::Saved) => {
                if let Some((binding, _)) = existing {
                    self.discard_transport(binding);
                }
                AuthorizationStatus::Connected
            }
            Ok(GrantSave::Changed) => AuthorizationStatus::failed(
                Problem::McpAuthorizationTargetChanged,
                "The MCP connection changed during authorization.",
            ),
            Ok(GrantSave::DifferentIdentity) => AuthorizationStatus::failed(
                Problem::McpAuthorizationIdentityChanged,
                "The provider returned a different account or workspace. Reconnect using the original account.",
            ),
            Err(error) => storage_failure(&error, "Could not save the MCP authorization."),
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
            .ok_or(SettingsError::OauthConfigurationInvalid(
                "Configure a valid client metadata URL.",
            )),
        McpOAuthRegistration::Preregistered | McpOAuthRegistration::ControlledFixture => {
            let client_id =
                config
                    .client_id
                    .clone()
                    .ok_or(SettingsError::OauthConfigurationInvalid(
                        "Configure the registered OAuth client ID.",
                    ))?;
            let client_secret = config
                .client_secret_env
                .as_ref()
                .map(|name| {
                    std::env::var(name).map_err(|_| {
                        SettingsError::OauthConfigurationInvalid(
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

fn storage_failure(error: &anyhow::Error, message: &'static str) -> AuthorizationStatus {
    crate::logging::failure("storage_failed", message, error);
    AuthorizationStatus::failed(Problem::StorageFailed, message)
}
