import type { ProblemBody, ShellProblem } from "./generated/bindings.ts";
import { fillPlaceholders, placeholderPattern } from "./i18n/catalogs.ts";
import type { Locale } from "./i18n/locale.ts";
import { enProblemControls, enProblems } from "./i18n/problems/en.ts";
import { jaProblemControls, jaProblems } from "./i18n/problems/ja.ts";
import type { DesktopProblem, DisplayProblem } from "./i18n/problems/types.ts";
import { zhHansProblemControls, zhHansProblems } from "./i18n/problems/zh-Hans.ts";
import { zhHantProblemControls, zhHantProblems } from "./i18n/problems/zh-Hant.ts";

export const problemCatalogs = { en: enProblems, "zh-Hans": zhHansProblems, "zh-Hant": zhHantProblems, ja: jaProblems };
export const problemControls = {
  en: enProblemControls, "zh-Hans": zhHansProblemControls, "zh-Hant": zhHantProblemControls, ja: jaProblemControls,
} satisfies Record<Locale, typeof enProblemControls>;

export function decodeProblem(body: unknown): ProblemBody | undefined {
  if (typeof body !== "object" || body === null) return;
  const { code, message, field, output, params } = body as Record<string, unknown>;
  if (typeof code !== "string" || code.startsWith("desktop_") || !Object.hasOwn(enProblems, code) || typeof message !== "string") return;
  if ((field !== undefined && typeof field !== "string") || (output !== undefined && typeof output !== "string")) return;
  const template = enProblems[code as keyof typeof enProblems];
  for (const [, name] of template.matchAll(placeholderPattern)) {
    if (!name || !params || typeof params !== "object" || !Object.hasOwn(params, name)) return;
    const value = (params as Record<string, unknown>)[name];
    if (typeof value !== "string" && (typeof value !== "number" || !Number.isFinite(value))) return;
  }
  return body as ProblemBody;
}

type UnknownDaemonProblem = Extract<DesktopProblem, { code: "desktop_unknown_daemon_problem" }>;

export function decodeDaemonProblem(body: unknown): ProblemBody | UnknownDaemonProblem | undefined {
  if (typeof body !== "object" || body === null) return;
  const { code, message, field, output, params } = body as Record<string, unknown>;
  if (typeof code !== "string" || !/^[a-z][a-z0-9_]*$/.test(code) || code === "protocol_version_mismatch"
    || code.startsWith("shell_") || code.startsWith("desktop_")) return;
  if (Object.hasOwn(enProblems, code)) return decodeProblem(body);
  if (typeof message !== "string" || (field !== undefined && typeof field !== "string")
    || (output !== undefined && typeof output !== "string")
    || (params !== undefined && (params === null || typeof params !== "object" || Array.isArray(params)))) return;
  return { code: "desktop_unknown_daemon_problem", daemonCode: code };
}

export class ProblemError extends Error {
  constructor(readonly problem: DisplayProblem, message: string = problem.code, options?: ErrorOptions) {
    super(message, options);
  }
}

type ShellProblemBody = ProblemBody & ShellProblem;
export type ShellNotice = DisplayProblem & ShellProblem;

export function decodeShellProblem(error: unknown): ShellProblemBody | undefined {
  if (!error || typeof error !== "object" || !("code" in error)
    || typeof error.code !== "string" || !error.code.startsWith("shell_")) return;
  return decodeProblem(error as Record<string, unknown>) as ShellProblemBody | undefined;
}

export function shellNotice(error: unknown, fallback: ShellProblem = { code: "shell_command_failed" }): ShellNotice {
  return decodeShellProblem(error) ?? fallback;
}

export function problemFromError(error: unknown): DisplayProblem {
  return error instanceof ProblemError ? error.problem : decodeProblem(error) ?? { code: "shell_command_failed" };
}

export type NextAction = "openProviders" | "openCredentialVault" | "retry" | "reload" | "pairAgain";

const infrastructureAction: Partial<Record<DesktopProblem["code"], NextAction>> = {
  turn_provider_authentication_failed: "openProviders",
  turn_provider_rate_limited: "retry",
  turn_provider_unavailable: "retry",
  turn_daemon_interrupted: "retry",
};

export function isRetryableInfrastructure(problem: DisplayProblem): boolean {
  return Object.hasOwn(infrastructureAction, problem.code);
}

