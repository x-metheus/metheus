import { useCallback, useEffect, useState } from "react";
import { clearProtocolMismatch, nativeProtocolMismatch, protocolMismatch, reportProtocolMismatch } from "./daemonProtocol.ts";
import { pairService } from "./pairing.ts";
import { shellNotice, type ShellNotice } from "./problems.ts";
import type { LocalAgentDaemon } from "./shell.ts";

export interface LocalDaemonController {
  autostart: boolean;
  ready: boolean;
  attached: boolean;
  checking: boolean;
  pairing: boolean;
  error: ShellNotice | undefined;
  check: (initialize?: boolean, retry?: true) => Promise<void>;
  pairLocal: () => Promise<void>;
  setAutostart: (enabled: boolean) => Promise<void>;
}

export function useLocalDaemon(
  daemon: LocalAgentDaemon,
  paired: boolean,
): LocalDaemonController {
  const [autostart, setAutostartState] = useState(daemon.autostart);
  const [ready, setReady] = useState(false);
  const [attached, setAttached] = useState(false);
  const [error, setError] = useState<ShellNotice>();
  const [checking, setChecking] = useState(paired && daemon.paired);
  const [pairing, setPairing] = useState(false);

  const check = useCallback(async (initialize = true, retry?: true) => {
    const mismatch = protocolMismatch(daemon.baseUrl);
    setChecking(true);
    try {
      const readiness = await daemon.ensure(initialize, retry);
      setError(undefined);
      const version = readiness?.protocolVersion;
      if (version !== undefined) reportProtocolMismatch(daemon.baseUrl, version);
      setReady(readiness !== null && version === undefined);
      setAttached(readiness?.attached === true && version === undefined);
      if (readiness && version === undefined && mismatch) {
        clearProtocolMismatch(mismatch);
      }
    } catch (cause) {
      setReady(false);
      setAttached(false);
      setError(nativeProtocolMismatch(cause, daemon.baseUrl)
        ? undefined : shellNotice(cause, { code: "shell_local_daemon_start_failed" }));
    } finally {
      setChecking(false);
    }
  }, [daemon]);

  useEffect(() => {
    if (paired && daemon.paired) void check(false);
  }, [check, daemon.paired, paired]);

  const setAutostart = useCallback(async (enabled: boolean) => {
    await daemon.setAutostart(enabled);
    setAutostartState(enabled);
  }, [daemon]);

  const pairLocal = useCallback(async () => {
    setPairing(true);
    setError(undefined);
    try {
      await pairService(await daemon.pairingCode());
    } catch (cause) {
      if (!nativeProtocolMismatch(cause, daemon.baseUrl)) {
        setError(shellNotice(cause, { code: "shell_pairing_code_unavailable" }));
      }
    } finally {
      setPairing(false);
    }
  }, [daemon]);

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
