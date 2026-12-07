import { useState, type ReactNode } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { CheckIcon, CircleAlertIcon, KeyRoundIcon, PlusIcon, RefreshCwIcon, SaveIcon } from "@/components/icons";
import { Alert, AlertDescription } from "@/components/ui/alert";
import {
  AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription,
  AlertDialogFooter, AlertDialogHeader, AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Combobox, ComboboxContent, ComboboxEmpty, ComboboxInput, ComboboxItem, ComboboxList } from "@/components/ui/combobox";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { DropdownMenu, DropdownMenuContent, DropdownMenuGroup, DropdownMenuItem, DropdownMenuTrigger } from "@/components/ui/dropdown-menu";
import { Empty, EmptyDescription, EmptyHeader } from "@/components/ui/empty";
import { Field, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Spinner } from "@/components/ui/spinner";
import { translate } from "../../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../../lib/i18n/displayLanguage.tsx";
import { useProviderModelDiscovery, type ProviderConnectionDraft } from "../../lib/providerDiscovery.ts";
import {
  agentDaemon, DaemonError, type Provider, type ProviderConfiguration, type ProviderConfigurations, type ProviderConnection,
} from "../../lib/agentDaemon.ts";

const builtInProviders = { openai: "OpenAI", anthropic: "Anthropic" } satisfies Record<Provider, string>;
const builtInProviderIds = Object.keys(builtInProviders) as Provider[];

type ProviderSuccess = "settings.provider.currentUpdated" | "settings.provider.daemonSettingsSaved" | "settings.provider.configurationSaved";
type Feedback = { status: "success"; messageKey: ProviderSuccess } | { status: "error"; message: string };
type ProviderUpdate = (confirmed: boolean) => Promise<void>;
type ProviderEditor = { kind: "built-in"; provider: Provider } | { kind: "custom"; configuration?: ProviderConfiguration };