const nextAction: Partial<Record<DesktopProblem["code"], NextAction>> = {
  provider_unconfigured: "openProviders",
  provider_configuration_changed: "reload",
  provider_configuration_not_found: "reload",
  provider_revision_invalid: "reload",
  provider_model_not_listed: "reload",
  provider_discovery_failed: "retry",

  // native shell (#181)
  shell_command_failed: "retry",
  shell_keychain_unavailable: "reload",
  shell_pairing_save_failed: "pairAgain",
  shell_pairing_code_invalid: "pairAgain",
  shell_pairing_code_unavailable: "retry",
  shell_local_daemon_changed: "pairAgain",
  shell_local_daemon_unverified: "retry",
  shell_local_daemon_config_invalid: "retry",
  shell_local_daemon_port_required: "retry",
  shell_local_daemon_missing: "retry",
  shell_local_daemon_start_failed: "retry",
  shell_database_rebuild_required: "retry",
  shell_local_autostart_failed: "retry",
  shell_local_login_autostart_failed: "retry",
  shell_daemon_unreachable: "retry",
  shell_daemon_response_invalid: "retry",
  shell_daemon_certificate_untrusted: "retry",
  shell_browser_open_failed: "retry",
  // A transfer of the same attachment will hit shell_attachment_too_large again.
  shell_download_save_failed: "retry",
  shell_image_download_failed: "retry",
  shell_update_check_failed: "retry",
  shell_update_daemon_stop_failed: "retry",
  shell_update_download_failed: "retry",
  shell_update_install_failed: "retry",
  shell_mcp_callback_failed: "retry",
  ...infrastructureAction,

  // credentials and identity (#175)
  vault_credential_not_found: "reload",
  vault_revision_conflict: "reload",
  vault_encryption_failed: "retry",
  credential_request_selection_hosts_invalid: "openCredentialVault",
  // Card Responses (#176)
  card_not_found: "reload",
  card_closed: "reload",
  card_field_unknown: "reload",
  question_response_mismatch: "reload",
  // activity and approvals (#178)
  tool_vault_credential_missing: "openCredentialVault",
  // MCP (#174)
  mcp_app_not_found: "reload",
  mcp_connection_not_found: "reload",
  mcp_authorization_attempt_not_found: "retry",
  mcp_official_settings_managed: "reload",
  mcp_callback_address_invalid: "retry",
  mcp_callback_invalid: "retry",
  mcp_authorization_busy: "retry",
  mcp_authorization_start_failed: "retry",
  mcp_authorization_denied: "retry",
  mcp_authorization_failed: "retry",
  mcp_authorization_expired: "retry",
  mcp_authorization_target_changed: "reload",
  mcp_authorization_identity_changed: "retry",
  mcp_authorized_endpoint_unavailable: "retry",
  // request and storage (#173)
  request_invalid: "retry",
  request_pairing_secret_failed: "retry",
  storage_failed: "retry",
  storage_writer_unavailable: "reload",

  // desktop-local (#182)
  desktop_not_agent_daemon: "retry",
  desktop_card_response_unconfirmed: "retry",

  // remaining legacy codes (#205)
  event_cursor_invalid: "reload",
  pairing_code_rejected: "pairAgain",
  device_pairing_required: "pairAgain",
  device_not_found: "reload",
  scheduled_task_not_found: "reload",
  webhook_not_found: "reload",
  webhook_pending_full: "retry",
  webhook_ingress_busy: "retry",
  webhook_body_timeout: "retry",

  // Scheduled Action failures (#167 follow-up)
  scheduled_action_failed: "retry",
  scheduled_action_provider_setup_required: "openProviders",
};

export function problemField(problem: DisplayProblem | undefined, field: string, inputId: string, helpId?: string) {
  const error = problem?.field === field ? problem : undefined;
  const id = `${inputId}-error`;
  return {
    error, id,
    control: {
      "aria-invalid": error ? true as const : undefined,
      "aria-describedby": [helpId, error && id].filter(Boolean).join(" ") || undefined,
    },
  };
}

export function renderProblem(locale: Locale, problem: DisplayProblem) {
  const catalog = problemCatalogs[locale];
  if (!Object.hasOwn(catalog, problem.code)) {
    return { text: catalog.desktop_unknown_daemon_problem, action: undefined, output: undefined };
  }
  const template = catalog[problem.code];
  const text = "params" in problem
    ? fillPlaceholders(locale, template, problem.params)
    : template;
  return { text, action: nextAction[problem.code], output: problem.output };
}
