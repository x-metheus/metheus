import { commands, type CancellationHandle, type CancellationId, type ConnectionGeneration, type ConnectionScope, type DaemonProtocol, type ShellError } from "./generated/bindings.ts";
import type { DisplayProblem } from "./i18n/problems/types.ts";
import { decodeProblem, decodeShellProblem, ProblemError, shellNotice } from "./problems.ts";

export class DaemonError extends ProblemError {
  constructor(readonly status: number | undefined, problem: DisplayProblem & { message?: string }, options?: ErrorOptions) {
    super(problem, problem.message, options);
  }

  get code() { return this.problem.code; }
}

export type NativeResult<T> = { status: "ok"; data: T } | { status: "error"; error: ShellError };

export function connectionChanged(): DaemonError {
  return new DaemonError(undefined, { code: "desktop_connection_changed" });
}

export function normalizeNotAgentDaemon(cause: unknown, field?: string): DisplayProblem | undefined {
  const problem = decodeShellProblem(cause);
  if (problem?.code === "shell_daemon_response_invalid" && problem.field === "baseUrl") {
    return field ? { code: "desktop_not_agent_daemon", field } : { code: "desktop_not_agent_daemon" };
  }
  return undefined;
}

export async function resultOf<T>(call: Promise<NativeResult<T>>): Promise<T> {
  const result = await call.catch((cause: unknown) => {
    const notice = shellNotice(cause);
    if (notice.code === "shell_connection_changed") throw connectionChanged();
    throw new DaemonError(undefined, notice, { cause });
  });
  if (result.status === "ok") return result.data;
  const { error } = result;
  if (error?.code === "shell_connection_changed") throw connectionChanged();
  if (decodeProblem(error) || error?.code === "protocol_version_mismatch") throw error;
  throw new DaemonError(undefined, { code: "shell_command_failed" });
}

export interface ActiveConnectionSnapshot {
  paired: boolean;
  local: boolean;
  baseUrl: string | null;
  connectionGeneration: ConnectionGeneration;
  protocolVersion: number;
}

let desktopProtocol: DaemonProtocol | undefined;
let watchedConnection: ActiveConnectionSnapshot | undefined;

export function setDesktopProtocol(protocol: DaemonProtocol): void {
  desktopProtocol = protocol;
}

export function setWatchedConnection(snapshot: ActiveConnectionSnapshot | undefined): void {
  watchedConnection = snapshot;
}

function getDesktopProtocol(): DaemonProtocol {
  if (!desktopProtocol) throw new Error("Desktop bootstrap has not completed.");
  return desktopProtocol;
}

export function desktopProtocolVersion(): number {
  return getDesktopProtocol().version;
}

export function minimumDaemonProtocolVersion(): number {
  return getDesktopProtocol().minDaemonVersion;
}

export async function daemonBootstrap() {
  const bootstrap = await resultOf(commands.bootstrap());
  setDesktopProtocol(bootstrap.protocol);
  return bootstrap;
}

export async function currentConnectionSnapshot(): Promise<ActiveConnectionSnapshot> {
  if (watchedConnection) return watchedConnection;
  const snapshot = await daemonBootstrap();
  return {
    paired: snapshot.paired,
    local: snapshot.localDaemon.paired,
    baseUrl: snapshot.baseUrl,
    connectionGeneration: snapshot.connectionGeneration,
    protocolVersion: snapshot.protocol.version,
  };
}

export async function activeConnectionForScope(scope: ConnectionScope): Promise<ActiveConnectionSnapshot> {
  const current = await currentConnectionSnapshot();
  if (!current.paired || current.baseUrl !== scope.expectedOrigin || current.connectionGeneration !== scope.connectionGeneration) {
    throw connectionChanged();
  }
  return current;
}

export async function assertActiveScope(scope: ConnectionScope): Promise<number> {
  return (await activeConnectionForScope(scope)).protocolVersion;
}

export async function waitFor(ms: number, signal?: AbortSignal): Promise<void> {
  if (signal?.aborted) return;
  const { promise, resolve } = Promise.withResolvers<void>();
  const timer = setTimeout(resolve, ms);
  if (!signal) {
    await promise;
    return;
  }
  const cancel = () => {
    clearTimeout(timer);
    resolve();
  };
  signal.addEventListener("abort", cancel, { once: true });
  await promise;
  signal.removeEventListener("abort", cancel);
}

export async function withDaemonCancellation<T>(
  scope: ConnectionScope,
  signal: AbortSignal | undefined,
  run: (cancellationId: CancellationId | null) => Promise<NativeResult<T>>,
): Promise<T> {
  if (!signal) return resultOf(run(null));
  return withDaemonRequest(scope, signal, handle => run(handle.cancellationId));
}

export async function withDaemonRequest<T>(
  scope: ConnectionScope,
  signal: AbortSignal,
  run: (handle: CancellationHandle) => Promise<NativeResult<T>>,
): Promise<T> {
  signal.throwIfAborted();
  const handle = { ...scope, cancellationId: crypto.randomUUID() };
  await resultOf(commands.registerDaemonRequest(handle));
  const cancel = () => {
    void resultOf(commands.cancelDaemonRequest(handle)).catch(() => undefined);
  };
  if (signal.aborted) {
    cancel();
    signal.throwIfAborted();
  }
  signal.addEventListener("abort", cancel, { once: true });
  try {
    const result = await resultOf(run(handle));
    signal.throwIfAborted();
    return result;
  } catch (cause) {
    signal.throwIfAborted();
    // A rejected invocation may never have entered the Rust command to consume the handle.
    cancel();
    throw cause;
  } finally {
    signal.removeEventListener("abort", cancel);
  }
}
