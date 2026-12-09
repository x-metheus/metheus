import { useEffect, useRef, useState } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { collectDiagnosticsReport } from "../lib/collectDiagnosticsReport.ts";
import type { ProtocolMismatch } from "../lib/daemonProtocol.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { problemFromError, renderProblem } from "../lib/problems.ts";

export function CopyDiagnostics({ protocolBlock }: { protocolBlock?: { mismatch: ProtocolMismatch; local: boolean } }) {
  const { locale } = useDisplayLanguage();
  const providerLabel = translate(locale, "diagnostics.includeProviderType");
  const [includeProviderType, setIncludeProviderType] = useState(false);
  const [status, setStatus] = useState<"copying" | "copied" | DisplayProblem>();
  const pending = useRef<AbortController>(null);
  useEffect(() => () => pending.current?.abort(), []);

  async function copy() {
    if (pending.current) return;
    const controller = new AbortController();
    pending.current = controller;
    setStatus("copying");
    try {
      const report = collectDiagnosticsReport({
        locale, includeProviderType, protocolBlock, signal: controller.signal,
      });
      const clipboard = window.navigator.clipboard;
      if (typeof window.ClipboardItem === "function" && typeof clipboard?.write === "function") {
        // Start the write during the click so WebKit retains user activation while the report loads.
        const text = report.then(value => {
          controller.signal.throwIfAborted();
          return new window.Blob([value], { type: "text/plain" });
        });
        await Promise.all([text, clipboard.write([new window.ClipboardItem({ "text/plain": text })])]);
      } else {
        const value = await report;
        controller.signal.throwIfAborted();
        await clipboard.writeText(value);
      }
      if (!controller.signal.aborted) setStatus("copied");
    } catch (error) {
      if (!controller.signal.aborted) setStatus(problemFromError(error));
    } finally {
      controller.abort();
      pending.current = null;
    }
  }

  return <div className="grid gap-2">
    {!protocolBlock && <label className="flex items-center gap-2 text-sm">
      <Checkbox aria-label={providerLabel} checked={includeProviderType} disabled={status === "copying"} onCheckedChange={checked => {
        setIncludeProviderType(checked);
        setStatus(undefined);
      }} />
      {providerLabel}
    </label>}
    <Button type="button" variant="outline" className="justify-self-start" disabled={status === "copying"} onClick={() => void copy()}>
      {translate(locale, "diagnostics.copy")}
    </Button>
    {status === "copied" && <p role="status" className="text-sm text-muted-foreground">{translate(locale, "diagnostics.copied")}</p>}
    {typeof status === "object" && <Alert variant="destructive"><AlertDescription>{renderProblem(locale, status).text}</AlertDescription></Alert>}
  </div>;
}
