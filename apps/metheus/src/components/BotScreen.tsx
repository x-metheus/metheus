import { useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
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

export function BotScreen(props: Props) {
  const panel = useRef<HTMLDivElement>(null);
  const [visible, setVisible] = useState(() => !document.hidden);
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
  return <div ref={panel} className="min-h-16 shrink-0">{visible && <ScreenView {...props} />}</div>;
}

// Keyed by Bot and connection in the drawer. Frames never enter the query or timeline caches.
function ScreenView({ botId, scope }: Props) {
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
      const capabilities = await (open ? agentDaemon.openScreen : agentDaemon.capabilities)(botId, bounded(), scope);
      if (signal.aborted) return;
      const status = screenStatus(capabilities, scope);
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
  }, [botId, scope, request]);

  function checkAgain() {
    setView({ status });
    setRequest({ action: "probe" });
  }
  const watching = request?.action === "open" && status === "active";
  return <div className="flex flex-col gap-2">
    <p aria-live="polite" className="text-sm text-muted-foreground">{translate(locale, `botScreen.${status}`)}</p>
    {preview && <img className="w-full rounded-md border" width={320} height={200} alt={translate(locale, "botScreen.preview")}
      src={`data:image/jpeg;base64,${preview}`} onError={() => { setRequest(null); setView({ status: "temporarily_unavailable" }); }} />}
    <div className="flex flex-wrap gap-2">
      {watching ? <Button size="sm" variant="outline" onClick={checkAgain}>{translate(locale, "botScreen.stop")}</Button>
        : <Button size="sm" variant="outline" disabled={status !== "idle" && status !== "active" && status !== "lost"}
          onClick={() => { setView({ status: "checking" }); setRequest({ action: "open" }); }}>
          {status === "checking" && <Spinner data-icon="inline-start" aria-hidden />}
          {translate(locale, "botScreen.open")}
        </Button>}
      {(status === "paused" || status === "temporarily_unavailable" || status === "queued") &&
        <Button size="sm" variant="ghost" onClick={checkAgain}>{translate(locale, "botScreen.retry")}</Button>}
    </div>
  </div>;
}
