import { useEffect, useRef, useState } from "react";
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
    case "queue_full": case "unsupported": case "paused": case "temporarily_unavailable": return capabilities.botComputer;
    case "available":
      switch (capabilities.screen) {
        case "idle": case "active": case "lost": return capabilities.screen;
        default: return "incompatible";
      }
    default: return "temporarily_unavailable";
  }
}

type Status = ReturnType<typeof screenStatus> | "checking";
type View = { status: Status; preview?: string };

type Props = { botId: string; scope: ConnectionScope };

export function BotScreen(props: Props) {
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
      : viewer ? <LiveViewer {...props} startDesktop={viewer.open} close={() => setViewer(null)} takeover={() => setViewer("takeover")} />
      : visible && <ScreenView {...props} watch={open => setViewer({ open })} control={setViewer} />}
  </div>;
}

function LiveViewer({ botId, scope, startDesktop, close, takeover }: Props & { startDesktop: boolean; close: () => void; takeover: () => void }) {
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
      if (signal.aborted) return;
      const status = screenStatus(result, scope);
      if (status !== "active") return setView({ status });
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
  }, [attempt, botId, scope, hidden]);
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
          {view.status === "checking" ? <Spinner aria-hidden /> :
            <Button variant="outline" onClick={() => {
              setAttempt({ open: view.status === "lost" || view.status === "idle" || view.status === "queue_full" });
              setView({ status: "checking" });
            }}>{translate(locale, "botScreen.reconnect")}</Button>}
        </div>}
      </div>
    </DialogContent>
  </Dialog>;
}

// Keyed by Bot and connection in the drawer. Frames never enter the query or timeline caches.
function ScreenView({ botId, scope, watch, control }: Props & { watch: (open: boolean) => void; control: (intent: Intent) => void }) {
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
      const capabilities: BotCapabilities = open
        ? await agentDaemon.openScreen(botId, bounded(), scope).catch(() => ({ botComputer: "temporarily_unavailable" as const }))
        : await agentDaemon.capabilities(botId, bounded(), scope);
      if (signal.aborted) return;
      const status = screenStatus(capabilities, scope);
      setView({ status });
      if (open && status === "active") {
        while (!signal.aborted) {
          const { botComputer, jpeg } = await agentDaemon.screenThumbnail(botId, bounded(), scope);
          if (signal.aborted) return;
          if (botComputer !== "available" || !jpeg || jpeg.length > 60 * 1024 || !jpeg.startsWith("/9j/")) {
            setView({ status: botComputer === "paused" || botComputer === "queue_full" ? botComputer : "temporarily_unavailable" });
            return;
          }
          setView({ status, preview: jpeg });
          await waitFor(2000, signal);
        }
      } else if (status !== "incompatible" && status !== "unsupported" && status !== "queue_full") {
        await waitFor(5000, signal);
        if (!signal.aborted) setRequest({ action: "probe" });
      }
    }
    void update().catch(() => { if (!signal.aborted) setView({ status: "temporarily_unavailable" }); });
    return () => controller.abort();
  }, [botId, scope, request]);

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
        : <Button size="sm" variant="outline" disabled={status !== "idle" && status !== "active" && status !== "lost" && status !== "queue_full"}
          onClick={() => { setView({ status: "checking" }); setRequest({ action: "open" }); }}>
          {status === "checking" && <Spinner data-icon="inline-start" aria-hidden />}
          {translate(locale, "botScreen.open")}
        </Button>}
      {(status === "paused" || status === "temporarily_unavailable") &&
        <Button size="sm" variant="ghost" onClick={checkAgain}>{translate(locale, "botScreen.retry")}</Button>}
    </div>
  </div>;
}
