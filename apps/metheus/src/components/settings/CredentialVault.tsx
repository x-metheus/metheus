import { useId, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { CircleAlertIcon, PlusIcon } from "@/components/icons";
import { Alert, AlertDescription } from "@/components/ui/alert";
import {
  AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription,
  AlertDialogFooter, AlertDialogHeader, AlertDialogTitle, AlertDialogTrigger,
} from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { Empty, EmptyDescription, EmptyHeader } from "@/components/ui/empty";
import { Field, FieldDescription, FieldGroup, FieldLabel, FieldLegend, FieldSet } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import {
  agentDaemon, DaemonError, type VaultCredential, type VaultCredentialKind, type VaultCredentialUpdate, type VaultField,
} from "../../lib/agentDaemon.ts";
import { filterVaultCredentials, vaultCredentialUpdate, vaultKindLabels } from "../../lib/vaultCredentials.ts";

const templates: Record<VaultCredentialKind, readonly (VaultField & { required?: boolean })[]> = {
  api_token: [
    { name: "token", label: "API token", secret: true, hasValue: false, required: true },
    { name: "header_name", label: "Header name", secret: false },
    { name: "client_id", label: "Client ID", secret: false },
  ],
  login: [
    { name: "username", label: "Username", secret: false, required: true },
    { name: "password", label: "Password", secret: true, hasValue: false, required: true },
    { name: "totp_secret", label: "TOTP secret", secret: true, hasValue: false },
  ],
  custom: [],
};

export function CredentialVault({ baseUrl }: { baseUrl: string }) {
  const queryClient = useQueryClient();
  const queryKey = ["credential-vault", baseUrl];
  const vault = useQuery({
    queryKey, queryFn: ({ signal }) => agentDaemon.vaultCredentials(baseUrl, signal),
    refetchOnMount: "always",
  });
  const [search, setSearch] = useState("");
  const [selection, setSelection] = useState<VaultCredential | "new">();
  const credentials = filterVaultCredentials(vault.data ?? [], search);

  return <section aria-labelledby="settings-credential-vault" className="flex flex-col gap-4">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <h2 id="settings-credential-vault" tabIndex={-1} className="text-lg font-semibold tracking-tight">Credential Vault</h2>
      <Button variant="outline" size="sm" disabled={!vault.data} onClick={() => setSelection("new")}>
        <PlusIcon data-icon="inline-start" /> Add credential
      </Button>
    </div>
    <Alert><CircleAlertIcon /><AlertDescription>
      Credential names, descriptions, bound hosts, and fields marked Visible to Bot can be sent to the model provider and saved in Message History. Enter secrets only in masked fields.
    </AlertDescription></Alert>
    {vault.isPending && <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground"><Spinner /> Loading credentials…</p>}
    {vault.isError && <>
      <VaultError message="Could not load credentials from the Agent Daemon." />
      <Button variant="outline" size="sm" className="self-start" disabled={vault.isFetching} onClick={() => void vault.refetch()}>Try again</Button>
    </>}
    {vault.data && <>
      {vault.data.length > 0 && <Field>
        <FieldLabel htmlFor="vault-search" className="sr-only">Search credentials</FieldLabel>
        <Input id="vault-search" type="search" placeholder="Search credentials" value={search} onChange={event => setSearch(event.target.value)} />
      </Field>}
      {credentials.length ? <ul role="list" className="divide-y divide-border rounded-xl border">
        {credentials.map(credential => <li key={credential.handle} className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2 px-3 py-2.5 sm:px-4">
          <div className="flex min-w-0 flex-[1_1_14rem] flex-col gap-1 text-sm">
            <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
              <span className="font-medium wrap-anywhere">{credential.name}</span>
              <Badge variant="outline">{vaultKindLabels[credential.kind]}</Badge>
              <Badge variant={credential.requireApprovalOnUse ? "secondary" : "outline"}>
                {credential.requireApprovalOnUse ? "Per-use approval required" : "Per-use approval off"}
              </Badge>
            </div>
            <p className="text-muted-foreground wrap-anywhere">{credential.allowedHosts.join(", ") || "No bound hosts"}</p>
            <p className="text-xs text-muted-foreground">Last used {credential.lastUsedAt
              ? <time dateTime={credential.lastUsedAt}>{new Date(credential.lastUsedAt).toLocaleString()}</time>
              : "· Never"}</p>
          </div>
          <Button variant="ghost" size="sm" aria-label={`Edit ${credential.name}`} onClick={() => setSelection(credential)}>Edit</Button>
        </li>)}
      </ul> : <Empty className="rounded-xl border p-4"><EmptyHeader><EmptyDescription>
        {vault.data.length ? "No credentials match your search." : "No credentials saved on this Agent Daemon."}
      </EmptyDescription></EmptyHeader></Empty>}
    </>}
    {selection && <VaultEditor baseUrl={baseUrl} credential={selection === "new" ? undefined : selection}
      close={() => setSelection(undefined)} refresh={() => queryClient.invalidateQueries({ queryKey })} />}
  </section>;
}

function VaultError({ message }: { message: string }) {
  return <Alert variant="destructive" role="alert"><CircleAlertIcon /><AlertDescription>{message}</AlertDescription></Alert>;
}

function VaultEditor({ baseUrl, credential, close, refresh }: {
  baseUrl: string;
  credential: VaultCredential | undefined;
  close: () => void;
  refresh: () => Promise<void>;
}) {
  const [pending, setPending] = useState<"save" | "delete">();
  const [error, setError] = useState("");
  const [deleting, setDeleting] = useState(false);

  async function save(update: VaultCredentialUpdate) {
    if (pending) return;
    setPending("save");
    setError("");
    try {
      await agentDaemon.saveVaultCredential(baseUrl, update, credential?.handle);
      close();
      await refresh();
    } catch (error) {
      setError(error instanceof DaemonError ? error.message : "Could not save the credential.");
      if (error instanceof DaemonError && error.status === 409) void refresh();
    } finally {
      setPending(undefined);
    }
  }

  async function remove() {
    if (!credential || pending) return;
    setPending("delete");
    setError("");
    try {
      await agentDaemon.removeVaultCredential(baseUrl, credential.handle);
      close();
      await refresh();
    } catch (error) {
      setError(error instanceof DaemonError ? error.message : "Could not delete the credential.");
    } finally {
      setPending(undefined);
    }
  }

  return <Dialog open onOpenChange={open => { if (!open && !pending) close(); }}>
    <DialogContent className="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-lg" showCloseButton={!pending}>
      <DialogHeader className="pr-7">
        <DialogTitle className="wrap-anywhere">{credential ? `Edit ${credential.name}` : "Add credential"}</DialogTitle>
      </DialogHeader>
      {!deleting && error && <VaultError message={error} />}
      <VaultForm credential={credential} disabled={!!pending} saving={pending === "save"} close={close} save={update => void save(update)} />
      {credential && <AlertDialog open={deleting} onOpenChange={open => {
        if (pending) return;
        setError("");
        setDeleting(open);
      }}>
        <AlertDialogTrigger render={<Button variant="ghost" size="sm" className="justify-self-start" disabled={!!pending} />}>
          Delete credential
        </AlertDialogTrigger>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle className="wrap-anywhere">Delete {credential.name}?</AlertDialogTitle>
            <AlertDialogDescription>This removes the credential for all Bots on this Agent Daemon.</AlertDialogDescription>
          </AlertDialogHeader>
          {error && <VaultError message={error} />}
          <AlertDialogFooter>
            <AlertDialogCancel disabled={!!pending}>Cancel</AlertDialogCancel>
            <AlertDialogAction variant="destructive" disabled={!!pending} onClick={() => void remove()}>
              {pending === "delete" && <Spinner data-icon="inline-start" />} Delete credential
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>}
    </DialogContent>
  </Dialog>;
}

function VaultForm({ credential, disabled, saving, close, save }: {
  credential: VaultCredential | undefined;
  disabled: boolean;
  saving: boolean;
  close: () => void;
  save: (update: VaultCredentialUpdate) => void;
}) {
  const id = useId();
  const [kind, setKind] = useState<VaultCredentialKind>(credential?.kind ?? "api_token");
  const [added, setAdded] = useState<VaultField[]>([]);
  const [fieldName, setFieldName] = useState("");
  const template = templates[kind];
  const fieldKeys = new Set(template.map(field => field.name));
  const fields = [
    ...template.map(field => credential?.fields.find(saved => saved.name === field.name) ?? field),
    ...(credential?.fields.filter(field => !fieldKeys.has(field.name)) ?? []),
    ...added,
  ];
  const canAdd = /^[a-z0-9_]+$/.test(fieldName) && !fields.some(field => field.name === fieldName);

  function addField() {
    if (!canAdd || disabled) return;
    setAdded([...added, { name: fieldName, label: fieldName, secret: true, hasValue: false }]);
    setFieldName("");
  }

  return <form autoComplete="off" onSubmit={event => {
    event.preventDefault();
    if (disabled) return;
    const form = event.currentTarget;
    const update = vaultCredentialUpdate(new FormData(form), kind, fields, credential);
    for (const input of form.querySelectorAll<HTMLInputElement>('input[type="password"]')) input.value = "";
    save(update);
  }}>
    <FieldGroup className="gap-4">
      {credential ? <Badge variant="outline">{vaultKindLabels[kind]}</Badge> : <Field>
        <FieldLabel id={`${id}-kind`}>Credential kind</FieldLabel>
        <ToggleGroup aria-labelledby={`${id}-kind`} value={[kind]} disabled={disabled} size="sm" variant="outline" className="flex-wrap"
          onValueChange={([next]) => {
            if (!next || next === kind) return;
            setKind(next as VaultCredentialKind);
            setAdded([]);
            setFieldName("");
          }}>
          {Object.entries(vaultKindLabels).map(([value, label]) => <ToggleGroupItem key={value} value={value}>{label}</ToggleGroupItem>)}
        </ToggleGroup>
      </Field>}
      <Field>
        <FieldLabel htmlFor={`${id}-name`}>Name</FieldLabel>
        <Input id={`${id}-name`} name="name" defaultValue={credential?.name} required disabled={disabled} />
      </Field>
      <Field>
        <FieldLabel htmlFor={`${id}-description`}>Description</FieldLabel>
        <Textarea id={`${id}-description`} name="description" defaultValue={credential?.description ?? ""} disabled={disabled} />
      </Field>
      <Field>
        <FieldLabel htmlFor={`${id}-hosts`}>Bound hosts</FieldLabel>
        <Textarea id={`${id}-hosts`} name="allowedHosts" defaultValue={credential?.allowedHosts.join("\n")}
          required={kind !== "custom"} disabled={disabled} autoCapitalize="none" spellCheck={false} aria-describedby={`${id}-host-help`} />
        <FieldDescription id={`${id}-host-help`}>
          Enter one binding per line, such as api.example.com or *.internal.example. A wildcard matches one subdomain label.
          {kind === "custom" && " Leave blank for shell-only use."}
        </FieldDescription>
      </Field>
      <Field orientation="horizontal">
        <Switch id={`${id}-approval`} name="requireApprovalOnUse" defaultChecked={credential?.requireApprovalOnUse} disabled={disabled} />
        <FieldLabel htmlFor={`${id}-approval`}>Require approval on every use</FieldLabel>
      </Field>
      <Field orientation="horizontal">
        <Switch id={`${id}-query`} name="allowInQuery" defaultChecked={credential?.allowInQuery} disabled={disabled} />
        <FieldLabel htmlFor={`${id}-query`}>Allow secrets in HTTP query parameters</FieldLabel>
      </Field>
      <FieldSet key={kind}>
        <FieldLegend>Credential fields</FieldLegend>
        <FieldGroup className="gap-4">
          {fields.map((field, index) => <VaultFieldInput key={field.name} field={field} disabled={disabled}
            required={!credential && !!template[index]?.required} />)}
          <Field>
            <FieldLabel htmlFor={`${id}-field-name`}>New secret field name</FieldLabel>
            <Input id={`${id}-field-name`} value={fieldName} onChange={event => setFieldName(event.target.value)}
              onKeyDown={event => { if (event.key === "Enter") { event.preventDefault(); addField(); } }}
              placeholder="e.g. verification_code" disabled={disabled} autoCapitalize="none" spellCheck={false}
              aria-describedby={`${id}-field-help`} />
            <FieldDescription id={`${id}-field-help`}>Use a unique name with lowercase letters, numbers, or underscores.</FieldDescription>
            <Button type="button" variant="outline" size="sm" className="self-start" disabled={!canAdd || disabled} onClick={addField}>
              <PlusIcon data-icon="inline-start" /> Add field
            </Button>
          </Field>
        </FieldGroup>
      </FieldSet>
      <DialogFooter>
        <Button type="button" variant="outline" disabled={disabled} onClick={close}>Cancel</Button>
        <Button type="submit" disabled={disabled}>{saving && <Spinner data-icon="inline-start" />} Save credential</Button>
      </DialogFooter>
    </FieldGroup>
  </form>;
}

function VaultFieldInput({ field, required, disabled }: { field: VaultField; required: boolean; disabled: boolean }) {
  const id = useId();
  const [clear, setClear] = useState(false);
  const saved = field.secret && field.hasValue;
  return <Field>
    <div className="flex flex-wrap items-center gap-2">
      <FieldLabel htmlFor={id}>{field.label}</FieldLabel>
      {field.secret ? saved && <Badge variant="outline">Saved</Badge> : <Badge variant="secondary">Visible to Bot</Badge>}
    </div>
    <Input id={id} name={`field:${field.name}`} type={field.secret ? "password" : "text"}
      autoComplete={field.secret ? "new-password" : "off"} defaultValue={field.secret ? undefined : field.value}
      placeholder={saved ? "Leave blank to keep the saved value" : undefined} disabled={disabled || clear} required={required} />
    {saved && <Field orientation="horizontal">
      <Switch id={`${id}-clear`} name={`clear:${field.name}`} checked={clear} onCheckedChange={setClear} disabled={disabled} />
      <FieldLabel htmlFor={`${id}-clear`}>Clear saved {field.label}</FieldLabel>
    </Field>}
  </Field>;
}
