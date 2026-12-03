import { useCallback, useEffect, useState } from "react";
import { clearProtocolMismatch, nativeProtocolMismatch, protocolMismatch, reportProtocolMismatch } from "./daemonProtocol.ts";
import { pairService } from "./pairing.ts";
import type { LocalAgentDaemon } from "./shell.ts";

export interface LocalDaemonController {
  autostart: boolean;
  ready: boolean;
  attached: boolean;
  checking: boolean;
  pairing: boolean;
  error: string;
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
  const [error, setError] = useState("");
  const [checking, setChecking] = useState(paired && daemon.paired);
  const [pairing, setPairing] = useState(false);

  const check = useCallback(async (initialize = true, retry?: true) => {
    const mismatch = protocolMismatch();
    setError("");
    setChecking(true);
    try {
      const readiness = await daemon.ensure(initialize, retry);
      const version = readiness?.protocolVersion;
      if (version !== undefined) reportProtocolMismatch(daemon.baseUrl, version);
      setReady(readiness !== null && version === undefined);
      setAttached(readiness?.attached === true && version === undefined);
      if (readiness && version === undefined && mismatch?.baseUrl === daemon.baseUrl) {
        clearProtocolMismatch(mismatch);
      }
    } catch (cause) {
      setReady(false);
      setAttached(false);
      setError(typeof cause === "string" ? cause : "Could not reach the local Agent Daemon.");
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
    setError("");
    try {
      await pairService(await daemon.pairingCode());
    } catch (cause) {
      if (!nativeProtocolMismatch(cause, daemon.baseUrl)) {
        setError(typeof cause === "string" ? cause : "Could not pair the local Agent Daemon.");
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
