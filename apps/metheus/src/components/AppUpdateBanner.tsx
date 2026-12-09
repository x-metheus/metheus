import { useEffect, useState } from "react";
import { Alert, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { dismissAppUpdate, useAppUi } from "../lib/appUiStore.ts";
import { installAppUpdate, watchAppUpdates } from "../lib/appUpdates.ts";
import { resultOf } from "../lib/daemonIpc.ts";
import { commands, type ReadyUpdate } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { problemFromError } from "../lib/problems.ts";
import { ProblemDisplay } from "./ProblemDisplay.tsx";

export function AppUpdateBanner() {
  const { locale } = useDisplayLanguage();
  const [ready, setReady] = useState<ReadyUpdate | null>(null);
  const [pending, setPending] = useState<"install" | "releaseNotes">();
  const [problem, setProblem] = useState<DisplayProblem>();
  const dismissed = useAppUi(state => state.dismissedUpdateVersion);
  useEffect(() => watchAppUpdates(state => setReady(state.ready), () => {}), []);

  async function runAction(action: NonNullable<typeof pending>, request: () => Promise<unknown>) {
    setProblem(undefined);
    setPending(action);
    try { await request(); }
    catch (error) { setProblem(problemFromError(error)); }
    finally { setPending(undefined); }
  }

  if (!ready || ready.version === dismissed) {
    return problem && <ProblemDisplay problem={problem} className="shrink-0 rounded-none border-x-0 border-t-0" />;
  }
  const { version } = ready;
  const busy = pending !== undefined;
  const releaseUrl = `https://github.com/x-metheus/metheus/releases/tag/app-v${encodeURIComponent(version)}`;
  return <Alert role="group" className="shrink-0 rounded-none border-x-0 border-t-0">
    <div className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2">
      <AlertTitle role="status">{translate(locale, "about.updateReady", { version })}</AlertTitle>
      <div className="flex flex-wrap gap-2">
        <Button type="button" size="sm" disabled={busy} onClick={() => void runAction("install", () => installAppUpdate(version, locale))}>
          {pending === "install" && <Spinner data-icon="inline-start" />} {translate(locale, "update.installAndRestart")}
        </Button>
        <Button type="button" size="sm" variant="outline" disabled={busy}
          onClick={() => void runAction("releaseNotes", () => resultOf(commands.openBrowser(releaseUrl)))}>
          {translate(locale, "update.releaseNotes")}
        </Button>
        <Button type="button" size="sm" variant="ghost" disabled={busy} onClick={() => {
          setProblem(undefined);
          dismissAppUpdate(version);
        }}>
          {translate(locale, "update.later")}
        </Button>
      </div>
    </div>
    {problem && <ProblemDisplay problem={problem} variant="inline" />}
  </Alert>;
}
