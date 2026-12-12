import { useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { Item, ItemActions, ItemContent, ItemDescription, ItemTitle } from "@/components/ui/item";
import { agentDaemon, supportsBotCapabilities } from "../lib/agentDaemon.ts";
import type { ConnectionScope } from "../lib/generated/bindings.ts";
import type { ComputerHelp } from "../lib/generated/daemonApi.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { ScreenController } from "./ScreenController.tsx";

export function ComputerHelpPrompt({ botId, scope, help, disabled }: {
  botId: string; scope: ConnectionScope; help: ComputerHelp; disabled: boolean;
}) {
  const { locale } = useDisplayLanguage();
  const [viewer, setViewer] = useState<ConnectionScope>();
  const supported = supportsBotCapabilities(scope);
  const [cancellation, setCancellation] = useState<AbortController>();
  const [failed, setFailed] = useState(false);
  useEffect(() => () => cancellation?.abort(), [cancellation]);

  async function cancel() {
    const controller = new AbortController();
    setCancellation(controller);
    setFailed(false);
    try {
      await agentDaemon.cancelComputerHelp(botId, help.id, AbortSignal.any([controller.signal, AbortSignal.timeout(5000)]), scope);
    } catch {
      if (controller.signal.aborted) return;
      setFailed(true);
      setCancellation(undefined);
    }
  }

  return <>
    <Item variant="outline">
      <ItemContent>
        <ItemTitle className="line-clamp-none">{translate(locale, `botScreen.help.${help.status}`)}</ItemTitle>
        <ItemDescription className="line-clamp-none whitespace-pre-wrap wrap-anywhere">
          {help.reason.kind === "request" ? help.reason.text : translate(locale, `botScreen.help.${help.reason.kind}`)}
        </ItemDescription>
        {help.status === "pending" && <ItemDescription className="line-clamp-none">
          {translate(locale, supported ? "botScreen.help.scope" : "botScreen.control.help_unavailable")}
        </ItemDescription>}
        {help.status === "pending" && failed && <p role="alert">{translate(locale, "botScreen.help.cancelFailed")}</p>}
      </ItemContent>
      {help.status === "pending" && supported && <ItemActions>
        <Button size="sm" disabled={disabled || !!viewer || !!cancellation} onClick={() => setViewer(scope)}>
          {translate(locale, "botScreen.takeover")}
        </Button>
        <Button size="sm" variant="outline" disabled={disabled || !!viewer || !!cancellation} onClick={() => void cancel()}>
          {translate(locale, "botScreen.help.cancel")}
        </Button>
      </ItemActions>}
    </Item>
    {viewer && <ScreenController botId={botId} scope={viewer} intent="assist" request={help.id} close={() => setViewer(undefined)} />}
  </>;
}
