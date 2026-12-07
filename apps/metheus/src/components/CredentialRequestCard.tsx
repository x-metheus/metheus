import { useId, useRef, useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Card, CardContent, CardDescription, CardFooter, CardHeader, CardTitle } from "@/components/ui/card";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectGroup, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";
import { agentDaemon, DaemonError, type VaultCredential } from "../lib/agentDaemon.ts";
import { compatibleVaultCredentials, takeCredentialFields, type CredentialRequest, type CredentialResolution } from "../lib/credentialRequests.ts";
import type { ProblemBody } from "../lib/generated/problems.ts";
import { getShell } from "../lib/shell.ts";
import { vaultKindLabels } from "../lib/vaultCredentials.ts";
import { ProblemDisplay } from "./ProblemDisplay.tsx";

const terminalLabel = {
  fulfilled: "Credential supplied",
  declined: "Credential request declined",
  stale: "Credential request expired",
};

type Props = { request: CredentialRequest; daemon: string; disabled: boolean };

export function CredentialRequestCard(props: Props) {
  const { request } = props;
  if (request.status !== "pending") {
    const fulfillment = request.status === "fulfilled" ? request.fulfillment : undefined;
    return <p role="status" className="wrap-anywhere text-sm text-muted-foreground">
      {fulfillment?.persistence === "vault" ? `Saved · ${fulfillment.name}`
        : fulfillment?.persistence === "ephemeral" ? "Used once"
        : `${terminalLabel[request.status]} · ${request.label}`}
    </p>;
  }
  return <CredentialCaptureForm {...props} />;
}

