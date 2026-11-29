import { useCallback, useEffect, useState } from "react";
import { pairService } from "./pairing.ts";
import type { LocalAgentDaemon } from "./shell.ts";

export interface LocalDaemonController {
  autostart: boolean;
  ready: boolean;
  attached: boolean;
  checking: boolean;
  pairing: boolean;
  error: string;
  check: () => Promise<void>;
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
  const [checking, setChecking] = useState(false);
  const [pairing, setPairing] = useState(false);

  const check = useCallback(async (initialize = true) => {
    setError("");
    setChecking(true);
    try {
      const readiness = await daemon.ensure(initialize);
      setReady(readiness !== null);
      setAttached(readiness?.attached === true);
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
      setError(typeof cause === "string" ? cause : "Could not pair the local Agent Daemon.");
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
