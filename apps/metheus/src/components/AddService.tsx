import { useRef, useState, type ReactNode } from "react";
import { BotIcon, LinkIcon, MonitorIcon, RefreshCwIcon, ServerIcon } from "@/components/icons";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardHeader, CardTitle } from "@/components/ui/card";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import type { ConnectionGeneration } from "../lib/generated/bindings.ts";
import type { LocalDaemonController } from "../lib/localDaemon.ts";
import { pairService, retryConnectionLoad } from "../lib/pairing.ts";
import { shellNotice, type ShellNotice } from "../lib/problems.ts";
import { ProblemDisplay } from "./ProblemDisplay.tsx";

export function AddService({ local, baseUrl, connectionGeneration, pairingError, pairingPending, shellProblems }: {
  local: LocalDaemonController;
  baseUrl: string;
  connectionGeneration: ConnectionGeneration;
  pairingError?: DisplayProblem | undefined;
  pairingPending: boolean;
  shellProblems: ReactNode;
}) {
  const { locale } = useDisplayLanguage();
  const [serviceUrl, setServiceUrl] = useState(baseUrl);
  const [code, setCode] = useState("");
  const codeInput = useRef<HTMLInputElement>(null);
  const [saving, setSaving] = useState(false);
  const [launchError, setLaunchError] = useState<ShellNotice>();
  const [reloadError, setReloadError] = useState<ShellNotice>();
  const pending = pairingPending || local.pairing;
  const field = pairingError?.field;
  const addressError = field === "baseUrl" ? pairingError : undefined;
  const codeError = field === "code" ? pairingError : undefined;

  function pairAgain() {
    codeInput.current?.focus();
    codeInput.current?.select();
  }

  function reload() {
    setReloadError(undefined);
    void retryConnectionLoad().catch(error => setReloadError(shellNotice(error)));
  }

  const retryPairing = serviceUrl.trim() && code.trim() ? () => void pairService({ serviceUrl, code }, undefined, connectionGeneration) : undefined;

  async function changeAutostart(enabled: boolean) {
    setSaving(true);
    setLaunchError(undefined);
    try { await local.setAutostart(enabled); }
    catch (error) { setLaunchError(shellNotice(error, { code: "shell_local_autostart_failed" })); }
    finally { setSaving(false); }
  }

  return <main className="h-dvh overflow-y-auto bg-muted/35">
    <div className="mx-auto flex min-h-full max-w-2xl flex-col justify-center gap-7 px-4 py-10 sm:px-8">
      <header className="flex flex-col gap-3">
        <div className="flex items-center gap-3 text-sm font-semibold">
          <div className="grid size-9 place-items-center rounded-xl bg-primary text-primary-foreground">
            <BotIcon className="size-5" aria-hidden="true" />
          </div>
          Metheus
        </div>
        <h1 className="text-3xl font-semibold tracking-tight">{translate(locale, "connection.title")}</h1>
      </header>
      {pairingError && !addressError && !codeError && <ProblemDisplay problem={pairingError}
        actions={{ reload, pairAgain, ...(retryPairing && { retry: retryPairing }) }}
        busy={pending} />}
      {shellProblems}
      {reloadError && <ProblemDisplay problem={reloadError} actions={{ reload }} />}
      <Card>
        <CardHeader>
          <CardTitle className="flex items-center gap-2"><MonitorIcon className="size-4" aria-hidden="true" /> {translate(locale, "connection.localTitle")}</CardTitle>
          <CardDescription role="status">{translate(locale, local.checking ? "connection.checkingLocal" : local.ready ? "connection.readyToPair" : "connection.localUnavailable")}</CardDescription>
        </CardHeader>
        <CardContent className="flex flex-col gap-4">
          {local.error && <ProblemDisplay problem={local.error} busy={local.checking || local.pairing}
            actions={{ retry: () => void (local.ready ? local.pairLocal() : local.check(true, true)) }} />}
          {launchError && <ProblemDisplay problem={launchError} actions={{ retry: () => void changeAutostart(!local.autostart) }} busy={saving} />}
          <Field orientation="horizontal" data-disabled={saving}>
            <FieldLabel htmlFor="pair-autostart" className="flex-1">{translate(locale, "connection.startOnLaunch")}</FieldLabel>
            <Switch id="pair-autostart" checked={local.autostart} onCheckedChange={enabled => void changeAutostart(enabled)} disabled={saving} />
          </Field>
          <div className="flex flex-wrap gap-2">
            {local.ready && <Button disabled={pending || local.checking} onClick={() => void local.pairLocal()}>
              {local.pairing ? <Spinner data-icon="inline-start" /> : <LinkIcon data-icon="inline-start" />} {translate(locale, "connection.pairLocal")}
            </Button>}
            <Button variant="outline" disabled={local.checking || pending} onClick={() => void local.check()}>
              {local.checking ? <Spinner data-icon="inline-start" /> : <RefreshCwIcon data-icon="inline-start" />} {translate(locale, local.autostart ? "connection.startOrCheckLocal" : "connection.checkLocal")}
            </Button>
          </div>
        </CardContent>
      </Card>
      <Card>
        <CardHeader>
          <CardTitle className="flex items-center gap-2"><ServerIcon className="size-4" aria-hidden="true" /> {translate(locale, "connection.pairWithCode")}</CardTitle>
          <CardDescription>{translate(locale, "connection.pairInstructions")}</CardDescription>
        </CardHeader>
        <CardContent>
          <form noValidate onSubmit={event => { event.preventDefault(); void pairService({ serviceUrl, code }, undefined, connectionGeneration); }}>
            <FieldGroup>
              <Field data-disabled={pending} data-invalid={!!addressError}>
                <FieldLabel htmlFor="daemon-address">{translate(locale, "connection.address")}</FieldLabel>
                <Input id="daemon-address" type="url" placeholder="https://daemon.example.com" value={serviceUrl} onChange={event => setServiceUrl(event.target.value)} required disabled={pending}
                  aria-invalid={!!addressError} aria-describedby={addressError ? "daemon-address-error" : undefined} />
                {addressError && <ProblemDisplay problem={addressError} variant="field" id="daemon-address-error"
                  actions={{ ...(retryPairing && { retry: retryPairing }) }} busy={pending} />}
              </Field>
              <Field data-disabled={pending} data-invalid={!!codeError}>
                <FieldLabel htmlFor="pairing-code">{translate(locale, "connection.pairingCode")}</FieldLabel>
                <Input ref={codeInput} id="pairing-code" autoComplete="off" value={code} onChange={event => setCode(event.target.value)} required disabled={pending}
                  aria-invalid={!!codeError} aria-describedby={codeError ? "pairing-code-error" : undefined} />
                {codeError && <ProblemDisplay problem={codeError} variant="field" id="pairing-code-error" actions={{ pairAgain }} />}
              </Field>
              <Button type="submit" variant="outline" className="self-start" disabled={pending}>
                {pairingPending && !local.pairing ? <Spinner data-icon="inline-start" /> : <LinkIcon data-icon="inline-start" />} {translate(locale, "connection.pair")}
              </Button>
            </FieldGroup>
          </form>
        </CardContent>
      </Card>
    </div>
  </main>;
}
