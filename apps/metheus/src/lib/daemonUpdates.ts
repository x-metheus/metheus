import { agentDaemon, DaemonError, type DaemonUpdateStatus } from "./agentDaemon.ts";
import { assertActiveScope, waitFor } from "./daemonIpc.ts";
import { clearProtocolMismatch, observePairedDaemonHealth, probeDaemonProtocol, protocolMismatch } from "./daemonProtocol.ts";
import type { ConnectionScope } from "./generated/bindings.ts";
import { ProblemError } from "./problems.ts";

const manualHints = {
  self_update_disabled: "daemonUpdate.manual.disabled",
  self_update_unsupported_platform: "daemonUpdate.manual.platform",
  self_update_managed: "daemonUpdate.manual.managed",
  self_update_not_writable: "daemonUpdate.manual.notWritable",
  self_update_unconfigured: "daemonUpdate.manual.unconfigured",
} as const;

export function daemonUpdateManualHint(reason: string) {
  if (Object.hasOwn(manualHints, reason)) return manualHints[reason as keyof typeof manualHints];
}

function responseLost(cause: unknown): boolean {
  if (!(cause instanceof DaemonError)) return false;
  if (cause.status === undefined) return cause.code === "shell_daemon_unreachable";
  return cause.code === "shell_daemon_response_invalid" && [502, 503, 504].includes(cause.status);
}

/** Install the confirmed target once, then wait for that version on the same Daemon Home. */
export async function installDaemonUpdate(scope: ConnectionScope, target: string, signal: AbortSignal): Promise<DaemonUpdateStatus> {
  const { instanceId } = await observePairedDaemonHealth(scope, signal);
  const postDeadline = new AbortController();
  const postSignal = AbortSignal.any([signal, postDeadline.signal]);
  try {
    // The daemon owns the install once accepted, even if the POST never returns.
    await Promise.race([
      agentDaemon.installUpdate(scope, target, postSignal),
      waitFor(10_000, postSignal).then(() => signal.throwIfAborted()),
    ]);
  } catch (cause) {
    if (!responseLost(cause)) throw cause;
  } finally {
    postDeadline.abort();
  }

  const deadline = new AbortController();
  const poll = AbortSignal.any([signal, deadline.signal]);
  const timer = setTimeout(() => deadline.abort(), 60_000);
  try {
    for (;;) {
      await waitFor(1_000, poll);
      await assertActiveScope(scope);
      poll.throwIfAborted();
      try {
        const status = await agentDaemon.updateStatus(scope, poll);
        if (status.version === target && (await observePairedDaemonHealth(scope, poll)).instanceId === instanceId) return status;
      } catch (cause) {
        // A loopback daemon may temporarily fail identity verification while its listener is down.
        if (!responseLost(cause) && !(cause instanceof DaemonError && cause.code === "shell_local_daemon_unverified")) throw cause;
      }
    }
  } catch (cause) {
    signal.throwIfAborted();
    if (!deadline.signal.aborted) throw cause;
    await assertActiveScope(scope);
    throw new ProblemError({ code: "shell_daemon_update_timeout", params: { target } });
  } finally {
    clearTimeout(timer);
  }
}

/** Refresh compatibility after confirmation of the running version. */
export async function refreshDaemonUpdateConnection(scope: ConnectionScope, signal?: AbortSignal): Promise<void> {
  const mismatch = protocolMismatch(scope.expectedOrigin, scope.connectionGeneration);
  await probeDaemonProtocol(scope.expectedOrigin, { pairedScope: scope, signal });
  if (mismatch?.reason === "daemon-too-old") clearProtocolMismatch(mismatch);
}
