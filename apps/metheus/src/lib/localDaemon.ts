import { useCallback, useEffect, useState } from "react";
import { resultOf } from "./daemonIpc.ts";
import { commands, type ConnectionGeneration, type LocalDaemonInfo } from "./generated/bindings.ts";
import { clearProtocolMismatch, nativeProtocolMismatch, protocolMismatch, reportProtocolMismatch } from "./daemonProtocol.ts";
import { pairService } from "./pairing.ts";
import type { DisplayProblem } from "./i18n/problems/types.ts";
import { decodeProblem, shellNotice } from "./problems.ts";

export interface LocalDaemonController {
  autostart: boolean;
  ready: boolean;
  attached: boolean;
  checking: boolean;
  pairing: boolean;
  error: DisplayProblem | undefined;
  check: (initialize?: boolean, retry?: true) => Promise<void>;
  pairLocal: () => Promise<void>;
  setAutostart: (enabled: boolean) => Promise<void>;
}

export function useLocalDaemon(
  daemon: LocalDaemonInfo,
  paired: boolean,
  connectionGeneration: ConnectionGeneration,
): LocalDaemonController {
  const [autostart, setAutostartState] = useState(daemon.autostart);
  const [ready, setReady] = useState(false);
  const [attached, setAttached] = useState(false);
  const [error, setError] = useState<DisplayProblem>();
  const [checking, setChecking] = useState(paired && daemon.paired);
  const [pairing, setPairing] = useState(false);

  const check = useCallback(async (initialize = true, retry?: true) => {
    const mismatch = protocolMismatch(daemon.baseUrl, connectionGeneration);
    setChecking(true);
    try {
      const readiness = await resultOf(commands.ensureLocalDaemon(initialize, retry ?? null, connectionGeneration));
      setError(undefined);
      const version = readiness?.protocolVersion ?? undefined;
      if (version !== undefined) reportProtocolMismatch(daemon.baseUrl, version, undefined, connectionGeneration);
      setReady(readiness !== null && version === undefined);
      setAttached(readiness?.attached === true && version === undefined);
      if (readiness && version === undefined && mismatch) {
        clearProtocolMismatch(mismatch);
      }
    } catch (cause) {
      setReady(false);
      setAttached(false);
      setError(nativeProtocolMismatch(cause, daemon.baseUrl, true, undefined, connectionGeneration)
        ? undefined : shellNotice(cause, { code: "shell_local_daemon_start_failed" }));
    } finally {
      setChecking(false);
    }
  }, [daemon, connectionGeneration]);

  useEffect(() => {
    if (paired && daemon.paired) void check(false);
  }, [check, daemon.paired, paired]);

  const setAutostart = useCallback(async (enabled: boolean) => {
    await resultOf(commands.setDaemonAutostart(enabled, connectionGeneration));
    setAutostartState(enabled);
  }, [connectionGeneration]);

  const pairLocal = useCallback(async () => {
    setPairing(true);
    setError(undefined);
    try {
      const request = await resultOf(commands.localDaemonPairingCode(connectionGeneration));
      await pairService(request, setError, connectionGeneration);
    } catch (cause) {
      if (!nativeProtocolMismatch(cause, daemon.baseUrl, true, undefined, connectionGeneration)) {
        setError(decodeProblem(cause) ?? shellNotice(cause, { code: "shell_pairing_code_unavailable" }));
      }
    } finally {
      setPairing(false);
    }
  }, [daemon, connectionGeneration]);

  return {
    autostart,
    ready,
    attached,
    checking,
    pairing,
    error,
    check,
    pairLocal,
    setAutostart,
  };
}
