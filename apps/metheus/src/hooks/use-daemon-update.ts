import { useCallback, useEffect, useRef, useState } from "react";
import { agentDaemon, type DaemonUpdateStatus } from "../lib/agentDaemon.ts";
import { watchAppUpdates } from "../lib/appUpdates.ts";
import { installDaemonUpdate, refreshDaemonUpdateConnection } from "../lib/daemonUpdates.ts";
import type { ConnectionScope } from "../lib/generated/bindings.ts";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { isCurrentConnection } from "../lib/pairing.ts";
import { problemFromError } from "../lib/problems.ts";

export interface DaemonUpdate {
  scope: ConnectionScope;
  status: DaemonUpdateStatus | undefined;
  installing: boolean;
  problem: DisplayProblem | undefined;
  /** Returns true once the running daemon version has been confirmed, even if refreshing the connection fails. */
  install: (version: string) => Promise<boolean>;
}

export function useDaemonUpdate(scope: ConnectionScope | undefined, connected: boolean, aboutOpen: boolean): DaemonUpdate | undefined {
  const [observation, setObservation] = useState<{ scope: ConnectionScope; status: DaemonUpdateStatus }>();
  const [installation, setInstallation] = useState<{ scope: ConnectionScope; pending: boolean; problem?: DisplayProblem }>();
  const read = useRef<AbortController | null>(null);
  const installRequest = useRef<AbortController | null>(null);
  const status = observation && observation.scope === scope ? observation.status : undefined;
  const currentInstall = installation?.scope === scope ? installation : undefined;

  useEffect(() => () => {
    read.current?.abort();
    installRequest.current?.abort();
    read.current = null;
    installRequest.current = null;
  }, [scope]);

  const refresh = useCallback(() => {
    if (!scope || !isCurrentConnection(scope) || installRequest.current) return;
    read.current?.abort();
    const controller = new AbortController();
    read.current = controller;
    void agentDaemon.updateStatus(scope, controller.signal).then(status => {
      if (!controller.signal.aborted && isCurrentConnection(scope)) setObservation({ scope, status });
    }, () => {
      if (!controller.signal.aborted && isCurrentConnection(scope)) setObservation(undefined);
    });
  }, [scope]);

  useEffect(() => {
    if (!connected) return;
    refresh();
    let checking = false;
    return watchAppUpdates(state => {
      const wasChecking = checking;
      checking = state.activity.kind === "checking";
      if (checking && !wasChecking) refresh();
    }, () => {});
  }, [connected, refresh]);

  useEffect(() => {
    if (aboutOpen) refresh();
  }, [aboutOpen, refresh]);

  async function install(version: string) {
    if (!scope || !isCurrentConnection(scope) || installRequest.current ||
      status?.state.kind !== "ready" || status.state.version !== version) return false;
    read.current?.abort();
    const controller = new AbortController();
    installRequest.current = controller;
    const { signal } = controller;
    setInstallation({ scope, pending: true });
    let confirmed = false;
    let problem: DisplayProblem | undefined;
    try {
      const status = await installDaemonUpdate(scope, version, signal);
      if (signal.aborted || !isCurrentConnection(scope)) return false;
      confirmed = true;
      setObservation({ scope, status });
      await refreshDaemonUpdateConnection(scope, signal);
    } catch (error) {
      problem = problemFromError(error);
    } finally {
      if (installRequest.current === controller) {
        installRequest.current = null;
        if (!signal.aborted && isCurrentConnection(scope)) {
          setInstallation({ scope, pending: false, ...(problem && { problem }) });
          refresh();
        }
      }
    }
    return confirmed;
  }

  return scope ? { scope, status, installing: currentInstall?.pending ?? false, problem: currentInstall?.problem, install } : undefined;
}
