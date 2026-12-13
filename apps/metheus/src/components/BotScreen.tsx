import { type QueryClient, useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useRef, useState } from "react";
import { ScreenController, type Intent, useTakeoverAction } from "./ScreenController.tsx";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";
import { Spinner } from "@/components/ui/spinner";
import { agentDaemon, supportsBotCapabilities } from "../lib/agentDaemon.ts";
import { waitFor } from "../lib/daemonIpc.ts";
import type { ConnectionScope } from "../lib/generated/bindings.ts";
import type { BotCapabilities } from "../lib/generated/daemonApi.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";

function screenStatus(capabilities: BotCapabilities, scope: ConnectionScope) {
  if (!supportsBotCapabilities(scope)) return "incompatible";
  switch (capabilities.botComputer) {
    case "unsupported": case "paused": case "temporarily_unavailable": return capabilities.botComputer;
    case "available":
      switch (capabilities.screen) {
        case "idle": case "active": case "lost": case "queued": return capabilities.screen;
        default: return "incompatible";
      }
    default: return "temporarily_unavailable";
  }
}

type Status = ReturnType<typeof screenStatus> | "checking";
type View = { status: Status; preview?: string };

type Props = { botId: string; scope: ConnectionScope };

type Queue = { queue: BotCapabilities["queue"]; setQueue: (ticket: BotCapabilities["queue"]) => void };

function CancelOpen({ botId, scope, queue, setQueue, refresh }: Props & Queue & { refresh: () => void }) {
  const { locale } = useDisplayLanguage();
  const [pending, setPending] = useState(false);
  const controller = useRef<AbortController | null>(null);
  useEffect(() => () => controller.current?.abort(), [queue?.request, queue?.revision]);
  if (!queue) return null;
  async function cancel() {
    if (!queue || pending) return;
    setPending(true);
    const operation = new AbortController();
    controller.current = operation;
    try {
      await agentDaemon.cancelScreenOpen(botId, queue, AbortSignal.any([operation.signal, AbortSignal.timeout(10_000)]), scope);
      if (!operation.signal.aborted) setQueue(undefined);
    } catch {
      // Admission may have won. Probe the screen without replaying the open.
    }
    if (!operation.signal.aborted) {
      setPending(false);
      refresh();
    }
  }
  return <Button size="sm" variant="outline" disabled={pending} onClick={cancel}>{translate(locale, "botScreen.cancelOpen")}</Button>;
}

// Tickets must survive drawer remounts but expire with the connection's QueryClient.
// Frames and control grants stay out of this cache.
const openTickets = new WeakMap<QueryClient, Map<string, NonNullable<BotCapabilities["queue"]>>>();

export function BotScreen(props: Props) {
  const client = useQueryClient();
  const key = JSON.stringify([props.scope.expectedOrigin, props.scope.connectionGeneration, props.botId]);
  const [queue, updateQueue] = useState(() => openTickets.get(client)?.get(key));
  const setQueue = useCallback((ticket: BotCapabilities["queue"]) => {
    if (ticket) {
      const tickets = openTickets.get(client) ?? new Map();
      tickets.set(key, ticket);
      openTickets.set(client, tickets);
    } else {
      openTickets.get(client)?.delete(key);
    }
    updateQueue(ticket);
  }, [client, key]);
  const panel = useRef<HTMLDivElement>(null);
  const [visible, setVisible] = useState(() => !document.hidden);
  const [viewer, setViewer] = useState<{ open: boolean } | Intent | null>(null);
  useEffect(() => {
    let inView = true;
    const update = () => setVisible(inView && !document.hidden);
    const observer = typeof IntersectionObserver === "undefined" ? undefined : new IntersectionObserver(entries => {
      inView = entries.at(-1)?.isIntersecting ?? false;
      update();
    });
    if (panel.current) observer?.observe(panel.current);
    document.addEventListener("visibilitychange", update);
    return () => {
      observer?.disconnect();
      document.removeEventListener("visibilitychange", update);
    };
  }, []);
  return <div ref={panel} className="min-h-16 shrink-0">
    {typeof viewer === "string" ? <ScreenController {...props} intent={viewer} close={() => setViewer(null)} />
      : viewer ? <LiveViewer {...props} queue={queue} setQueue={setQueue} startDesktop={viewer.open} close={() => setViewer(null)} takeover={() => setViewer("takeover")} />
      : visible && <ScreenView {...props} queue={queue} setQueue={setQueue} watch={open => setViewer({ open })} control={setViewer} />}
  </div>;
}