export function ProviderSettings({ baseUrl }: { baseUrl: string }) {
  const { locale } = useDisplayLanguage();
  const queryClient = useQueryClient();
  const settingsKey = ["agent-settings", baseUrl];
  const providersKey = ["provider-configurations", baseUrl];
  const settingsQuery = useQuery({ queryKey: settingsKey, queryFn: agentDaemon.settings });
  const settings = settingsQuery.data;
  const providers = useQuery({
    queryKey: providersKey,
    queryFn: ({ signal }) => agentDaemon.providerConfigurations(signal),
    enabled: settings !== undefined,
  });
  const [editor, setEditor] = useState<ProviderEditor>();
  const [feedback, setFeedback] = useState<Feedback>();
  const [busy, setBusy] = useState(false);
  const [pendingSwitch, setPendingSwitch] = useState<{ action: ProviderUpdate; messageKey: ProviderSuccess }>();

  const active = settings?.active;
  const configurations = providers.data?.configurations ?? [];
  const currentCustomId = providers.data?.currentId;
  const showCurrentCustomSummary = active?.provider === "custom" && !configurations.some(config => config.id === currentCustomId);
  const configuredBuiltIns = builtInProviderIds.filter(provider => active?.provider === provider || settings?.storedCredentials[provider]);
  const addableBuiltIns = builtInProviderIds.filter(provider => !configuredBuiltIns.includes(provider));
  const hasProviders = configuredBuiltIns.length > 0 || configurations.length > 0 || showCurrentCustomSummary;
  const canAddCustom = !!providers.data;
  const writable = settings?.writable ?? false;
  const disabled = !writable || busy;

  function openEditor(next: ProviderEditor) {
    setFeedback(undefined);
    setEditor(next);
  }

  function closeEditor() {
    if (busy) return;
    setFeedback(undefined);
    setEditor(undefined);
  }

  async function applyConfigurations(saved: ProviderConfigurations) {
    await queryClient.cancelQueries({ queryKey: providersKey });
    queryClient.setQueryData(providersKey, saved);
    await queryClient.invalidateQueries({ queryKey: settingsKey });
  }

  async function update(action: ProviderUpdate, messageKey: ProviderSuccess, confirmed = false) {
    if (disabled) return;
    setBusy(true);
    setFeedback(undefined);
    try {
      await action(confirmed);
      setEditor(undefined);
      setFeedback({ status: "success", messageKey });
    } catch (error) {
      if (!confirmed && error instanceof DaemonError && error.code === "provider_switch_confirmation_required") {
        setPendingSwitch({ action, messageKey });
      } else if (error instanceof DaemonError && error.status === 409) {
        await Promise.all([
          queryClient.invalidateQueries({ queryKey: providersKey }),
          queryClient.invalidateQueries({ queryKey: settingsKey }),
        ]);
        setFeedback({ status: "error", message: "This configuration changed. Cancel and reopen the editor to load the latest version." });
      } else {
        setFeedback({ status: "error", message: error instanceof DaemonError ? error.message : "Could not update the Provider Configuration." });
      }
    } finally {
      setBusy(false);
    }
  }

  const confirmation = pendingSwitch && <AlertDialog open onOpenChange={open => { if (!open) setPendingSwitch(undefined); }}>
    <AlertDialogContent>
      <AlertDialogHeader>
        <AlertDialogTitle>{translate(locale, "settings.provider.switchTitle")}</AlertDialogTitle>
        <AlertDialogDescription>{translate(locale, "settings.provider.switchWarning")}</AlertDialogDescription>
      </AlertDialogHeader>
      <AlertDialogFooter>
        <AlertDialogCancel>{translate(locale, "settings.common.cancel")}</AlertDialogCancel>
        <AlertDialogAction onClick={() => {
          setPendingSwitch(undefined);
          void update(pendingSwitch.action, pendingSwitch.messageKey, true);
        }}>{translate(locale, "settings.provider.switch")}</AlertDialogAction>
      </AlertDialogFooter>
    </AlertDialogContent>
  </AlertDialog>;

  const notice = feedback && <Alert variant={feedback.status === "error" ? "destructive" : "default"} role={feedback.status === "error" ? "alert" : "status"}>
    {feedback.status === "error" ? <CircleAlertIcon /> : <CheckIcon />}
    <AlertDescription>{feedback.status === "error" ? feedback.message : translate(locale, feedback.messageKey)}</AlertDescription>
  </Alert>;

  return <section aria-labelledby="settings-providers" className="flex flex-col gap-3">
    <div className="flex flex-wrap items-center justify-between gap-2">
      <h2 id="settings-providers" tabIndex={-1} className="text-lg font-semibold tracking-tight">{translate(locale, "settings.provider.configurations")}</h2>
      {writable && (canAddCustom || addableBuiltIns.length > 0) && <DropdownMenu>
        <DropdownMenuTrigger disabled={busy} render={<Button variant="outline" size="icon-sm"
          aria-label={translate(locale, "settings.provider.add")} title={translate(locale, "settings.provider.add")} />}>
          <PlusIcon />
        </DropdownMenuTrigger>
        <DropdownMenuContent align="end" className="min-w-44">
          <DropdownMenuGroup>
            {addableBuiltIns.map(provider => <DropdownMenuItem key={provider} onClick={() => openEditor({ kind: "built-in", provider })}>
              {builtInProviders[provider]}
            </DropdownMenuItem>)}
            {canAddCustom && <DropdownMenuItem onClick={() => openEditor({ kind: "custom" })}>{translate(locale, "settings.provider.custom")}</DropdownMenuItem>}
          </DropdownMenuGroup>
        </DropdownMenuContent>
      </DropdownMenu>}
    </div>
    {settingsQuery.isPending && <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground"><Spinner /> {translate(locale, "settings.provider.loadingSettings")}</p>}
    {settingsQuery.isError && <>
      <Alert variant="destructive" role="alert"><CircleAlertIcon /><AlertDescription>Could not read daemon Settings.</AlertDescription></Alert>
      <Button variant="outline" className="self-start" disabled={settingsQuery.isFetching} onClick={() => void settingsQuery.refetch()}>
        <RefreshCwIcon data-icon="inline-start" /> {translate(locale, "settings.common.tryAgain")}
      </Button>
    </>}
    {settings && <>
      {!writable && <Alert><CircleAlertIcon /><AlertDescription>{translate(locale, "settings.provider.readOnly")}</AlertDescription></Alert>}
      {!editor && notice}
      {hasProviders ? <ul role="list" className="divide-y divide-border rounded-xl border">
        {configuredBuiltIns.map(provider => {
          const name = builtInProviders[provider];
          const current = !currentCustomId && active?.provider === provider;
          return <ProviderRow key={provider} name={name} model={current ? active.model : undefined} current={current}>
            {writable && <Button variant="ghost" size="sm" disabled={busy}
              aria-label={translate(locale, current ? "settings.common.editNamed" : "settings.provider.configureNamed", { name })}
              onClick={() => openEditor({ kind: "built-in", provider })}>
              {translate(locale, current ? "settings.common.edit" : "settings.provider.configure")}
            </Button>}
          </ProviderRow>;
        })}
        {showCurrentCustomSummary && <ProviderRow name={active.name ?? translate(locale, "settings.provider.customSummary")} model={active.model} current />}
        {configurations.map(configuration => {
          const { name } = configuration;
          const current = configuration.id === currentCustomId;
          return <ProviderRow key={configuration.id} name={name} model={configuration.model} current={current}>
            <Button variant="ghost" size="sm" disabled={busy}
              aria-label={translate(locale, writable ? "settings.common.editNamed" : "settings.provider.detailsFor", { name })}
              onClick={() => openEditor({ kind: "custom", configuration })}>
              {translate(locale, writable ? "settings.common.edit" : "settings.provider.details")}
            </Button>
            {!current && writable && <Button variant="outline" size="sm" disabled={busy}
              aria-label={translate(locale, "settings.provider.setCurrentNamed", { name })}
              onClick={() => void update(async confirmed => {
                await applyConfigurations(await agentDaemon.activateProviderConfiguration(configuration.id, confirmed));
              }, "settings.provider.currentUpdated")}>
              {translate(locale, "settings.provider.setCurrent")}
            </Button>}
          </ProviderRow>;
        })}
      </ul> : providers.isSuccess && <Empty className="rounded-xl border p-4">
        <EmptyHeader><EmptyDescription>{translate(locale, "settings.provider.empty")}</EmptyDescription></EmptyHeader>
      </Empty>}
      {providers.isPending && <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground"><Spinner /> {translate(locale, "settings.provider.loadingConfigurations")}</p>}
      {providers.isError && <>
        <Alert variant="destructive" role="alert"><CircleAlertIcon /><AlertDescription>{providers.error instanceof DaemonError && providers.error.status === 404
          ? "Update the Agent Daemon to use custom providers."
          : "Could not load saved Provider Configurations."}</AlertDescription></Alert>
        <Button variant="outline" className="self-start" disabled={providers.isFetching} onClick={() => void providers.refetch()}>
          <RefreshCwIcon data-icon="inline-start" /> {translate(locale, "settings.provider.retryLoading")}
        </Button>
      </>}
      {editor && <Dialog open onOpenChange={open => { if (!open) closeEditor(); }}>
        <DialogContent className="max-h-[calc(100dvh-2rem)] overflow-y-auto sm:max-w-lg" showCloseButton={!busy}
          closeLabel={translate(locale, "settings.common.close")}>
          <DialogHeader className="pr-7">
            <DialogTitle className="wrap-anywhere">{editor.kind === "built-in" ? builtInProviders[editor.provider]
              : editor.configuration?.name ?? translate(locale, "settings.provider.addCustom")}</DialogTitle>
            {editor.kind === "built-in" && active?.provider !== editor.provider && <DialogDescription>
              {translate(locale, "settings.provider.makeCurrentHelp")}
            </DialogDescription>}
          </DialogHeader>
          {notice}
          {editor.kind === "built-in" ? <ModelForm
            modelId={active?.provider === editor.provider ? active.model : ""}
            keyStored={settings.storedCredentials[editor.provider]} disabled={disabled} saving={busy} close={closeEditor}
            save={(model, apiKey) => void update(async confirmed => {
              const saved = await agentDaemon.saveSettings({ provider: editor.provider, model, ...(apiKey ? { apiKey } : {}) }, confirmed);
              await Promise.all([
                queryClient.cancelQueries({ queryKey: settingsKey }),
                queryClient.cancelQueries({ queryKey: providersKey }),
              ]);
              queryClient.setQueryData(settingsKey, saved);
              queryClient.setQueryData<ProviderConfigurations>(providersKey, previous => previous && { ...previous, currentId: null });
              void queryClient.invalidateQueries({ queryKey: providersKey });
            }, "settings.provider.daemonSettingsSaved")} /> : writable ? <ProviderForm
            configuration={editor.configuration} disabled={disabled} saving={busy} close={closeEditor}
            save={(connection, name, model) => void update(async confirmed => {
              const saved = await agentDaemon.saveProviderConfiguration({ ...connection, name, model }, editor.configuration, confirmed);
              await applyConfigurations(saved);
            }, "settings.provider.configurationSaved")} /> : editor.configuration && <dl className="grid grid-cols-[max-content_minmax(0,1fr)] gap-x-4 gap-y-2">
              <dt className="text-muted-foreground">{translate(locale, "settings.provider.baseUrl")}</dt><dd className="wrap-anywhere">{editor.configuration.baseUrl}</dd>
              <dt className="text-muted-foreground">{translate(locale, "settings.provider.apiKey")}</dt>
              <dd>{translate(locale, editor.configuration.hasApiKey ? "settings.provider.configured" : "settings.provider.none")}</dd>
            </dl>}
          {confirmation}
        </DialogContent>
      </Dialog>}
      {!editor && confirmation}
    </>}
  </section>;
}

function ProviderRow({ name, model, current, children }: { name: string; model: string | undefined; current: boolean; children?: ReactNode }) {
  const { locale } = useDisplayLanguage();
  return <li className="flex min-h-14 flex-wrap items-center justify-between gap-x-4 gap-y-2 px-3 py-2.5 text-sm sm:px-4">
    <div className="min-w-0 flex-[1_1_10rem]">
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <span className="min-w-0 font-medium wrap-anywhere">{name}</span>
        {current && <Badge variant="secondary">{translate(locale, "settings.provider.current")}</Badge>}
      </div>
      {model && <p className="text-xs text-muted-foreground wrap-anywhere">{model}</p>}
    </div>
    {children && <div className="flex flex-wrap items-center gap-1">{children}</div>}
  </li>;
}

function ModelForm({ modelId, keyStored, disabled, saving, close, save }: {
  modelId: string;
  keyStored: boolean;
  disabled: boolean;
  saving: boolean;
  close: () => void;
  save: (model: string, apiKey: string) => void;
}) {
  const { locale } = useDisplayLanguage();
  const [model, setModel] = useState(modelId);
  const [apiKey, setApiKey] = useState("");
  const canSave = !disabled && !!model.trim() && (keyStored || !!apiKey);

  return <form onSubmit={event => {
    event.preventDefault();
    if (canSave) save(model.trim(), apiKey);
  }}>
    <FieldGroup className="gap-4">
      <Field data-disabled={disabled}>
        <FieldLabel htmlFor="builtin-model">{translate(locale, "settings.provider.modelId")}</FieldLabel>
        <Input id="builtin-model" value={model} onChange={event => setModel(event.target.value)} required disabled={disabled} />
      </Field>
      <Field data-disabled={disabled}>
        <FieldLabel htmlFor="builtin-key">{translate(locale, keyStored ? "settings.provider.replacementKey" : "settings.provider.apiKey")}</FieldLabel>
        <Input id="builtin-key" type="password" autoComplete="new-password" aria-describedby="builtin-key-help"
          value={apiKey} onChange={event => setApiKey(event.target.value)} required={!keyStored} disabled={disabled} />
        <FieldDescription id="builtin-key-help">
          {translate(locale, keyStored ? "settings.provider.keepStoredKey" : "settings.provider.daemonStoresKey")}
        </FieldDescription>
      </Field>
      <DialogFooter>
        <Button variant="outline" disabled={saving} onClick={close}>{translate(locale, "settings.common.cancel")}</Button>
        <Button type="submit" disabled={!canSave}>
          {saving ? <Spinner data-icon="inline-start" /> : <SaveIcon data-icon="inline-start" />} {translate(locale, "settings.provider.saveDaemonSettings")}
        </Button>
      </DialogFooter>
    </FieldGroup>
  </form>;
}

function ProviderForm({ configuration, disabled, saving, close, save }: {
  configuration: ProviderConfiguration | undefined;
  disabled: boolean;
  saving: boolean;
  close: () => void;
  save: (connection: ProviderConnection, name: string, model: string) => void;
}) {
  const { locale } = useDisplayLanguage();
  const [name, setName] = useState(configuration?.name ?? "");
  const [connection, setConnection] = useState<ProviderConnectionDraft>({ baseUrl: configuration?.baseUrl ?? "", apiKey: "" });
  const [model, setModel] = useState<string | null>(configuration?.model ?? null);
  const { apiKey, omitStoredKey } = connection;
  const { baseUrl, authentication, keyStored, ready, result, models, error, loading } = useProviderModelDiscovery(connection, configuration);
  const modelSelected = model !== null && models.includes(model);
  const canSave = !disabled && ready && Boolean(name.trim()) && modelSelected;

  function changeConnection(next: ProviderConnectionDraft) {
    setConnection(next);
    setModel(null);
  }

  return <form onSubmit={event => {
    event.preventDefault();
    if (canSave && baseUrl !== undefined && model !== null) {
      save({ baseUrl, authentication, ...(apiKey ? { apiKey } : {}) }, name.trim(), model);
    }
  }}>
    <FieldGroup className="gap-4">
      <Field data-disabled={disabled}>
        <FieldLabel htmlFor="custom-name">{translate(locale, "settings.provider.name")}</FieldLabel>
        <Input id="custom-name" value={name} onChange={event => setName(event.target.value)} required disabled={disabled} />
      </Field>
      <Field data-disabled={disabled}>
        <FieldLabel htmlFor="custom-base-url">{translate(locale, "settings.provider.baseUrl")}</FieldLabel>
        <Input id="custom-base-url" value={connection.baseUrl} required disabled={disabled} aria-describedby="custom-base-url-help"
          placeholder="https://example.com/v1" onChange={event => changeConnection({ baseUrl: event.target.value, apiKey: "" })} />
        <FieldDescription id="custom-base-url-help">{translate(locale, "settings.provider.baseUrlHelp")}</FieldDescription>
      </Field>
      <Field data-disabled={disabled}>
        <FieldLabel htmlFor="custom-key">{translate(locale, "settings.provider.apiKey")}</FieldLabel>
        <Input id="custom-key" type="password" autoComplete="new-password" disabled={disabled} aria-describedby="custom-key-help"
          value={apiKey} onChange={event => changeConnection({ ...connection, apiKey: event.target.value })} />
        <FieldDescription id="custom-key-help">
          {translate(locale, keyStored && !omitStoredKey ? "settings.provider.keepSavedKey" : "settings.provider.anonymousAccess")}
        </FieldDescription>
        {keyStored && !apiKey && <Button variant="outline" size="sm" className="self-start" disabled={disabled}
          onClick={() => changeConnection({ ...connection, omitStoredKey: !omitStoredKey })}>
          <KeyRoundIcon data-icon="inline-start" /> {translate(locale, omitStoredKey ? "settings.provider.useSavedKey" : "settings.provider.removeSavedKey")}
        </Button>}
      </Field>
      <Field data-disabled={disabled || models.length === 0}>
        <FieldLabel htmlFor="custom-model">{translate(locale, "settings.provider.model")}</FieldLabel>
        <Combobox items={models} value={modelSelected ? model : null} onValueChange={setModel} disabled={disabled || models.length === 0}>
          <ComboboxInput id="custom-model" placeholder={translate(locale, "settings.provider.searchModels")}
            showClear clearLabel={translate(locale, "settings.provider.clearModel")} disabled={disabled || models.length === 0} />
          <ComboboxContent>
            <ComboboxEmpty>{translate(locale, "settings.provider.noMatchingModels")}</ComboboxEmpty>
            <ComboboxList>
              {(model: string) => <ComboboxItem key={model} value={model}>{model}</ComboboxItem>}
            </ComboboxList>
          </ComboboxContent>
        </Combobox>
        {loading && <FieldDescription role="status" className="flex items-center gap-2"><Spinner /> {translate(locale, "settings.provider.loadingModels")}</FieldDescription>}
        {result && "models" in result && models.length === 0 && <FieldDescription role="status">{translate(locale, "settings.provider.noReturnedModels")}</FieldDescription>}
        <Button variant="outline" size="sm" className="self-start" disabled={disabled || !ready || loading} onClick={() => setConnection(previous => ({ ...previous }))}>
          <RefreshCwIcon data-icon="inline-start" /> {translate(locale, "settings.provider.refreshModels")}
        </Button>
      </Field>
      {error && <Alert variant="destructive" role="alert"><CircleAlertIcon /><AlertDescription>{error}</AlertDescription></Alert>}
      <DialogFooter>
        <Button variant="outline" disabled={saving} onClick={close}>{translate(locale, "settings.common.cancel")}</Button>
        <Button type="submit" disabled={!canSave}>
          {saving ? <Spinner data-icon="inline-start" /> : <SaveIcon data-icon="inline-start" />} {translate(locale, "settings.provider.saveConfiguration")}
        </Button>
      </DialogFooter>
    </FieldGroup>
  </form>;
}
