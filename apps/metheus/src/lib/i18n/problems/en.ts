import { problemMessages } from "./types.ts";

export const enProblems = problemMessages({
  bot_not_found: "This Bot could not be found.",
  provider_unconfigured: "Set up a provider and choose a model to continue.",
  provider_switch_confirmation_required: "Switching providers or models can interrupt Bots working on this Agent Daemon. Confirm the switch to continue.",
  settings_storage_failed: "The Agent Daemon could not read or save these settings.",
  settings_request_invalid: "The Agent Daemon could not read the settings request.",
  provider_configuration_not_found: "This Provider Configuration is no longer available. Reload the provider list.",
  provider_configuration_changed: "This Provider Configuration changed. Reload it before editing again.",
  provider_revision_invalid: "Reload the Provider Configuration before saving it again.",
  provider_name_invalid: "Enter a provider name without control characters.",
  provider_base_url_invalid: "Enter a complete HTTP or HTTPS base URL without a username, password, query, or fragment.",
  provider_api_key_invalid: "Enter an API key using printable ASCII characters, with no spaces.",
  provider_api_key_required: "Enter an API key for this provider.",
  provider_api_key_must_be_omitted: "Leave the API key blank to connect without authentication.",
  provider_api_key_rejected: "The provider rejected the API key. Check or replace it.",
  provider_model_invalid: "Enter a model ID without leading or trailing spaces or control characters.",
  provider_model_not_listed: "The provider did not list this model. Reload the list and choose an available model.",
  provider_discovery_failed: "Could not load models from the provider. Check the base URL or try again.",
  provider_model_list_too_large: "The provider’s model list exceeds {max_mib} MiB. Use a provider URL that returns a smaller list.",
  web_search_api_key_invalid: "Enter a Web Search API key using printable ASCII characters, with no spaces.",
  web_search_default_provider_unconfigured: "Choose a Web Search provider with a saved API key, or save a key for this provider.",
});

export const enProblemControls = {
  openProviders: "Open Provider settings",
  openCredentialVault: "Open Credential Vault settings",
  retry: "Try again",
  reload: "Reload",
  pairAgain: "Pair again",
  details: "Details",
  readSettings: "Could not read Agent Daemon settings.",
  readProviders: "Could not load saved Provider Configurations.",
  updateProviders: "Could not update the Provider Configuration.",
  discoverModels: "Could not load models from the provider.",
  customProvidersUnavailable: "Update the Agent Daemon to use custom providers.",
};
