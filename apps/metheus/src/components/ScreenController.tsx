import { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Spinner } from "@/components/ui/spinner";
import { agentDaemon, type ScreenCommand, type ScreenControl, type ScreenInput, type ScreenTransition } from "../lib/agentDaemon.ts";
import type { ConnectionScope, ScreenGrant } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { ScreenDisplay } from "./ScreenDisplay.tsx";
import { ScreenInputSurface } from "./ScreenInputSurface.tsx";

export function useTakeoverAction(disabled: boolean, onClick: () => void) {
  const { locale } = useDisplayLanguage();
  const id = useId();
  return {
    warning: <span id={id}>{translate(locale, "botScreen.help.scope")}</span>,
    button: <Button size="sm" aria-describedby={id} disabled={disabled} onClick={onClick}>
      {translate(locale, "botScreen.takeover")}
    </Button>,
  };
}

export type Intent = "takeover" | "reenter";
type Props = { botId: string; scope: ConnectionScope } & (
  | { intent: Intent; close: () => void; reenter?: never; request?: never }
  | { intent: "drawer"; reenter: () => void; close?: never; request?: never }
  | { intent: "assist"; request: string; close: () => void; reenter?: never }
);
type View = {
  status: ScreenControl["status"] | "checking" | "occupied" | "help_unavailable" | "disconnected" | Exclude<ScreenControl["reason"], "stop_unconfirmed" | undefined>;
  grant?: ScreenGrant;
  ready?: boolean;
  revision?: string;
};