function CredentialCaptureForm({ request, daemon, disabled }: Props) {
  const id = useId();
  const submitLock = useRef(false);
  const [sending, setSending] = useState(false);
  const [selection, setSelection] = useState<VaultCredential>();
  const [persistence, setPersistence] = useState(request.persistence);
  const [bindings, setBindings] = useState(request.allowedHosts.join("\n"));
  const [error, setError] = useState<string | ProblemBody>("");
  const requestedHosts = bindings.split(/[\s,]+/).filter(Boolean);
  const enabled = !disabled && !sending;
  const vault = useQuery({
    queryKey: ["credential-vault", daemon],
    queryFn: ({ signal }) => agentDaemon.vaultCredentials(daemon, signal),
    refetchOnMount: "always",
    enabled: !disabled,
  });
  const bindingsPreview = useQuery({
    queryKey: ["credential-request-host-bindings", daemon, requestedHosts],
    queryFn: ({ signal }) => agentDaemon.validateCredentialBindings(daemon, requestedHosts, signal),
    enabled: enabled && !selection && requestedHosts.length > 0,
    retry: false,
  });
  const choices = compatibleVaultCredentials(vault.data ?? [], request);
  const selected = selection && choices.find(item => item.handle === selection.handle && item.revision === selection.revision);
  const actualHosts = selection ? selected?.allowedHosts : requestedHosts.length ? bindingsPreview.data : [];
  const oneTime = persistence === "ephemeral";
  const needsHost = !oneTime && request.kind !== "custom";
  const canSubmit = enabled && !!actualHosts && (!needsHost || actualHosts.length > 0);
  const link = request.url ? URL.parse(request.url) : null;
  const safeLink = link?.protocol === "https:" && !link.username && !link.password ? link : null;

  async function resolve(resolution: CredentialResolution) {
    if (!enabled || submitLock.current) return;
    submitLock.current = true;
    setSending(true);
    setError("");
    try {
      await agentDaemon.resolveCredentialRequest(daemon, request, resolution);
    } catch (failure) {
      setError(failure instanceof DaemonError ? failure.problem ?? failure.message : "Could not confirm the decision. Check Conversation activity.");
      submitLock.current = false;
      setSending(false);
      if (resolution.decision === "select" && failure instanceof DaemonError && (failure.status === 404 || failure.status === 409)) {
        setSelection(undefined);
        void vault.refetch();
      }
    }
  }

  return <Card aria-labelledby={`${id}-label`}>
    <CardHeader>
      <Badge variant="outline">{vaultKindLabels[request.kind]}</Badge>
      <CardTitle id={`${id}-label`} className="line-clamp-3 wrap-anywhere whitespace-pre-wrap">{request.label}</CardTitle>
      <CardDescription className="line-clamp-6 wrap-anywhere whitespace-pre-wrap">{request.reason}</CardDescription>
      {safeLink && <a href={safeLink.href} rel="noopener noreferrer nofollow" className="wrap-anywhere text-sm underline"
        onAuxClick={event => event.preventDefault()} onClick={event => {
          event.preventDefault();
          void getShell().browser.open(safeLink.href).catch(() => setError("Could not open credential link."));
        }}>{safeLink.host}</a>}
    </CardHeader>
    <form autoComplete="off" className="flex flex-col gap-4" onSubmit={event => {
      event.preventDefault();
      if (!canSubmit || submitLock.current) return;
      if (selected) {
        void resolve({ decision: "select", handle: selected.handle, revision: selected.revision });
      } else {
        const form = event.currentTarget;
        const name = oneTime ? "" : form.querySelector<HTMLInputElement>("[data-credential-name]")?.value.trim() ?? "";
        const fields = takeCredentialFields(form.querySelectorAll<HTMLInputElement>("[data-credential-field]"));
        void resolve({ decision: "save", persistence, name, allowedHosts: actualHosts, fields });
      }
    }}>
      <CardContent>
        <FieldGroup className="gap-4">
          {error && (typeof error === "string"
            ? <Alert variant="destructive"><AlertDescription>{error}</AlertDescription></Alert>
            : <ProblemDisplay problem={error} />)}
          {(choices.length > 0 || selection) && <Field>
            <FieldLabel htmlFor={`${id}-selection`}>Credential to supply</FieldLabel>
            <Select value={selection?.handle ?? "new"} disabled={!enabled}
              onValueChange={handle => { setSelection(choices.find(choice => choice.handle === handle)); setError(""); }}>
              <SelectTrigger id={`${id}-selection`} className="max-w-full">
                <SelectValue>{selection?.name ?? "Supply a new credential"}</SelectValue>
              </SelectTrigger>
              <SelectContent><SelectGroup>
                <SelectItem value="new">Supply a new credential</SelectItem>
                {choices.map(choice => <SelectItem key={choice.handle} value={choice.handle}>{choice.name}</SelectItem>)}
              </SelectGroup></SelectContent>
            </Select>
          </Field>}
          {vault.isError && <Button type="button" variant="outline" size="sm" className="self-start" disabled={!enabled || vault.isFetching}
            onClick={() => void vault.refetch()}>Reload saved credentials</Button>}
          {!selection ? <>
            <Field hidden={oneTime}>
              <FieldLabel htmlFor={`${id}-name`}>Name</FieldLabel>
              <Input id={`${id}-name`} data-credential-name defaultValue={request.suggestedName} required={!oneTime} disabled={!enabled} />
            </Field>
            {request.fields.map(field => <Field key={field.name}>
              <div className="flex flex-wrap items-center gap-2">
                <FieldLabel htmlFor={`${id}-field-${field.name}`} className="whitespace-pre-wrap">{field.label}</FieldLabel>
                {!field.secret && <Badge variant="secondary">Visible to Bot</Badge>}
              </div>
              <Input id={`${id}-field-${field.name}`} name={field.name} data-credential-field type={field.secret ? "password" : "text"}
                placeholder={field.placeholder} autoComplete={field.secret ? "new-password" : "off"} required disabled={!enabled} spellCheck={false} />
            </Field>)}
            <Field data-invalid={bindingsPreview.isError || undefined}>
              <FieldLabel htmlFor={`${id}-hosts`}>Bound hosts</FieldLabel>
              <Textarea id={`${id}-hosts`} value={bindings} onChange={event => setBindings(event.target.value)}
                placeholder="One binding per line" required={needsHost} disabled={!enabled}
                autoCapitalize="none" spellCheck={false} aria-invalid={bindingsPreview.isError || undefined} />
            </Field>
          </> : request.fields.filter(field => !field.secret).map(field => <div key={field.name} className="flex flex-wrap items-center gap-2 text-sm">
            <span className="whitespace-pre-wrap">{field.label}</span><Badge variant="secondary">Visible to Bot</Badge>
          </div>)}
          {!selection && !request.vaultOnly && <Field orientation="horizontal" data-disabled={!enabled || undefined}>
            <Switch id={`${id}-one-time`} checked={oneTime} disabled={!enabled}
              onCheckedChange={checked => { setPersistence(checked ? "ephemeral" : "vault"); setError(""); }} />
            <FieldLabel htmlFor={`${id}-one-time`}>One-time use</FieldLabel>
          </Field>}
          <Alert className="border-foreground">
            <AlertTitle>{selection ? "Will use the saved Vault Credential"
              : oneTime ? "One-time use only — expires after this task or 10 minutes"
              : "Will save to Credential Vault"}</AlertTitle>
            <AlertDescription className="wrap-anywhere">
              {actualHosts ? `Bound hosts: ${actualHosts.join(", ") || "None"}`
                : selection ? "This credential changed. Select it again to review its current bindings."
                : bindingsPreview.error instanceof DaemonError ? bindingsPreview.error.message
                : bindingsPreview.isError ? "Could not verify host bindings. Reconnect and try again."
                : "Checking host bindings…"}
            </AlertDescription>
          </Alert>
        </FieldGroup>
      </CardContent>
      <CardFooter className="justify-end gap-2">
        <Button type="button" variant="outline" disabled={!enabled} onClick={() => void resolve({ decision: "decline" })}>Decline</Button>
        <Button type="submit" disabled={!canSubmit}>Submit</Button>
      </CardFooter>
    </form>
  </Card>;
}
