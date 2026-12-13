import { useEffect, useEffectEvent, useRef } from "react";
import type RFB from "@novnc/novnc";
import { Spinner } from "@/components/ui/spinner";
import { agentDaemon } from "../lib/agentDaemon.ts";
import type { ConnectionScope, ScreenGrant } from "../lib/generated/bindings.ts";
import { ScreenChannel } from "../lib/screenChannel.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";

type Props = {
  botId: string;
  scope: ConnectionScope;
  grant?: ScreenGrant;
  actual: boolean;
  ready: boolean;
  connected: () => void;
  disconnected: () => void;
};

export function ScreenDisplay({ botId, scope, grant, actual, ready, connected, disconnected }: Props) {
  const { locale } = useDisplayLanguage();
  const target = useRef<HTMLDivElement>(null);
  const viewer = useRef<RFB | null>(null);
  const onConnected = useEffectEvent(connected);
  const lost = useEffectEvent(disconnected);
  const scale = useEffectEvent(() => !actual);
  useEffect(() => {
    let disposed = false;
    const channel = new ScreenChannel();
    const deadline = setTimeout(failed, 10_000);
    function failed() {
      if (!disposed) lost();
    }
    async function connect() {
      const { default: RFB } = await import("@novnc/novnc");
      if (disposed) return;
      const rfb = new RFB(target.current!, channel, { shared: true });
      viewer.current = rfb;
      rfb.viewOnly = true;
      rfb.focusOnClick = !!grant;
      rfb.scaleViewport = scale();
      rfb.addEventListener("connect", () => {
        clearTimeout(deadline);
        if (!disposed) onConnected();
      });
      rfb.addEventListener("disconnect", failed);
      await agentDaemon.watchScreen(botId, scope, grant ?? null, channel);
    }
    void connect().then(failed, failed);
    return () => {
      disposed = true;
      clearTimeout(deadline);
      viewer.current?.disconnect();
      viewer.current = null;
      channel.close();
    };
  }, [botId, scope, grant]);
  useEffect(() => { if (viewer.current) viewer.current.scaleViewport = !actual; }, [actual]);
  useEffect(() => { if (viewer.current) viewer.current.viewOnly = !grant || !ready; }, [grant, ready]);
  return <div className="relative size-full">
    <div ref={target} className="size-full" role={grant ? "application" : "img"} aria-label={translate(locale, "botScreen.title")}
      onPaste={event => {
        if (!grant || !ready) return;
        const text = event.clipboardData.getData("text/plain");
        if (!text) return;
        event.preventDefault();
        viewer.current?.clipboardPasteFrom(text);
      }} />
    {!ready && <div role="status" className="absolute inset-0 flex items-center justify-center gap-2 bg-muted">
      <Spinner aria-hidden />{translate(locale, "botScreen.checking")}
    </div>}
  </div>;
}