// Each mount owns a fresh subscription. Only an explicit gesture can start a
// transition. A stale drawer or a reconnect must never take a new running Bot.
export function ScreenController({ botId, scope, intent, request, close, reenter }: Props) {
  const { locale } = useDisplayLanguage();
  const [view, setView] = useState<View>({ status: "checking" });
  const [actual, setActual] = useState(false);
  const actions = useRef<{
    change: (action: ScreenTransition, revision?: string) => void;
    connected: (grant: ScreenGrant) => void;
    send: (event: ScreenInput) => void;
    disconnect: () => void;
  } | null>(null);

  useLayoutEffect(() => {
    const stream = new AbortController();
    const signal = stream.signal;
    let deadline: ReturnType<typeof setTimeout>;
    let current: ScreenControl | undefined;
    let first = true;
    let accepting = false;
    let leaving = false;
    let sending = false;
    const pending: ScreenInput[] = [];

    function discard() {
      accepting = false;
      pending.length = 0;
      clearTimeout(deadline);
    }
    function disconnect() {
      if (signal.aborted) return;
      discard();
      stream.abort();
      setView({ status: "disconnected" });
    }
    function expectUpdate() {
      clearTimeout(deadline);
      deadline = setTimeout(disconnect, 10_000);
    }
    const post = (grant: ScreenControl, command: ScreenCommand) =>
      agentDaemon.changeScreenControl(botId, AbortSignal.any([signal, AbortSignal.timeout(5000)]), scope, grant, command);

    async function dispatch() {
      if (sending) return;
      sending = true;
      try {
        while (accepting && current && pending.length) await post(current, pending.shift()!);
      } catch {
        if (!leaving) disconnect();
      } finally {
        sending = false;
      }
    }
    function send(input: ScreenInput) {
      if (!accepting || signal.aborted) return;
      // Serialize authorized input within this grant only. Coalesce moves,
      // never drop an up event or replay a failed/uncertain delivery.
      const last = pending.at(-1);
      if (input.action === "event" && input.event.kind === "move" && last?.action === "event" && last.event.kind === "move") pending.pop();
      if (pending.length >= 128) return disconnect();
      pending.push(input);
      void dispatch();
    }
    function change(action: ScreenTransition, revision?: string) {
      if (signal.aborted || !current) return;
      if (action === "handback" && (leaving || revision !== current.revision)) return;
      discard();
      leaving = action === "handback";
      setView({ status: leaving ? "handing_back" : "stopping" });
      expectUpdate();
      void post(current, { action }).catch(disconnect);
    }
    function connected(grant: ScreenGrant) {
      if (signal.aborted || leaving || current?.status !== "controlled" || !current.controller || current.revision !== grant.revision) return;
      accepting = true;
      setView(view => view.grant === grant ? { ...view, ready: true } : view);
    }
    function receive(update: ScreenControl) {
      if (signal.aborted) return;
      discard();
      if (current && current.connection !== update.connection) return disconnect();
      current = update;
      const { status, controller, reason } = update;
      // Closing a viewer triggers a second stop to release held input. A
      // drawer gesture can arrive during that cleanup. Wait for its result
      // without ever applying this gesture to a later running session.
      if (first && intent === "assist") {
        first = false;
        const unavailable = () => {
          if (signal.aborted) return;
          disconnect();
          setView({ status: "help_unavailable" });
        };
        if (status !== "running") return unavailable();
        setView({ status: "stopping" });
        expectUpdate();
        void post(update, { action: "assist", request }).catch(unavailable);
        return;
      }
      if (first && (intent === "takeover" || status !== "stopping")) {
        first = false;
        if ((intent === "takeover" && status === "running") ||
          (intent === "reenter" && (status === "paused" || (status === "failed_to_stop" && reason !== "screen_lost" && reason !== "queue_full")))) return change("takeover");
      }
      if (status === "failed_to_stop" || status === "running" || status === "paused") {
        leaving = false;
      }
      if (status === "stopping" || status === "handing_back") expectUpdate();
      if (status === "controlled") setView(controller
        ? { status, revision: update.revision, grant: { connection: update.connection, revision: update.revision } }
        : { status: "occupied" });
      else if (status === "failed_to_stop" && reason && reason !== "stop_unconfirmed") setView({ status: reason });
      else setView({ status, revision: update.revision });
    }
    const visibility = () => { if (document.hidden) disconnect(); };
    document.addEventListener("visibilitychange", visibility);
    actions.current = { change, send, connected, disconnect };
    expectUpdate();
    if (document.hidden) disconnect();
    else void agentDaemon.controlScreen(botId, signal, scope, receive).then(disconnect, disconnect);
    return () => {
      document.removeEventListener("visibilitychange", visibility);
      actions.current = null;
      discard();
      stream.abort();
    };
  }, [botId, scope, intent, request]);

  const { grant } = view;
  const handback = () => actions.current?.change("handback", view.revision);
  const description = view.status === "queue_full" ? "botScreen.queue_full" : `botScreen.control.${view.status}` as const;
  // Bind the drawer gesture to the pause the user sees. Opening another stream
  // on click could silently apply it to a subsequent controller's pause.
  if (intent === "drawer") return <>
    <p role="status" className="w-full text-sm text-muted-foreground">{translate(locale,
      view.status === "paused" || view.status === "checking" ? "botScreen.paused" : description)}</p>
    {view.status !== "running" && <Button size="sm" disabled={view.status === "occupied" || view.status === "handing_back"} onClick={reenter}>{translate(locale, "botScreen.reenter")}</Button>}
    <Button size="sm" variant="outline" disabled={view.status !== "paused"} onClick={handback}>{translate(locale, "botScreen.handback")}</Button>
  </>;
  const retry = ["paused", "failed_to_stop", "storage", "executor_unavailable", "transition_in_progress", "handback_unconfirmed"].includes(view.status);
  return <Dialog open onOpenChange={open => { if (!open) close(); }}>
    <DialogContent className="flex h-[95dvh] w-[96vw] max-w-none flex-col gap-3 p-4 sm:max-w-none" closeLabel={translate(locale, "botScreen.closeViewer")}>
      <div className="flex flex-wrap items-center gap-3 pe-12">
        <DialogTitle>{translate(locale, "botScreen.title")}</DialogTitle>
        <DialogDescription aria-live="polite">{translate(locale, description)}</DialogDescription>
        {view.ready && <Button className="ms-auto" size="sm" variant="outline" onClick={() => setActual(!actual)}>
          {translate(locale, actual ? "botScreen.fit" : "botScreen.actualSize")}
        </Button>}
        {(view.status === "screen_lost" || view.status === "queue_full") && <Button size="sm" onClick={() => actions.current?.change("reopen")}>{translate(locale, "botScreen.reopen")}</Button>}
        {retry && <Button size="sm" onClick={() => actions.current?.change("takeover")}>{translate(locale, "botScreen.reenter")}</Button>}
        {(view.status === "controlled" || view.status === "paused") &&
          <Button size="sm" onClick={handback}>{translate(locale, "botScreen.handback")}</Button>}
      </div>
      <div className="flex min-h-0 flex-1 overflow-auto rounded-lg bg-muted">
        {grant ? <ScreenInputSurface ready={!!view.ready} send={input => actions.current?.send(input)}
          disconnect={() => actions.current?.disconnect()}>
          <ScreenDisplay botId={botId} scope={scope} grant={grant} actual={actual} ready={!!view.ready}
            connected={() => actions.current?.connected(grant)} disconnected={() => actions.current?.disconnect()} />
        </ScreenInputSurface> :
          <div className="m-auto flex items-center gap-2" role="status">
            {["checking", "stopping", "controlled", "handing_back"].includes(view.status) ? <Spinner aria-hidden /> :
              <Button variant="outline" onClick={close}>{translate(locale, "botScreen.closeViewer")}</Button>}
          </div>}
      </div>
    </DialogContent>
  </Dialog>;
}
