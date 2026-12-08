import { useId, useRef, useState } from "react";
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
import { Input, inputClassName } from "@/components/ui/input";
import { Spinner } from "@/components/ui/spinner";
import { Switch } from "@/components/ui/switch";
import { Textarea } from "@/components/ui/textarea";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import {
  agentDaemon, DaemonError, type VaultCredential, type VaultCredentialKind, type VaultCredentialUpdate, type VaultField,
} from "../../lib/agentDaemon.ts";
import type { ConnectionGeneration, ConnectionScope } from "../../lib/generated/bindings.ts";
import type { DisplayProblem } from "../../lib/i18n/problems/types.ts";
import { problemField, problemFromError } from "../../lib/problems.ts";
import { translate } from "../../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../../lib/i18n/displayLanguage.tsx";
import { en } from "../../lib/i18n/en.ts";
import { filterVaultCredentials, vaultCredentialUpdate, vaultKindLabelKeys } from "../../lib/vaultCredentials.ts";
import { ProblemDisplay } from "../ProblemDisplay.tsx";

type TemplateFieldLabel = Extract<keyof typeof en, `settings.vault.field.${string}`>;
type TemplateField = { name: string; labelKey: TemplateFieldLabel; secret: boolean; required?: boolean };

const templates: Record<VaultCredentialKind, readonly TemplateField[]> = {
  api_token: [
    { name: "token", labelKey: "settings.vault.field.token", secret: true, required: true },
    { name: "header_name", labelKey: "settings.vault.field.headerName", secret: false },
    { name: "client_id", labelKey: "settings.vault.field.clientId", secret: false },
  ],
  login: [
    { name: "username", labelKey: "settings.vault.field.username", secret: false, required: true },
    { name: "password", labelKey: "settings.vault.field.password", secret: true, required: true },
    { name: "totp_secret", labelKey: "settings.vault.field.totpSecret", secret: true },
  ],
  custom: [],
};

