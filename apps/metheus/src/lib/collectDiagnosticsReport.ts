import { agentDaemon } from "./agentDaemon.ts";
import { getAutomaticUpdateChecks } from "./appUiStore.ts";
import { connectionChanged, daemonBootstrap, resultOf } from "./daemonIpc.ts";
import { ProtocolMismatch, protocolMismatch } from "./daemonProtocol.ts";
import { buildDiagnosticsReport, type DiagnosticProviderKind, type DiagnosticsReportInput } from "./diagnosticsReport.ts";
import { commands, type ConnectionScope } from "./generated/bindings.ts";
import type { Locale } from "./i18n/locale.ts";
import { connectionState } from "./pairing.ts";
import { problemFromError } from "./problems.ts";

async function collectProviderKinds(signal: AbortSignal, scope: ConnectionScope): Promise<DiagnosticProviderKind[]> {
  const [settings, providers] = await Promise.all([
    agentDaemon.settings(signal, scope),
    agentDaemon.providerConfigurations(signal, scope),
  ]);
  const kinds: DiagnosticProviderKind[] = [];
  for (const kind of ["anthropic", "openai"] as const) {
    if (settings.storedCredentials[kind] === true || settings.active?.provider === kind) kinds.push(kind);
  }
  if (providers.configurations.length > 0 || settings.active?.provider === "custom") kinds.push("openai-compatible");
  return kinds;
}

/** Collect the same report for copy and preview actions, scoped to the current connection. */
export async function collectDiagnosticsReport({ locale, includeProviderType, protocolBlock, signal }: {
  locale: Locale;
  includeProviderType: boolean;
  protocolBlock?: { mismatch: ProtocolMismatch; local: boolean } | undefined;
  signal: AbortSignal;
}): Promise<string> {
  const { serviceUrl, connectionGeneration } = connectionState();
  const bootstrap = await daemonBootstrap();
  if (bootstrap.connectionGeneration !== connectionGeneration ||
    (protocolBlock && protocolBlock.mismatch.connectionGeneration !== connectionGeneration)) throw connectionChanged();
  signal.throwIfAborted();

  const { baseUrl, localDaemon } = bootstrap;
  const mismatch = protocolBlock?.mismatch ?? protocolMismatch(serviceUrl, connectionGeneration) ??
    (!bootstrap.paired ? protocolMismatch(localDaemon.baseUrl, connectionGeneration) : undefined);
  const scope = baseUrl === null ? undefined : { expectedOrigin: baseUrl, connectionGeneration };
  const isLocal = bootstrap.paired ? localDaemon.paired
    : protocolBlock?.local ?? (mismatch !== undefined && mismatch.baseUrl === localDaemon.baseUrl);
  const desktopRequest = resultOf(commands.desktopDiagnostics()).catch(error => ({ code: problemFromError(error).code }));
  let daemon: DiagnosticsReportInput["daemon"];
  let providerKinds: DiagnosticsReportInput["providerKinds"];

  if (mismatch) {
    daemon = { kind: "unavailable", code: "protocol_version_mismatch", healthProtocolVersion: mismatch.daemonVersion };
  } else if (!scope) {
    daemon = { kind: "unavailable", code: bootstrap.problem ? problemFromError(bootstrap.problem).code : "device_pairing_required" };
  } else {
    try {
      daemon = { kind: "available", diagnostics: await agentDaemon.diagnostics(signal, scope) };
    } catch (error) {
      daemon = error instanceof ProtocolMismatch
        ? { kind: "unavailable", code: "protocol_version_mismatch", healthProtocolVersion: error.daemonVersion }
        : { kind: "unavailable", code: problemFromError(error).code };
    }
    signal.throwIfAborted();
    if (includeProviderType && daemon.kind === "available") {
      providerKinds = await collectProviderKinds(signal, scope).catch(() => null);
    }
  }
  const desktop = await desktopRequest;
  const current = await daemonBootstrap();
  if (current.connectionGeneration !== connectionGeneration || connectionState().connectionGeneration !== connectionGeneration) throw connectionChanged();
  signal.throwIfAborted();
  return buildDiagnosticsReport({
    desktop, daemon, locale, providerKinds,
    connectionKind: isLocal ? "local" : scope || mismatch ? "remote" : "disconnected",
    lifecycleMode: current.localDaemon.mode ?? (current.localDaemon.problem ? null : "legacy"),
    automaticUpdateChecks: getAutomaticUpdateChecks(),
  });
}
