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
import { agentDaemon, type VaultCredential } from "../lib/agentDaemon.ts";
import { compatibleVaultCredentials, takeCredentialFields, type CredentialRequest, type CredentialResolution } from "../lib/credentialRequests.ts";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { problemField, problemFromError, shellNotice } from "../lib/problems.ts";
import { resultOf } from "../lib/daemonIpc.ts";
import { commands, type ConnectionGeneration, type ConnectionScope } from "../lib/generated/bindings.ts";
import { vaultKindLabels } from "../lib/vaultCredentials.ts";
import { ProblemDisplay } from "./ProblemDisplay.tsx";

const terminalLabel = {
  fulfilled: "Credential supplied",
  declined: "Credential request declined",
  stale: "Credential request expired",
};

type Props = { request: CredentialRequest; daemon: string; connectionGeneration?: ConnectionGeneration | undefined; disabled: boolean };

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

function CredentialCaptureForm({ request, daemon, connectionGeneration = "0", disabled }: Props) {
  const scope: ConnectionScope = { expectedOrigin: daemon, connectionGeneration };
  const id = useId();
  const submitLock = useRef(false);
  const [sending, setSending] = useState(false);
  const [selection, setSelection] = useState<VaultCredential>();
  const [persistence, setPersistence] = useState(request.persistence);
  const [bindings, setBindings] = useState(request.allowedHosts.join("\n"));
  const [hostsTouched, setHostsTouched] = useState(false);
  const [error, setError] = useState<DisplayProblem>();
  const requestedHosts = bindings.split(/[\s,]+/).filter(Boolean);
  const enabled = !disabled && !sending;
  const vault = useQuery({
    queryKey: ["credential-vault", daemon],
    queryFn: ({ signal }) => agentDaemon.vaultCredentials(scope, signal),
    refetchOnMount: "always",
    enabled: !disabled,
  });
  const bindingsPreview = useQuery({
    queryKey: ["credential-request-host-bindings", daemon, requestedHosts],
    queryFn: ({ signal }) => agentDaemon.validateCredentialBindings(scope, requestedHosts, signal),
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
  const canChangePersistence = !selection && !request.vaultOnly;
  const selectionProblem = problemField(error?.field === "handle" ? error : selection && !selected
    ? { code: "credential_request_selection_changed", field: "handle" } : undefined, "handle", `${id}-selection`);
  const nameProblem = problemField(selection || oneTime ? undefined : error, "name", `${id}-name`);
  const previewError = bindingsPreview.error;
  const previewProblem: DisplayProblem | undefined = previewError ? {
    ...problemFromError(previewError),
    field: "allowedHosts",
  } : hostsTouched && needsHost && requestedHosts.length === 0
    ? { code: "vault_hosts_required", field: "allowedHosts" }
    : undefined;
  const hostProblem = problemField(selection ? undefined : error?.field === "allowedHosts" ? error : previewProblem,
    "allowedHosts", `${id}-hosts`);
  const persistenceProblem = problemField(canChangePersistence ? error : undefined, "persistence", `${id}-one-time`);
  const fieldsProblem = !selection && error?.field === "fields" ? error : undefined;
  const valueProblem = !selection && request.fields.some(field => error?.field === `fields.${field.name}`);
  const banner = error && selectionProblem.error !== error && !nameProblem.error
    && hostProblem.error !== error && !persistenceProblem.error && !fieldsProblem && !valueProblem;

  async function resolve(resolution: CredentialResolution) {
    if (!enabled || submitLock.current) return;
    submitLock.current = true;
    setSending(true);
    setError(undefined);
    try {
      await agentDaemon.resolveCredentialRequest(scope, request, resolution);
    } catch (failure) {
      const problem = problemFromError(failure);
      setError(problem);
      submitLock.current = false;
      setSending(false);
      if (resolution.decision === "select" && problem.code === "credential_request_selection_changed") {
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
          void resultOf(commands.openBrowser(safeLink.href)).catch(error => setError(shellNotice(error, { code: "shell_browser_open_failed" })));
        }}>{safeLink.host}</a>}
    </CardHeader>
    <form autoComplete="off" noValidate className="flex flex-col gap-4" onSubmit={event => {
      event.preventDefault();
      if (!canSubmit || submitLock.current) return;
      if (selected) {
        void resolve({ decision: "select", handle: selected.handle, revision: selected.revision });
      } else {
        const form = event.currentTarget;
        const nameInput = form.querySelector<HTMLInputElement>("[data-credential-name]");
        const name = oneTime ? "" : nameInput?.value.trim() ?? "";
        if (!oneTime && !name) {
          setError({ code: "vault_name_required", field: "name" });
          nameInput?.focus();
          return;
        }
        const inputs = Array.from(form.querySelectorAll<HTMLInputElement>("[data-credential-field]"));
        const missing = inputs.find(input => !input.value);
        if (missing) {
          setError({ code: "vault_field_required", field: `fields.${missing.name}` });
          missing.focus();
          return;
        }
        void resolve({ decision: "save", persistence, name, allowedHosts: actualHosts, fields: takeCredentialFields(inputs) });
      }
    }}>
      <CardContent>
        <FieldGroup className="gap-4">
          {banner && <ProblemDisplay problem={error} />}
          {(choices.length > 0 || selection || selectionProblem.error) && <Field data-invalid={selectionProblem.control["aria-invalid"]}>
            <FieldLabel htmlFor={`${id}-selection`}>Credential to supply</FieldLabel>
            <Select value={selection?.handle ?? "new"} disabled={!enabled}
              onValueChange={handle => { setSelection(choices.find(choice => choice.handle === handle)); setError(undefined); }}>
              <SelectTrigger id={`${id}-selection`} className="max-w-full" {...selectionProblem.control}>
                <SelectValue>{selection?.name ?? "Supply a new credential"}</SelectValue>
              </SelectTrigger>
              <SelectContent><SelectGroup>
                <SelectItem value="new">Supply a new credential</SelectItem>
                {choices.map(choice => <SelectItem key={choice.handle} value={choice.handle}>{choice.name}</SelectItem>)}
              </SelectGroup></SelectContent>
            </Select>
            {selectionProblem.error && <ProblemDisplay problem={selectionProblem.error} variant="field" id={selectionProblem.id} />}
          </Field>}
          {vault.isError && <ProblemDisplay problem={problemFromError(vault.error)}
            actions={{ retry: () => void vault.refetch() }} busy={!enabled || vault.isFetching} />}
          {!selection ? <>
            <Field hidden={oneTime} data-invalid={nameProblem.control["aria-invalid"]}>
              <FieldLabel htmlFor={`${id}-name`}>Name</FieldLabel>
              <Input id={`${id}-name`} data-credential-name defaultValue={request.suggestedName} required={!oneTime} disabled={!enabled} {...nameProblem.control} />
              {nameProblem.error && <ProblemDisplay problem={nameProblem.error} variant="field" id={nameProblem.id} />}
            </Field>
            {request.fields.map(field => {
              const inputId = `${id}-field-${field.name}`;
              const fieldProblem = problemField(error, `fields.${field.name}`, inputId);
              return <Field key={field.name} data-invalid={fieldProblem.control["aria-invalid"]}>
                <div className="flex flex-wrap items-center gap-2">
                  <FieldLabel htmlFor={inputId} className="whitespace-pre-wrap">{field.label}</FieldLabel>
                  {!field.secret && <Badge variant="secondary">Visible to Bot</Badge>}
                </div>
                <Input id={inputId} name={field.name} data-credential-field type={field.secret ? "password" : "text"}
                  placeholder={field.placeholder} autoComplete={field.secret ? "new-password" : "off"} required disabled={!enabled}
                  spellCheck={false} {...fieldProblem.control} />
                {fieldProblem.error && <ProblemDisplay problem={fieldProblem.error} variant="field" id={fieldProblem.id} />}
              </Field>;
            })}
            {fieldsProblem && <ProblemDisplay problem={fieldsProblem} variant="field" />}
            <Field data-invalid={hostProblem.control["aria-invalid"]}>
              <FieldLabel htmlFor={`${id}-hosts`}>Bound hosts</FieldLabel>
              <Textarea id={`${id}-hosts`} value={bindings} onBlur={() => setHostsTouched(true)} onChange={event => {
                setHostsTouched(true);
                setBindings(event.target.value);
                if (error?.field === "allowedHosts") setError(undefined);
              }} placeholder="One binding per line" required={needsHost} disabled={!enabled}
                autoCapitalize="none" spellCheck={false} {...hostProblem.control} />
              {hostProblem.error && <ProblemDisplay problem={hostProblem.error} variant="field" id={hostProblem.id}
                actions={{ retry: () => void bindingsPreview.refetch() }} busy={!enabled || bindingsPreview.isFetching} />}
            </Field>
          </> : request.fields.filter(field => !field.secret).map(field => <div key={field.name} className="flex flex-wrap items-center gap-2 text-sm">
            <span className="whitespace-pre-wrap">{field.label}</span><Badge variant="secondary">Visible to Bot</Badge>
          </div>)}
          {canChangePersistence && <Field orientation="horizontal" data-disabled={!enabled || undefined} data-invalid={persistenceProblem.control["aria-invalid"]}>
            <Switch id={`${id}-one-time`} checked={oneTime} disabled={!enabled} {...persistenceProblem.control}
              onCheckedChange={checked => {
                setPersistence(checked ? "ephemeral" : "vault");
                setHostsTouched(true);
                setError(undefined);
              }} />
            <FieldLabel htmlFor={`${id}-one-time`}>One-time use</FieldLabel>
            {persistenceProblem.error && <ProblemDisplay problem={persistenceProblem.error} variant="field" id={persistenceProblem.id} />}
          </Field>}
          <Alert className="border-foreground">
            <AlertTitle>{selection ? "Will use the saved Vault Credential"
              : oneTime ? "One-time use only — expires after this task or 10 minutes"
              : "Will save to Credential Vault"}</AlertTitle>
            {(actualHosts || (!selection && !bindingsPreview.isError)) && <AlertDescription className="wrap-anywhere">
              {actualHosts ? `Bound hosts: ${actualHosts.join(", ") || "None"}` : "Checking host bindings…"}
            </AlertDescription>}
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