export function CredentialVault({ baseUrl, connectionGeneration = "0" }: { baseUrl: string; connectionGeneration?: ConnectionGeneration }) {
  const { locale } = useDisplayLanguage();
  const queryClient = useQueryClient();
  const scope: ConnectionScope = { expectedOrigin: baseUrl, connectionGeneration };
  const queryKey = ["credential-vault", baseUrl];
  const vault = useQuery({
    queryKey, queryFn: ({ signal }) => agentDaemon.vaultCredentials(scope, signal),
    refetchOnMount: "always",
  });
  const [search, setSearch] = useState("");
  const [selection, setSelection] = useState<VaultCredential | "new">();
  const credentials = filterVaultCredentials(vault.data ?? [], search, locale);
  const searchLabel = translate(locale, "settings.vault.search");

  return <section aria-labelledby="settings-credential-vault" className="flex flex-col gap-4">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <h2 id="settings-credential-vault" tabIndex={-1} className="text-lg font-semibold tracking-tight">{translate(locale, "settings.vault.title")}</h2>
      <Button variant="outline" size="sm" disabled={!vault.data} onClick={() => setSelection("new")}>
        <PlusIcon data-icon="inline-start" /> {translate(locale, "settings.vault.add")}
      </Button>
    </div>
    <Alert><CircleAlertIcon /><AlertDescription>
      {translate(locale, "settings.vault.visibilityWarning")}
    </AlertDescription></Alert>
    {vault.isPending && <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground"><Spinner /> {translate(locale, "settings.vault.loading")}</p>}
    {vault.isError && <ProblemDisplay
      problem={problemFromError(vault.error)}
      actions={{ retry: () => void vault.refetch() }} busy={vault.isFetching} />}
    {vault.data && <>
      {vault.data.length > 0 && <Field>
        <FieldLabel htmlFor="vault-search" className="sr-only">{searchLabel}</FieldLabel>
        <Input id="vault-search" type="search" placeholder={searchLabel} value={search} onChange={event => setSearch(event.target.value)} />
      </Field>}
      {credentials.length ? <ul role="list" className="divide-y divide-border rounded-xl border">
        {credentials.map(credential => <li key={credential.handle} className="flex flex-wrap items-center justify-between gap-x-4 gap-y-2 px-3 py-2.5 sm:px-4">
          <div className="flex min-w-0 flex-[1_1_14rem] flex-col gap-1 text-sm">
            <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
              <span className="font-medium wrap-anywhere">{credential.name}</span>
              <Badge variant="outline">{translate(locale, vaultKindLabelKeys[credential.kind])}</Badge>
              <Badge variant={credential.requireApprovalOnUse ? "secondary" : "outline"}>
                {translate(locale, credential.requireApprovalOnUse ? "settings.vault.approvalRequired" : "settings.vault.approvalOff")}
              </Badge>
            </div>
            <p className="text-muted-foreground wrap-anywhere">
              {credential.allowedHosts.join(", ") || translate(locale, "settings.vault.noBoundHosts")}
            </p>
            <p className="text-xs text-muted-foreground">{credential.lastUsedAt
              ? <time dateTime={credential.lastUsedAt}>{translate(locale, "settings.vault.lastUsed", {
                date: new Date(credential.lastUsedAt).toLocaleString(locale),
              })}</time>
              : translate(locale, "settings.vault.lastUsedNever")}</p>
          </div>
          <Button variant="ghost" size="sm" aria-label={translate(locale, "settings.common.editNamed", { name: credential.name })}
            onClick={() => setSelection(credential)}>{translate(locale, "settings.common.edit")}</Button>
        </li>)}
      </ul> : <Empty className="rounded-xl border p-4"><EmptyHeader><EmptyDescription>
        {translate(locale, vault.data.length ? "settings.vault.noMatch" : "settings.vault.empty")}
      </EmptyDescription></EmptyHeader></Empty>}
    </>}
    {selection && <VaultEditor scope={scope} credential={selection === "new" ? undefined : selection}
      close={() => setSelection(undefined)} refresh={() => queryClient.invalidateQueries({ queryKey })} />}
  </section>;
}

function VaultEditor({ scope, credential, close, refresh }: {
  scope: ConnectionScope;
  credential: VaultCredential | undefined;
  close: () => void;
  refresh: () => Promise<void>;
}) {
  const { locale } = useDisplayLanguage();
  const [pending, setPending] = useState<"save" | "delete">();
  const [error, setError] = useState<DisplayProblem>();
  const [deleting, setDeleting] = useState(false);

  async function save(update: VaultCredentialUpdate) {
    if (pending) return;
    setPending("save");
    setError(undefined);
    try {
      await agentDaemon.saveVaultCredential(scope, update, credential?.handle);
      close();
      await refresh();
    } catch (error) {
      setError(problemFromError(error));
      if (error instanceof DaemonError && error.status === 409) void refresh();
    } finally {
      setPending(undefined);
    }
  }

  async function remove() {
    if (!credential || pending) return;
    setPending("delete");
    setError(undefined);
    try {
      await agentDaemon.removeVaultCredential(scope, credential.handle);
      close();
      await refresh();
    } catch (error) {
      setError(problemFromError(error));
    } finally {
      setPending(undefined);
    }
  }

  function reload() {
    close();
    void refresh();
  }

  return <Dialog open onOpenChange={open => { if (!open && !pending) close(); }}>
    <DialogContent className="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-lg" showCloseButton={!pending}
      closeLabel={translate(locale, "settings.common.close")}>
      <DialogHeader className="pr-7">
        <DialogTitle className="wrap-anywhere">{credential
          ? translate(locale, "settings.common.editNamed", { name: credential.name })
          : translate(locale, "settings.vault.add")}</DialogTitle>
      </DialogHeader>
      <VaultForm credential={credential} disabled={!!pending} saving={pending === "save"} close={close}
        problem={deleting ? undefined : error} reload={reload} save={update => void save(update)} />
      {credential && <AlertDialog open={deleting} onOpenChange={open => {
        if (pending) return;
        setError(undefined);
        setDeleting(open);
      }}>
        <AlertDialogTrigger render={<Button variant="ghost" size="sm" className="justify-self-start" disabled={!!pending} />}>
          {translate(locale, "settings.vault.delete")}
        </AlertDialogTrigger>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle className="wrap-anywhere">
              {translate(locale, "settings.vault.deleteNamed", { name: credential.name })}
            </AlertDialogTitle>
            <AlertDialogDescription>{translate(locale, "settings.vault.deleteWarning")}</AlertDialogDescription>
          </AlertDialogHeader>
          {error && <ProblemDisplay problem={error}
            actions={{ reload, retry: () => void remove() }} busy={!!pending} />}
          <AlertDialogFooter>
            <AlertDialogCancel disabled={!!pending}>{translate(locale, "settings.common.cancel")}</AlertDialogCancel>
            <AlertDialogAction variant="destructive" disabled={!!pending} onClick={() => void remove()}>
              {pending === "delete" && <Spinner data-icon="inline-start" />} {translate(locale, "settings.vault.delete")}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>}
    </DialogContent>
  </Dialog>;
}

function VaultForm({ credential, disabled, saving, close, save, problem, reload }: {
  credential: VaultCredential | undefined;
  disabled: boolean;
  saving: boolean;
  close: () => void;
  save: (update: VaultCredentialUpdate) => void;
  problem: DisplayProblem | undefined;
  reload: () => void;
}) {
  const { locale } = useDisplayLanguage();
  const id = useId();
  const [kind, setKind] = useState<VaultCredentialKind>(credential?.kind ?? "api_token");
  const [added, setAdded] = useState<VaultField[]>([]);
  const [fieldName, setFieldName] = useState("");
  const [newFieldProblem, setNewFieldProblem] = useState<DisplayProblem>();
  const [validationProblem, setValidationProblem] = useState<DisplayProblem>();
  const [replacements, setReplacements] = useState(() => new Set<string>());
  const hasReplacementsToRetry = !saving && replacements.size > 0;
  const template = templates[kind];
  const fieldKeys = new Set(template.map(field => field.name));
  const savedFields = new Map(credential?.fields.map(field => [field.name, field]));
  const fields: VaultField[] = [
    ...template.map(({ name, labelKey, secret }): VaultField => {
      const label = translate("en", labelKey);
      return savedFields.get(name) ?? (secret ? { name, label, secret, hasValue: false } : { name, label, secret });
    }),
    ...(credential?.fields.filter(field => !fieldKeys.has(field.name)) ?? []),
    ...added,
  ];
  const problemFor = (field: string) => validationProblem?.field === field ? validationProblem : problem?.field === field ? problem : undefined;
  const kindProblem = problemField(problemFor("kind"), "kind", `${id}-kind`, hasReplacementsToRetry ? `${id}-kind-help` : undefined);
  const nameProblem = problemField(problemFor("name"), "name", `${id}-name`);
  const hostProblem = problemField(problemFor("allowedHosts"), "allowedHosts", `${id}-hosts`, `${id}-host-help`);
  const submittedNameProblem = problem?.field && /^fields\.\d+\.name$/.test(problem.field) ? problem : undefined;
  const customNameProblem = problemField(newFieldProblem ?? submittedNameProblem,
    newFieldProblem?.field ?? submittedNameProblem?.field ?? "", `${id}-field-name`, `${id}-field-help`);
  const fieldProblem = fields.some(field => problem?.field === `fields.${field.name}.value`);
  const banner = problem && kindProblem.error !== problem && nameProblem.error !== problem
    && hostProblem.error !== problem && customNameProblem.error !== problem && !fieldProblem;

  function addField() {
    if (disabled || !fieldName) return;
    if (!/^[a-z0-9_]+$/.test(fieldName)) {
      setNewFieldProblem({ code: "vault_field_name_invalid", field: "fields.name" });
      return;
    }
    if (fields.some(field => field.name === fieldName)) {
      setNewFieldProblem({ code: "vault_field_name_duplicate", field: "fields.name" });
      return;
    }
    setAdded([...added, { name: fieldName, label: fieldName, secret: true, hasValue: false }]);
    setFieldName("");
    setNewFieldProblem(undefined);
  }

  function discardReplacement(name: string) {
    if (validationProblem?.field === `fields.${name}.value`) setValidationProblem(undefined);
    setReplacements(current => {
      const next = new Set(current);
      next.delete(name);
      return next;
    });
  }

  return <form autoComplete="off" noValidate onSubmit={event => {
    event.preventDefault();
    if (disabled) return;
    const form = event.currentTarget;
    const data = new FormData(form);
    const missing = Array.from(form.querySelectorAll<HTMLInputElement | HTMLTextAreaElement>("input[required], textarea[required]"))
      .find(control => !control.disabled && (control.name.startsWith("field:") ? !control.value : !control.value.trim()));
    if (missing) {
      const field = missing.name;
      const validation: DisplayProblem = field === "name" ? { code: "vault_name_required", field }
        : field === "allowedHosts" ? { code: "vault_hosts_required", field }
        : { code: "vault_field_required", field: `fields.${field.slice("field:".length)}.value` };
      setValidationProblem(validation);
      missing.focus();
      return;
    }
    const submission = vaultCredentialUpdate(data, kind, fields, credential, replacements);
    if (!submission) return;
    setValidationProblem(undefined);
    for (const input of form.querySelectorAll<HTMLInputElement>('input[type="password"]')) input.value = "";
    setReplacements(submission.replacements);
    save(submission.update);
  }}>
    <FieldGroup className="gap-4">
      {banner && <ProblemDisplay problem={problem} actions={{ reload }} />}
      {credential ? <>
        <Badge variant="outline">{translate(locale, vaultKindLabelKeys[kind])}</Badge>
        {kindProblem.error && <ProblemDisplay problem={kindProblem.error} variant="field" id={kindProblem.id} />}
      </> : <Field data-invalid={kindProblem.control["aria-invalid"]}>
        <FieldLabel id={`${id}-kind`}>{translate(locale, "settings.vault.credentialKind")}</FieldLabel>
        <ToggleGroup aria-labelledby={`${id}-kind`} {...kindProblem.control}
          value={[kind]} disabled={disabled || hasReplacementsToRetry} size="sm" variant="outline" className="flex-wrap"
          onValueChange={([next]) => {
            if (!next || next === kind) return;
            setKind(next as VaultCredentialKind);
            setAdded([]);
            setFieldName("");
            setNewFieldProblem(undefined);
          }}>
          {Object.entries(vaultKindLabelKeys).map(([value, labelKey]) =>
            <ToggleGroupItem key={value} value={value}>{translate(locale, labelKey)}</ToggleGroupItem>,
          )}
        </ToggleGroup>
        {hasReplacementsToRetry && <FieldDescription id={`${id}-kind-help`}>
          {translate(locale, "settings.vault.discardPendingToChangeKind")}
        </FieldDescription>}
        {kindProblem.error && <ProblemDisplay problem={kindProblem.error} variant="field" id={kindProblem.id} />}
      </Field>}
      <Field data-invalid={nameProblem.control["aria-invalid"]}>
        <FieldLabel htmlFor={`${id}-name`}>{translate(locale, "settings.vault.name")}</FieldLabel>
        <Input id={`${id}-name`} name="name" defaultValue={credential?.name} required disabled={disabled} {...nameProblem.control} />
        {nameProblem.error && <ProblemDisplay problem={nameProblem.error} variant="field" id={nameProblem.id} />}
      </Field>
      <Field>
        <FieldLabel htmlFor={`${id}-description`}>{translate(locale, "settings.vault.description")}</FieldLabel>
        <Textarea id={`${id}-description`} name="description" defaultValue={credential?.description ?? ""} disabled={disabled} />
      </Field>
      <Field data-invalid={hostProblem.control["aria-invalid"]}>
        <FieldLabel htmlFor={`${id}-hosts`}>{translate(locale, "settings.vault.boundHosts")}</FieldLabel>
        <Textarea id={`${id}-hosts`} name="allowedHosts" defaultValue={credential?.allowedHosts.join("\n")}
          required={kind !== "custom"} disabled={disabled} autoCapitalize="none" spellCheck={false} {...hostProblem.control} />
        {hostProblem.error && <ProblemDisplay problem={hostProblem.error} variant="field" id={hostProblem.id} />}
        <FieldDescription id={`${id}-host-help`}>
          {translate(locale, "settings.vault.hostHelp")}
          {kind === "custom" && <> {translate(locale, "settings.vault.shellOnlyHostHelp")}</>}
        </FieldDescription>
      </Field>
      <Field orientation="horizontal">
        <Switch id={`${id}-approval`} name="requireApprovalOnUse" defaultChecked={credential?.requireApprovalOnUse} disabled={disabled} />
        <FieldLabel htmlFor={`${id}-approval`}>{translate(locale, "settings.vault.requireApproval")}</FieldLabel>
      </Field>
      <Field orientation="horizontal">
        <Switch id={`${id}-query`} name="allowInQuery" defaultChecked={credential?.allowInQuery} disabled={disabled} />
        <FieldLabel htmlFor={`${id}-query`}>{translate(locale, "settings.vault.allowInQuery")}</FieldLabel>
      </Field>
      <FieldSet key={kind}>
        <FieldLegend>{translate(locale, "settings.vault.fields")}</FieldLegend>
        <FieldGroup className="gap-4">
          {fields.map((field, index) => {
            const definition = template[index];
            // The daemon also stores Bot-authored labels, so use saved labels verbatim.
            const label = definition && !savedFields.has(field.name) ? translate(locale, definition.labelKey) : field.label;
            const fieldPath = `fields.${field.name}.value`;
            const feedback = problemFor(fieldPath);
            return <VaultFieldInput key={field.name} field={field} label={label} disabled={disabled}
              required={!credential && !!definition?.required} retry={!saving && replacements.has(field.name)}
              discardReplacement={discardReplacement} problem={feedback} />;
          })}
          <Field data-invalid={customNameProblem.control["aria-invalid"]}>
            <FieldLabel htmlFor={`${id}-field-name`}>{translate(locale, "settings.vault.newFieldName")}</FieldLabel>
            <Input id={`${id}-field-name`} value={fieldName} onInput={event => {
              setFieldName(event.currentTarget.value);
              setNewFieldProblem(undefined);
            }}
              onKeyDown={event => { if (event.key === "Enter") { event.preventDefault(); addField(); } }}
              placeholder={translate(locale, "settings.vault.fieldNameExample")} disabled={disabled} autoCapitalize="none" spellCheck={false}
              {...customNameProblem.control} />
            <FieldDescription id={`${id}-field-help`}>{translate(locale, "settings.vault.fieldNameHelp")}</FieldDescription>
            {customNameProblem.error && <ProblemDisplay problem={customNameProblem.error} variant="field" id={customNameProblem.id} />}
            <Button type="button" variant="outline" size="sm" className="self-start" disabled={!fieldName || disabled} onClick={addField}>
              <PlusIcon data-icon="inline-start" /> {translate(locale, "settings.vault.addField")}
            </Button>
          </Field>
        </FieldGroup>
      </FieldSet>
      <DialogFooter>
        <Button type="button" variant="outline" disabled={disabled} onClick={close}>{translate(locale, "settings.common.cancel")}</Button>
        <Button type="submit" disabled={disabled}>
          {saving && <Spinner data-icon="inline-start" />} {translate(locale, "settings.vault.save")}
        </Button>
      </DialogFooter>
    </FieldGroup>
  </form>;
}

function VaultFieldInput({ field, label, required, disabled, retry, discardReplacement, problem }: {
  field: VaultField;
  label: string;
  required: boolean;
  disabled: boolean;
  retry: boolean;
  discardReplacement: (name: string) => void;
  problem: DisplayProblem | undefined;
}) {
  const { locale } = useDisplayLanguage();
  const id = useId();
  const input = useRef<HTMLInputElement>(null);
  const [clear, setClear] = useState(false);
  const saved = field.secret && field.hasValue;
  const discardLabel = translate(locale, saved ? "settings.vault.keepSavedValue" : "settings.vault.discardEntry");
  // A native password input keeps plaintext out of Base UI's field validation state.
  const FieldInput = field.secret ? "input" : Input;
  const feedback = problemField(problem, `fields.${field.name}.value`, id, retry ? `${id}-retry` : undefined);
  return <Field data-invalid={feedback.control["aria-invalid"]}>
    <div className="flex flex-wrap items-center gap-2">
      <FieldLabel htmlFor={id}>{label}</FieldLabel>
      {field.secret ? saved && <Badge variant="outline">{translate(locale, "settings.vault.savedValue")}</Badge>
        : <Badge variant="secondary">{translate(locale, "settings.vault.visibleToBot")}</Badge>}
    </div>
    <FieldInput ref={input} id={id} data-slot="input" className={field.secret ? inputClassName : undefined}
      name={`field:${field.name}`} type={field.secret ? "password" : "text"}
      autoComplete={field.secret ? "new-password" : "off"} defaultValue={field.secret ? undefined : field.value}
      placeholder={saved && !retry ? translate(locale, "settings.vault.keepValueHint") : undefined}
      disabled={disabled || clear} required={required || retry} {...feedback.control} />
    {feedback.error && <ProblemDisplay problem={feedback.error} variant="field" id={feedback.id} />}
    {retry && <>
      <FieldDescription id={`${id}-retry`}>{translate(locale, "settings.vault.reenterSecret")}</FieldDescription>
      <Button type="button" variant="outline" size="sm" className="self-start" disabled={disabled}
        aria-label={translate(locale, saved ? "settings.vault.keepNamedValue" : "settings.vault.discardNamedEntry", { field: label })}
        onClick={() => {
          if (input.current) {
            input.current.value = "";
            input.current.focus();
          }
          discardReplacement(field.name);
        }}>
        {discardLabel}
      </Button>
    </>}
    {saved && <Field orientation="horizontal">
      <Switch id={`${id}-clear`} name={`clear:${field.name}`} checked={clear} onCheckedChange={setClear} disabled={disabled || retry} />
      <FieldLabel htmlFor={`${id}-clear`}>{translate(locale, "settings.vault.clearSavedField", { field: label })}</FieldLabel>
    </Field>}
  </Field>;
}
