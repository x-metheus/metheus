import { useEffect, useRef, useState } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle, DialogTrigger } from "@/components/ui/dialog";
import { collectDiagnosticsReport } from "../lib/collectDiagnosticsReport.ts";
import { resultOf } from "../lib/daemonIpc.ts";
import type { ProtocolMismatch } from "../lib/daemonProtocol.ts";
import { commands } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { Locale } from "../lib/i18n/locale.ts";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { problemFromError, renderProblem } from "../lib/problems.ts";

const bugReportUrl = "https://github.com/x-metheus/metheus/issues/new?template=bug_report.yml";

type ProtocolBlock = { mismatch: ProtocolMismatch; local: boolean };

export function ReportProblem({ protocolBlock }: { protocolBlock?: ProtocolBlock }) {
  const { locale } = useDisplayLanguage();
  const [open, setOpen] = useState(false);
  const title = translate(locale, "diagnostics.reportProblem");
  const previewKey = JSON.stringify([locale, protocolBlock?.mismatch.daemonVersion, protocolBlock?.local]);

  return <Dialog open={open} onOpenChange={setOpen}>
    <DialogTrigger render={<Button type="button" variant="outline" className="justify-self-start" />}>
      {title}
    </DialogTrigger>
    <DialogContent className="flex max-h-[calc(100dvh-2rem)] flex-col gap-4 overflow-y-auto sm:max-w-xl"
      closeLabel={translate(locale, "conversation.close")}>
      <DialogHeader className="pr-8">
        <DialogTitle>{title}</DialogTitle>
        <DialogDescription>{translate(locale, "diagnostics.publicIssue")}</DialogDescription>
      </DialogHeader>
      {open && <ReportPreview key={previewKey} locale={locale} protocolBlock={protocolBlock} onOpened={() => setOpen(false)} />}
    </DialogContent>
  </Dialog>;
}

function ReportPreview({ locale, protocolBlock, onOpened }: {
  locale: Locale;
  protocolBlock: ProtocolBlock | undefined;
  onOpened: () => void;
}) {
  const { mismatch, local = false } = protocolBlock ?? {};
  const [includeProviderType, setIncludeProviderType] = useState(false);
  const [report, setReport] = useState<string>();
  const [problem, setProblem] = useState<DisplayProblem>();
  const [opening, setOpening] = useState(false);
  const collection = useRef<AbortController>(null);

  useEffect(() => {
    const controller = new AbortController();
    collection.current = controller;
    void collectDiagnosticsReport({
      locale, includeProviderType, protocolBlock: mismatch && { mismatch, local }, signal: controller.signal,
    }).then(text => {
      if (!controller.signal.aborted) setReport(text);
    }, error => {
      if (!controller.signal.aborted) setProblem(problemFromError(error));
    });
    return () => controller.abort();
  }, [locale, includeProviderType, mismatch, local]);

  async function copyAndOpen() {
    const signal = collection.current?.signal;
    if (!report || opening || !signal || signal.aborted) return;
    setOpening(true);
    setProblem(undefined);
    try {
      await window.navigator.clipboard.writeText(report);
      if (signal.aborted) return;
      await resultOf(commands.openBrowser(bugReportUrl));
      if (!signal.aborted) onOpened();
    } catch (error) {
      if (!signal.aborted) setProblem(problemFromError(error));
    } finally {
      if (!signal.aborted) setOpening(false);
    }
  }

  const providerLabel = translate(locale, "diagnostics.includeProviderType");
  return <>
    <label className="flex items-center gap-2 text-sm">
      <Checkbox aria-label={providerLabel} checked={includeProviderType} disabled={opening || !!mismatch}
        onCheckedChange={checked => {
          setReport(undefined);
          setProblem(undefined);
          setIncludeProviderType(checked);
        }} />
      {providerLabel}
    </label>
    {report ? <pre role="region" aria-label={translate(locale, "diagnostics.reportTitle")} tabIndex={0}
      className="max-h-[48dvh] min-h-16 overflow-auto rounded-md border bg-muted p-3 text-xs"><code lang="en">{report}</code></pre>
      : !problem && <p role="status" className="text-sm text-muted-foreground">{translate(locale, "diagnostics.reportLoading")}</p>}
    {problem && <Alert variant="destructive"><AlertDescription>{renderProblem(locale, problem).text}</AlertDescription></Alert>}
    <DialogFooter>
      <Button type="button" disabled={!report || opening} onClick={() => void copyAndOpen()}>
        {translate(locale, "diagnostics.copyAndOpenGitHub")}
      </Button>
    </DialogFooter>
  </>;
}