function LiveViewer({ botId, scope, queue, setQueue, startDesktop, close, takeover }: Props & Queue & { startDesktop: boolean; close: () => void; takeover: () => void }) {
  const { locale } = useDisplayLanguage();
  const [actualSize, setActualSize] = useState(false);
  const [attempt, setAttempt] = useState({ open: startDesktop });
  const [view, setView] = useState<{ status: Status; jpeg?: string }>({ status: "checking" });
  const control = useTakeoverAction(!view.jpeg, takeover);
  const [hidden, setHidden] = useState(() => document.hidden);
  useEffect(() => {
    function visibility() {
      setHidden(document.hidden);
      setAttempt({ open: false });
      setView({ status: "checking" });
    }
    document.addEventListener("visibilitychange", visibility);
    return () => document.removeEventListener("visibilitychange", visibility);
  }, []);
  const stream = useRef<AbortController | null>(null);
  useEffect(() => {
    if (hidden) return;
    const controller = new AbortController();
    stream.current = controller;
    const { signal } = controller;
    let deadline: ReturnType<typeof setTimeout>;
    function disconnected() {
      if (signal.aborted) return;
      controller.abort();
      setView({ status: "temporarily_unavailable" });
    }
    function resetDeadline() {
      clearTimeout(deadline);
      deadline = setTimeout(disconnected, 10_000);
    }
    async function connect() {
      const bounded = () => AbortSignal.any([signal, AbortSignal.timeout(10_000)]);
      // Cold startup can outlive the open RPC. Re-probe without replaying it.
      let result = attempt.open ? await agentDaemon.openScreen(botId, bounded(), scope).catch(() => null) : null;
      if (signal.aborted) return;
      if (!result || result.botComputer === "temporarily_unavailable") {
        result = await agentDaemon.capabilities(botId, bounded(), scope);
      }
      while (!signal.aborted) {
        const status = screenStatus(result, scope);
        if (result.queue || (status !== "queued" && status !== "temporarily_unavailable")) setQueue(result.queue);
        if (status === "active") break;
        setView({ status });
        if (status !== "queued") return;
        await waitFor(2000, signal);
        if (signal.aborted) return;
        result = await agentDaemon.capabilities(botId, bounded(), scope);
      }
      if (signal.aborted) return;
      setView({ status: "checking" });
      resetDeadline();
      await agentDaemon.watchScreen(botId, signal, scope, jpeg => {
        if (signal.aborted) return;
        resetDeadline();
        if (jpeg) setView({ status: "active", jpeg });
      });
      disconnected();
    }
    void connect().catch(disconnected);
    return () => { controller.abort(); clearTimeout(deadline); };
  }, [attempt, botId, scope, hidden, setQueue]);
  return <Dialog open onOpenChange={open => { if (!open) close(); }}>
    <DialogContent className="flex h-[95dvh] w-[96vw] max-w-none flex-col gap-3 p-4 sm:max-w-none" closeLabel={translate(locale, "botScreen.closeViewer")}>
      <div className="flex flex-wrap items-center gap-3 pe-12">
        <DialogTitle>{translate(locale, "botScreen.title")}</DialogTitle>
        <DialogDescription>{translate(locale, "botScreen.readOnly")} {control.warning}</DialogDescription>
        <Button className="ms-auto" size="sm" variant="outline" disabled={!view.jpeg} onClick={() => setActualSize(!actualSize)}>
          {translate(locale, actualSize ? "botScreen.fit" : "botScreen.actualSize")}
        </Button>
        {control.button}
      </div>
      <div className="flex min-h-0 flex-1 overflow-auto rounded-lg bg-muted">
        {view.jpeg && !hidden ? <img alt={translate(locale, "botScreen.title")} draggable={false}
          className={actualSize ? "m-auto max-w-none shrink-0" : "size-full object-contain"}
          src={`data:image/jpeg;base64,${view.jpeg}`} onError={() => {
            stream.current?.abort();
            setView({ status: "temporarily_unavailable" });
          }} /> : <div className="m-auto flex flex-col items-center gap-3" role="status">
          {translate(locale, `botScreen.${view.status}`)}
          {view.status === "queued" && <CancelOpen {...{ botId, scope, queue, setQueue }} refresh={close} />}
          {view.status === "checking" || view.status === "queued" ? <Spinner aria-hidden /> :
            <Button variant="outline" onClick={() => {
              setAttempt({ open: view.status === "lost" || view.status === "idle" });
              setView({ status: "checking" });
            }}>{translate(locale, "botScreen.reconnect")}</Button>}
        </div>}
      </div>
    </DialogContent>
  </Dialog>;
}

