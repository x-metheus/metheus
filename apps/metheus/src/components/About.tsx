import { useEffect, useState } from "react";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Field, FieldLabel } from "@/components/ui/field";
import { Switch } from "@/components/ui/switch";
import { setAboutOpen, setAutomaticUpdateChecks, useAppUi } from "../lib/appUiStore.ts";
import { checkForAppUpdate, syncAutomaticUpdateChecks, watchAppUpdates } from "../lib/appUpdates.ts";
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

function AboutUpdateControls() {
  const { locale } = useDisplayLanguage();
  const automaticUpdateChecks = useAppUi(state => state.automaticUpdateChecks);
  const [state, setState] = useState<UpdateState>();
  const [requestProblem, setRequestProblem] = useState<DisplayProblem>();
  const [requestPending, setRequestPending] = useState(false);

  useEffect(() => watchAppUpdates(snapshot => {
    setState(snapshot);
    setRequestProblem(undefined);
  }, error => setRequestProblem(problemFromError(error))), []);

  async function check() {
    setRequestProblem(undefined);
    setRequestPending(true);
    try {
      await checkForAppUpdate();
    } catch (error) {
      setRequestProblem(problemFromError(error));
    } finally {
      setRequestPending(false);
    }
  }

  const activity = state?.activity;
  const ready = state?.ready;
  const problem = requestProblem ?? (activity?.kind === "error" ? problemFromError(activity.error) : undefined);
  let status: string | undefined;
  if (activity?.kind === "checking") status = translate(locale, "about.updateChecking");
  if (activity?.kind === "downloading") status = translate(locale, "about.updateDownloading", { version: activity.version });
  if (activity?.kind === "idle" && activity.checked && !ready) status = translate(locale, "about.updateUpToDate");
  const busy = requestPending || activity?.kind === "checking" || activity?.kind === "downloading";

  return <div className="grid gap-2">
    <div role="status" className="grid gap-1 text-sm text-muted-foreground empty:hidden">
      {status && <p>{status}</p>}
      {ready && <p>{translate(locale, "about.updateReady", { version: ready.version })}</p>}
    </div>
    {problem && <Alert variant="destructive"><AlertDescription>{renderProblem(locale, problem).text}</AlertDescription></Alert>}
    <Button type="button" variant="outline" className="justify-self-start" disabled={busy || (!state && !problem)} onClick={check}>
      {translate(locale, "about.checkForUpdates")}
    </Button>
    <Field orientation="horizontal" className="mt-2 justify-between">
      <FieldLabel htmlFor="automatic-update-checks">{translate(locale, "about.automaticUpdateChecks")}</FieldLabel>
      <Switch id="automatic-update-checks" checked={automaticUpdateChecks} onCheckedChange={enabled => {
        setAutomaticUpdateChecks(enabled);
        syncAutomaticUpdateChecks(enabled);
      }} />
    </Field>
  </div>;
}
