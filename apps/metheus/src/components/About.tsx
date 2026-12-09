import { useEffect, useState } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Spinner } from "@/components/ui/spinner";
import { setAboutOpen, useAppUi } from "../lib/appUiStore.ts";
import { checkForAppUpdate, installAppUpdate, watchAppUpdates } from "../lib/appUpdates.ts";
import type { UpdateState } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { problemFromError, renderProblem } from "../lib/problems.ts";

export function AboutLink() {
  const { locale } = useDisplayLanguage();
  return <Button type="button" variant="link" size="sm" aria-haspopup="dialog" onClick={() => setAboutOpen(true)}>
    {translate(locale, "about.title")}
  </Button>;
}

export function AboutDialog({ appVersion }: { appVersion: string }) {
  const { locale } = useDisplayLanguage();
  const open = useAppUi(state => state.aboutOpen);
  return <Dialog open={open} onOpenChange={setAboutOpen}>
    <DialogContent closeLabel={translate(locale, "conversation.close")}>
      <DialogHeader className="pr-8">
        <DialogTitle>{translate(locale, "native.menu.about")}</DialogTitle>
        <DialogDescription>{translate(locale, "about.appVersion", { version: appVersion })}</DialogDescription>
      </DialogHeader>
      {open && <AboutUpdateControls />}
    </DialogContent>
  </Dialog>;
}

type UpdateAction = "check" | "install";

function AboutUpdateControls() {
  const { locale } = useDisplayLanguage();
  const [state, setState] = useState<UpdateState>();
  const [requestProblem, setRequestProblem] = useState<{ action: UpdateAction | "subscribe"; problem: DisplayProblem }>();
  const [requestPending, setRequestPending] = useState<UpdateAction>();

  useEffect(() => watchAppUpdates(snapshot => {
    setState(snapshot);
    setRequestProblem(current => current?.action === "install" ? current : undefined);
  }, error => setRequestProblem({ action: "subscribe", problem: problemFromError(error) })), []);

  async function runUpdate(action: UpdateAction, request: () => Promise<void>) {
    setRequestProblem(undefined);
    setRequestPending(action);
    try {
      await request();
    } catch (error) {
      setRequestProblem({ action, problem: problemFromError(error) });
    } finally {
      setRequestPending(undefined);
    }
  }

  const activity = state?.activity;
  const ready = state?.ready;
  const problem = requestProblem?.problem ?? (activity?.kind === "error" ? problemFromError(activity.error) : undefined);
  let status: string | undefined;
  if (activity?.kind === "checking") status = translate(locale, "about.updateChecking");
  if (activity?.kind === "downloading") status = translate(locale, "about.updateDownloading", { version: activity.version });
  if (activity?.kind === "idle" && activity.checked && !ready) status = translate(locale, "about.updateUpToDate");
  const busy = requestPending !== undefined || activity?.kind === "checking" || activity?.kind === "downloading";

  return <div className="grid gap-2">
    <div role="status" className="grid gap-1 text-sm text-muted-foreground empty:hidden">
      {status && <p>{status}</p>}
      {ready && <p>{translate(locale, "about.updateReady", { version: ready.version })}</p>}
    </div>
    {problem && <Alert variant="destructive"><AlertDescription>{renderProblem(locale, problem).text}</AlertDescription></Alert>}
    <div className="flex flex-wrap gap-2">
      {ready && <Button type="button" disabled={requestPending !== undefined} onClick={() => void runUpdate("install", () => installAppUpdate(ready.version))}>
        {requestPending === "install" && <Spinner data-icon="inline-start" />} {translate(locale, "update.installAndRestart")}
      </Button>}
      <Button type="button" variant="outline" disabled={busy || (!state && !problem)} onClick={() => void runUpdate("check", checkForAppUpdate)}>
        {translate(locale, "about.checkForUpdates")}
      </Button>
    </div>
  </div>;
}
