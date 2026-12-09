import { useCallback, useEffect, useState } from "react";
import { daemonBootstrap, minimumDaemonProtocolVersion, resultOf } from "./daemonIpc.ts";
import { commands, type ConnectionGeneration, type LocalDaemonInfo, type LocalLifecycleMode } from "./generated/bindings.ts";
import { clearProtocolMismatch, nativeProtocolMismatch, protocolMismatch, recordDaemonHealthProtocol, reportHealthProtocolMismatch } from "./daemonProtocol.ts";
import { connectionState, pairService } from "./pairing.ts";
import type { DisplayProblem } from "./i18n/problems/types.ts";
import { decodeProblem, shellNotice } from "./problems.ts";

export interface LocalDaemonController {
  mode: LocalLifecycleMode | null;
  modeProblem?: DisplayProblem | undefined;
  canSetMode: boolean;
  managed: boolean;
  attached: boolean;
  checking: boolean;
  error: DisplayProblem | undefined;
  check: (initialize?: boolean, retry?: true) => Promise<boolean>;
  pairLocal: (signal: AbortSignal) => Promise<void>;
  setMode: (mode: LocalLifecycleMode) => Promise<void>;
}

export function useLocalDaemon(
  daemon: LocalDaemonInfo,
  paired: boolean,
  connectionGeneration: ConnectionGeneration,
  daemonRecoveryStarts = 0,
): LocalDaemonController {
  const [mode, setModeState] = useState(daemon.mode);
  const [modeProblem, setModeProblem] = useState(() => daemon.problem ? shellNotice(daemon.problem) : undefined);
  const [managed, setManaged] = useState(daemon.managed);
  const [attached, setAttached] = useState(false);
  const [error, setError] = useState<DisplayProblem>();
  const [checking, setChecking] = useState(paired && daemon.paired);

  const check = useCallback(async (initialize = true, retry?: true) => {
    const mismatch = protocolMismatch(daemon.baseUrl, connectionGeneration);
    setChecking(true);
    try {
      const readiness = await resultOf(commands.ensureLocalDaemon(initialize, retry ?? null, connectionGeneration));
      if (connectionState().connectionGeneration !== connectionGeneration) return false;
      setError(initialize && !readiness ? { code: "shell_local_daemon_missing" } : undefined);
      const compatible = readiness !== null && readiness.protocolVersion >= minimumDaemonProtocolVersion();
      if (readiness && !compatible) reportHealthProtocolMismatch(daemon.baseUrl, readiness.protocolVersion, undefined, connectionGeneration);
      if (compatible && readiness.attached) {
        recordDaemonHealthProtocol({ expectedOrigin: daemon.baseUrl, connectionGeneration }, readiness.protocolVersion);
      }
      setAttached(compatible && readiness.attached);
      setManaged(compatible && readiness.managed);
      if (compatible && mismatch?.reason === "daemon-too-old") clearProtocolMismatch(mismatch);
      return compatible;
    } catch (cause) {
      if (connectionState().connectionGeneration !== connectionGeneration) return false;
      setAttached(false);
      setManaged(false);
      setError(nativeProtocolMismatch(cause, daemon.baseUrl, true, undefined, connectionGeneration)
        ? undefined : shellNotice(cause, { code: "shell_local_daemon_start_failed" }));
      return false;
    } finally {
      setChecking(false);
    }
  }, [daemon, connectionGeneration]);

  useEffect(() => {
    if (paired && daemon.paired) void check(false);
  }, [check, daemon.paired, daemonRecoveryStarts, paired]);

  const setMode = useCallback(async (next: LocalLifecycleMode) => {
    try {
      await resultOf(commands.setLocalDaemonMode(next, connectionGeneration));
      setModeState(next);
      setModeProblem(undefined);
    } catch (error) {
      // The mode file can be saved even if the OS login item could not be updated.
      const snapshot = await daemonBootstrap().catch(() => undefined);
      if (snapshot?.connectionGeneration === connectionGeneration) {
        setModeState(snapshot.localDaemon.mode);
        setModeProblem(snapshot.localDaemon.problem ? shellNotice(snapshot.localDaemon.problem) : undefined);
      }
      throw error;
    }
  }, [connectionGeneration]);

  const pairLocal = useCallback(async (signal: AbortSignal) => {
    setError(undefined);
    try {
      const request = await resultOf(commands.localDaemonPairingCode(connectionGeneration));
      if (!signal.aborted) await pairService(request, setError, connectionGeneration);
    } catch (cause) {
      if (!signal.aborted && !nativeProtocolMismatch(cause, daemon.baseUrl, true, undefined, connectionGeneration)) {
        setError(decodeProblem(cause) ?? shellNotice(cause, { code: "shell_pairing_code_unavailable" }));
      }
    }
  }, [daemon, connectionGeneration]);

  return {
    mode,
    modeProblem,
    canSetMode: !paired || daemon.paired,
    managed,
    attached,
    checking,
    error,
    check,
    pairLocal,
    setMode,
  };
}
