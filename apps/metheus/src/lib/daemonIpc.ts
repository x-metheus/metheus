import { commands, type CancellationHandle, type CancellationId, type ConnectionScope, type ShellError } from "./generated/bindings.ts";
import type { DisplayProblem } from "./i18n/problems/types.ts";
import { decodeProblem, problemFromError, ProblemError, shellNotice } from "./problems.ts";

export class DaemonError extends ProblemError {
  constructor(readonly status: number | undefined, problem: DisplayProblem & { message?: string }, options?: ErrorOptions) {
    super(problem, problem.message, options);
  }

  get code() { return this.problem.code; }
}

export type NativeResult<T> = { status: "ok"; data: T } | { status: "error"; error: ShellError };

export async function resultOf<T>(call: Promise<NativeResult<T>>): Promise<T> {
  const result = await call.catch((cause: unknown) => {
    throw new DaemonError(undefined, shellNotice(cause), { cause });
  });
  if (result.status === "ok") return result.data;
  const { error } = result;
  if (decodeProblem(error) || error?.code === "protocol_version_mismatch") throw error;
  throw new DaemonError(undefined, { code: "shell_command_failed" });
}

let protocolVersion: number | undefined;

export function desktopProtocolVersion(): number {
  if (protocolVersion === undefined) throw new Error("Desktop bootstrap has not completed.");
  return protocolVersion;
}

export async function daemonBootstrap() {
  try {
    const bootstrap = await resultOf(commands.bootstrap());
    protocolVersion = bootstrap.protocol.version;
    return bootstrap;
  } catch (cause) {
    if (problemFromError(cause).code === "shell_connection_changed") throw connectionChanged();
    throw cause;
  }
}

export function connectionChanged(): DaemonError {
  return new DaemonError(undefined, { code: "desktop_connection_changed" });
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
