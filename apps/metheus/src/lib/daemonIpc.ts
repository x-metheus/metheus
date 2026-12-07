import { commands, type CancellationId, type ConnectionScope, type ShellError } from "./generated/bindings.ts";
import { shellNotice } from "./problems.ts";
import { DaemonError } from "./serviceFetch.ts";

type NativeResult<T> = { status: "ok"; data: T } | { status: "error"; error: ShellError };

async function resultOf<T>(call: Promise<NativeResult<T>>): Promise<T> {
  const result = await call.catch((cause: unknown) => {
    throw new DaemonError(undefined, shellNotice(cause), { cause });
  });
  if (result.status === "error") throw result.error;
  return result.data;
}

export function daemonBootstrap() {
  return resultOf(commands.bootstrap());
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
    const result = await resultOf(run(handle.cancellationId));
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
