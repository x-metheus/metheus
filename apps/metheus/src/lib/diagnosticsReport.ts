import type { DaemonDiagnostics, DesktopDiagnostics, LocalLifecycleMode } from "./generated/bindings.ts";
import { languageNames, type Locale } from "./i18n/locale.ts";

export type DiagnosticProviderKind = "anthropic" | "openai" | "openai-compatible";

export type DiagnosticsReportInput = {
  desktop: DesktopDiagnostics | { code: string };
  daemon: { kind: "available"; diagnostics: DaemonDiagnostics }
    | { kind: "unavailable"; code: string; healthProtocolVersion?: number };
  locale: Locale;
  connectionKind: "local" | "remote" | "disconnected";
  lifecycleMode: LocalLifecycleMode | "legacy" | null;
  automaticUpdateChecks: boolean;
  providerKinds?: readonly DiagnosticProviderKind[] | null | undefined;
};

const errorCode = /^[a-z0-9_]{1,64}$/;
const target = /^metheus(?:_(?:agent_daemon|credential_redaction|daemon_instance|logging|private_fs|protocol))?(?:::[a-zA-Z_][a-zA-Z0-9_]*)*$/;
const timestamp = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d{1,9})?(?:Z|\+00:00)$/;
// credential-files was renamed to private-fs; panic records from earlier builds keep the old path.
const sourceLocation = /^(?:apps\/(?:metheus\/src-tauri|agent-daemon)|crates\/(?:credential-files|credential-redaction|daemon-instance|logging|private-fs|protocol))\/(?:[-_a-zA-Z0-9]+\/)*[-_a-zA-Z0-9]+\.rs:[1-9]\d{0,9}$/;
const osVersion = /^\d{1,6}(?:\.\d{1,6}){0,2}$/;
// SemVer suffixes permit arbitrary labels. Only the numeric version is shared.
const version = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-(?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*)(?:\.(?:0|[1-9]\d*|\d*[a-zA-Z-][0-9a-zA-Z-]*))*)?(?:\+[0-9a-zA-Z-]+(?:\.[0-9a-zA-Z-]+)*)?$/;
const operatingSystems = ["linux", "macos", "windows"];
const architectures = ["aarch64", "x86_64", "x86", "arm", "riscv64", "loongarch64", "powerpc64", "s390x"];
const providerKinds = ["anthropic", "openai", "openai-compatible"] as const;

function checked(value: unknown, pattern: RegExp, fallback = "invalid"): string {
  return typeof value === "string" && value.length <= 256 && pattern.test(value) ? value : fallback;
}

function choice(value: unknown, choices: readonly string[]): string {
  return typeof value === "string" && choices.includes(value) ? value : "invalid";
}

function releaseVersion(value: unknown): string {
  if (typeof value !== "string" || value.length > 256) return "invalid";
  const match = version.exec(value);
  return match ? `${match[1]}.${match[2]}.${match[3]}` : "invalid";
}

function unsignedInteger(value: unknown): string {
  return typeof value === "number" && Number.isInteger(value) && value >= 0 && value <= 0xffffffff ? String(value) : "invalid";
}

function formatTimestamp(value: unknown): string {
  const text = checked(value, timestamp);
  return Number.isFinite(Date.parse(text)) ? text : "invalid";
}

function processDetails(data: DesktopDiagnostics | DaemonDiagnostics): string[] {
  const os = choice(data.os, operatingSystems);
  const platform = data.osVersion == null ? os : `${os} ${checked(data.osVersion, osVersion)}`;
  return [
    `Protocol version: ${unsignedInteger(data.protocolVersion)}`,
    `OS: ${platform}`,
    `Architecture: ${choice(data.arch, architectures)}`,
  ];
}

function processHistory(data: DesktopDiagnostics | DaemonDiagnostics): string[] {
  const errors = Array.isArray(data.recentErrors) ? data.recentErrors.slice(0, 50) : [];
  const panic = data.lastPanic;
  return [
    "Recent errors:",
    ...(errors.length ? errors.map(error =>
      `  ${checked(error?.errorCode, errorCode)} ${checked(error?.target, target)} (${formatTimestamp(error?.timestamp)})`) : ["  none"]),
    ...(panic == null ? ["Last panic: none"] : [
      "Last panic:",
      `  Timestamp: ${formatTimestamp(panic.timestamp)}`,
      `  Version: ${releaseVersion(panic.version)}`,
      `  Location: ${checked(panic.location, sourceLocation, "redacted")}`,
    ]),
  ];
}

/** Format a shareable English report from the permitted diagnostic fields. */
export function buildDiagnosticsReport(input: DiagnosticsReportInput): string {
  const { desktop, daemon } = input;
  return [
    "Metheus Diagnostics Report",
    "",
    "App",
    ...("code" in desktop ? [`App diagnostics: unavailable: ${checked(desktop.code, errorCode)}`] : [
      `App version: ${releaseVersion(desktop.appVersion)}`,
      ...processDetails(desktop),
    ]),
    `Display Language: ${choice(input.locale, Object.keys(languageNames))}`,
    `Connection: ${choice(input.connectionKind, ["local", "remote", "disconnected"])}`,
    ...(input.connectionKind === "local" ? [
      `Local lifecycle mode: ${input.lifecycleMode === null ? "unavailable" : choice(input.lifecycleMode, ["background", "app-bound", "manual", "legacy"])}`,
    ] : []),
    `Automatic update checks: ${input.automaticUpdateChecks === true ? "on" : input.automaticUpdateChecks === false ? "off" : "invalid"}`,
    ...(input.providerKinds === null ? ["Provider types: unavailable"] : Array.isArray(input.providerKinds) ? [
      `Provider types: ${providerKinds.filter(kind => input.providerKinds?.includes(kind)).join(", ") || "none"}`,
    ] : []),
    ...("code" in desktop ? [] : processHistory(desktop)),
    "",
    "Agent Daemon",
    ...(daemon.kind === "available" ? [
      `Build version: ${releaseVersion(daemon.diagnostics.buildVersion)}`,
      ...processDetails(daemon.diagnostics),
      `Uptime: ${unsignedInteger(daemon.diagnostics.uptimeSeconds)} seconds`,
      ...processHistory(daemon.diagnostics),
    ] : [
      `unavailable: ${checked(daemon.code, errorCode)}`,
      ...(daemon.healthProtocolVersion === undefined ? [] : [`Protocol version (/health): ${unsignedInteger(daemon.healthProtocolVersion)}`]),
    ]),
  ].join("\n");
}
