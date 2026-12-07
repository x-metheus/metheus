import { useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { MonitorIcon, ServerIcon } from "@/components/icons";
import { Button } from "@/components/ui/button";
import { Field, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Spinner } from "@/components/ui/spinner";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { setOnboardingConnectionTab, useAppUi } from "../lib/appUiStore.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import type { ConnectionGeneration } from "../lib/generated/bindings.ts";
import type { LocalDaemonController } from "../lib/localDaemon.ts";
import { pairRemoteService, retryConnectionLoad } from "../lib/pairing.ts";
import { problemField, shellNotice, type ShellNotice } from "../lib/problems.ts";
import { OnboardingShell } from "./OnboardingShell.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";

const localModes = ["background", "app-bound"] as const;

export function AddService({ local, baseUrl, connectionGeneration, pairingError, pairingPending, shellProblems }: {
  local: LocalDaemonController;
  baseUrl: string;
  connectionGeneration: ConnectionGeneration;
  pairingError?: DisplayProblem | undefined;
  pairingPending: boolean;
  shellProblems: ReactNode;
}) {
  const { locale } = useDisplayLanguage();
  const tab = useAppUi(state => state.onboardingConnectionTab);
  const [mode, setMode] = useState<(typeof localModes)[number]>("background");
  const [serviceUrl, setServiceUrl] = useState(() => URL.parse(baseUrl)?.protocol === "https:" ? baseUrl : "");
  const [code, setCode] = useState("");
  const codeInput = useRef<HTMLInputElement>(null);
  const [starting, setStarting] = useState(false);
  const [modeError, setModeError] = useState<ShellNotice>();
  const [reloadError, setReloadError] = useState<ShellNotice>();
  const pending = pairingPending || starting;
  const address = problemField(pairingError, "baseUrl", "daemon-address");
  const pairingCode = problemField(pairingError, "code", "pairing-code");
  const title = translate(locale, "connection.title");
  const localAttempt = useRef<AbortController | null>(null);
  useLayoutEffect(() => () => localAttempt.current?.abort(), []);

  function pairAgain() {
    codeInput.current?.focus();
    codeInput.current?.select();
  }

  function reload() {
    setReloadError(undefined);
    void retryConnectionLoad().catch(error => setReloadError(shellNotice(error)));
  }

  function submitRemote() {
    if (!pending) void pairRemoteService({ serviceUrl, code }, connectionGeneration);
  }

  const retryPairing = tab === "remote" && serviceUrl.trim() && code.trim() ? submitRemote : undefined;

  async function startAndPair() {
    if (pending || localAttempt.current) return;
    const attempt = new AbortController();
    localAttempt.current = attempt;
    setStarting(true);
    setModeError(undefined);
    try {
      await local.setMode(mode);
      if (attempt.signal.aborted) return;
      const ready = await local.check(true, local.error ? true : undefined);
      if (ready && !attempt.signal.aborted) await local.pairLocal(attempt.signal);
    } catch (error) {
      if (!attempt.signal.aborted) setModeError(shellNotice(error, { code: "shell_local_autostart_failed" }));
    } finally {
      localAttempt.current = null;
      if (!attempt.signal.aborted) setStarting(false);
    }
  }

  return <OnboardingShell step={1} title={title}>
    {pairingError && !address.error && !pairingCode.error && <ProblemDisplay problem={pairingError}
      actions={{ reload, pairAgain, ...(retryPairing && { retry: retryPairing }) }} busy={pending} />}
    {shellProblems}
    {reloadError && <ProblemDisplay problem={reloadError} actions={{ reload }} />}
    <Tabs value={tab} onValueChange={value => {
      if (value === "local" || value === "remote") setOnboardingConnectionTab(value);
    }} className="gap-4">
      <TabsList aria-label={title} className="w-full">
        <TabsTrigger value="local" disabled={pending}><MonitorIcon aria-hidden="true" /> {translate(locale, "connection.localTab")}</TabsTrigger>
        <TabsTrigger value="remote" disabled={pending}><ServerIcon aria-hidden="true" /> {translate(locale, "connection.remoteTab")}</TabsTrigger>
      </TabsList>
      <TabsContent value="local">
        <FieldGroup>
          <Field data-disabled={pending}>
            <FieldLabel id="local-mode-label">{translate(locale, "general.autostart")}</FieldLabel>
            <ToggleGroup aria-labelledby="local-mode-label" orientation="vertical" variant="outline" className="w-full"
              disabled={pending} value={[mode]} onValueChange={([value]) => {
                if (value === "background" || value === "app-bound") setMode(value);
              }}>
              {localModes.map(option => <ToggleGroupItem key={option} value={option}
                className="h-auto flex-col items-start gap-0.5 px-3 py-2 text-start whitespace-normal">
                <span>{translate(locale, `general.localMode.${option}`)}</span>
                <span className="font-normal text-muted-foreground">{translate(locale, `general.localMode.${option}.description`)}</span>
              </ToggleGroupItem>)}
            </ToggleGroup>
          </Field>
          {modeError && <ProblemDisplay problem={modeError} />}
          {!modeError && local.error && <ProblemDisplay problem={local.error} />}
          <Button className="self-start" disabled={pending} onClick={() => void startAndPair()}>
            {starting && <Spinner data-icon="inline-start" aria-hidden="true" />}
            {translate(locale, "connection.startAndPair")}
          </Button>
          <span role="status" className="sr-only">{starting && translate(locale, "connection.startAndPairPending")}</span>
        </FieldGroup>
      </TabsContent>
      <TabsContent value="remote">
        <form noValidate onSubmit={event => { event.preventDefault(); submitRemote(); }}>
          <FieldGroup>
            <Field data-disabled={pending} data-invalid={!!address.error}>
              <FieldLabel htmlFor="daemon-address">{translate(locale, "connection.httpsAddress")}</FieldLabel>
              <Input id="daemon-address" type="url" placeholder="https://daemon.example.com" value={serviceUrl} onChange={event => setServiceUrl(event.target.value)} required disabled={pending}
                {...address.control} />
              {address.error && <ProblemDisplay problem={address.error} variant="field" id={address.id}
                actions={{ ...(retryPairing && { retry: retryPairing }) }} busy={pending} />}
            </Field>
            <Field data-disabled={pending} data-invalid={!!pairingCode.error}>
              <FieldLabel htmlFor="pairing-code">{translate(locale, "connection.pairingCode")}</FieldLabel>
              <Input ref={codeInput} id="pairing-code" autoComplete="off" value={code} onChange={event => setCode(event.target.value)} required disabled={pending}
                {...pairingCode.control} />
              {pairingCode.error && <ProblemDisplay problem={pairingCode.error} variant="field" id={pairingCode.id} actions={{ pairAgain }} />}
            </Field>
            <Button type="submit" className="self-start" disabled={pending}>
              {pairingPending && <Spinner data-icon="inline-start" />}
              {translate(locale, "connection.pair")}
            </Button>
            <FieldDescription>{translate(locale, "connection.pairLinkHint", { scheme: "metheus://pair" })}</FieldDescription>
          </FieldGroup>
        </form>
      </TabsContent>
    </Tabs>
  </OnboardingShell>;
}