// Keyed by Bot and connection in the drawer. Frames never enter the query or timeline caches.
function ScreenView({ botId, scope, queue, setQueue, watch, control }: Props & Queue & { watch: (open: boolean) => void; control: (intent: Intent) => void }) {
  const { locale } = useDisplayLanguage();
  const [{ status, preview }, setView] = useState<View>({ status: "checking" });
  const [request, setRequest] = useState<{ action: "probe" | "open" } | null>({ action: "probe" });
  useEffect(() => {
    if (!request) return;
    const open = request.action === "open";
    const controller = new AbortController();
    const { signal } = controller;
    const bounded = () => AbortSignal.any([signal, AbortSignal.timeout(10_000)]);
    async function update() {
      // An accepted open may have lost its reply. Keep polling status only,
      // so this device can recover its ticket without registering another open.
      const capabilities: BotCapabilities = open
        ? await agentDaemon.openScreen(botId, bounded(), scope).catch(() => ({ botComputer: "temporarily_unavailable" as const }))
        : await agentDaemon.capabilities(botId, bounded(), scope);
      if (signal.aborted) return;
      const status = screenStatus(capabilities, scope);
      if (capabilities.queue || (status !== "queued" && status !== "temporarily_unavailable")) setQueue(capabilities.queue);
      setView({ status });
      if (open && status === "active") {
        while (!signal.aborted) {
          const { botComputer, jpeg } = await agentDaemon.screenThumbnail(botId, bounded(), scope);
          if (signal.aborted) return;
          if (botComputer !== "available" || !jpeg || jpeg.length > 60 * 1024 || !jpeg.startsWith("/9j/")) {
            setView({ status: botComputer === "paused" ? "paused" : "temporarily_unavailable" });
            return;
          }
          setView({ status, preview: jpeg });
          await waitFor(2000, signal);
        }
      } else if (status !== "incompatible" && status !== "unsupported") {
        await waitFor(5000, signal);
        if (!signal.aborted) setRequest({ action: "probe" });
      }
    }
    void update().catch(() => { if (!signal.aborted) setView({ status: "temporarily_unavailable" }); });
    return () => controller.abort();
  }, [botId, scope, request, setQueue]);

  function checkAgain() {
    setView({ status: status === "paused" ? "checking" : status });
    setRequest({ action: "probe" });
  }
  const watching = request?.action === "open" && status === "active";
  return <div className="flex flex-col gap-2">
    {status !== "paused" && <p aria-live="polite" className="text-sm text-muted-foreground">{translate(locale, `botScreen.${status}`)}</p>}
    {preview && <img className="w-full rounded-md border" width={320} height={200} alt={translate(locale, "botScreen.preview")}
      src={`data:image/jpeg;base64,${preview}`} onError={() => { setRequest(null); setView({ status: "temporarily_unavailable" }); }} />}
    <div className="flex flex-wrap gap-2">
      {status === "paused" && <ScreenController botId={botId} scope={scope} intent="drawer" reenter={() => control("reenter")} />}
      {(status === "active" || status === "idle" || status === "lost") &&
        <Button size="sm" onClick={() => watch(status !== "active")}>{translate(locale, "botScreen.watch")}</Button>}
      {watching ? <Button size="sm" variant="outline" onClick={checkAgain}>{translate(locale, "botScreen.stop")}</Button>
        : <Button size="sm" variant="outline" disabled={status !== "idle" && status !== "active" && status !== "lost"}
          onClick={() => { setView({ status: "checking" }); setRequest({ action: "open" }); }}>
          {status === "checking" && <Spinner data-icon="inline-start" aria-hidden />}
          {translate(locale, "botScreen.open")}
        </Button>}
      {status === "queued" && <CancelOpen {...{ botId, scope, queue, setQueue }} refresh={checkAgain} />}
      {(status === "paused" || status === "temporarily_unavailable" || status === "queued") &&
        <Button size="sm" variant="ghost" onClick={checkAgain}>{translate(locale, "botScreen.retry")}</Button>}
    </div>
  </div>;
}
