import { useMemo, useState, type ReactNode } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { CheckIcon, CircleAlertIcon, PlusIcon } from "@/components/icons";
import { Alert, AlertDescription } from "@/components/ui/alert";
import {
  AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription,
  AlertDialogFooter, AlertDialogHeader, AlertDialogTitle,
} from "@/components/ui/alert-dialog";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { DropdownMenu, DropdownMenuContent, DropdownMenuGroup, DropdownMenuItem, DropdownMenuTrigger } from "@/components/ui/dropdown-menu";
import { Empty, EmptyDescription, EmptyHeader } from "@/components/ui/empty";
import { Spinner } from "@/components/ui/spinner";
import { translate } from "../../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../../lib/i18n/displayLanguage.tsx";
import { agentDaemon, DaemonError, type Provider, type ProviderConfiguration } from "../../lib/agentDaemon.ts";
import type { ConnectionGeneration } from "../../lib/generated/bindings.ts";
import type { DisplayProblem } from "../../lib/i18n/problems/types.ts";
import { problemFromError } from "../../lib/problems.ts";
import { agentSettingsKey, useAgentSettings } from "../../lib/useAgentSettings.ts";
import { providerConfigurationsKey, useProviderWrites } from "../../lib/useProviderWrites.ts";
import { ProblemDisplay } from "../ProblemDisplay.tsx";
import { builtInProviders, ModelForm, ProviderForm } from "./ProviderForms.tsx";

const builtInProviderIds = Object.keys(builtInProviders) as Provider[];

type ProviderSuccess = "settings.provider.currentUpdated" | "settings.provider.daemonSettingsSaved" | "settings.provider.configurationSaved";
type Feedback = { status: "success"; messageKey: ProviderSuccess } | { status: "error"; problem: DisplayProblem; retry: () => void };
type ProviderUpdate = (confirmed: boolean) => Promise<void>;
type ProviderEditor = { kind: "built-in"; provider: Provider } | { kind: "custom"; configuration?: ProviderConfiguration };

export function ProviderSettings({ baseUrl, connectionGeneration }: { baseUrl: string; connectionGeneration: ConnectionGeneration }) {
  const { locale } = useDisplayLanguage();
  const queryClient = useQueryClient();
  const scope = useMemo(() => ({ expectedOrigin: baseUrl, connectionGeneration }), [baseUrl, connectionGeneration]);
  const settingsKey = agentSettingsKey(baseUrl, connectionGeneration);
  const providersKey = providerConfigurationsKey(scope);
  const writes = useProviderWrites(scope);
  const settingsQuery = useAgentSettings(baseUrl, connectionGeneration);
  const settings = settingsQuery.data;
  const providers = useQuery({
    queryKey: providersKey,
    queryFn: ({ signal }) => agentDaemon.providerConfigurations(signal, scope),
    enabled: settings !== undefined,
  });
  const [editor, setEditor] = useState<ProviderEditor>();
  const [feedback, setFeedback] = useState<Feedback>();
  const [busy, setBusy] = useState(false);
  const [pendingSwitch, setPendingSwitch] = useState<{ action: ProviderUpdate; messageKey: ProviderSuccess; problem: DisplayProblem }>();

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

  function clearError() {
    setFeedback(current => current?.status === "error" ? undefined : current);
  }

  function reloadProviders() {
    closeEditor();
    void queryClient.invalidateQueries({ queryKey: providersKey });
    void queryClient.invalidateQueries({ queryKey: settingsKey });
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
        setPendingSwitch({ action, messageKey, problem: error.problem });
      } else {
        setFeedback({
          status: "error",
          problem: problemFromError(error),
          retry: () => void update(action, messageKey, confirmed),
        });
      }
    } finally {
      setBusy(false);
    }
  }

  const renderActions = (submit: ReactNode) => <DialogFooter>
    <Button type="button" variant="outline" disabled={busy} onClick={closeEditor}>{translate(locale, "settings.common.cancel")}</Button>
    {submit}
  </DialogFooter>;

  const confirmation = pendingSwitch && <AlertDialog open onOpenChange={open => { if (!open) setPendingSwitch(undefined); }}>
    <AlertDialogContent>
      <AlertDialogHeader>
        <AlertDialogTitle>{translate(locale, "settings.provider.switchTitle")}</AlertDialogTitle>
        <AlertDialogDescription render={<div />}>
          <ProblemDisplay problem={pendingSwitch.problem} variant="inline" />
        </AlertDialogDescription>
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

  const errorField = feedback?.status === "error" ? feedback.problem.field : undefined;
  const inlineError = feedback?.status === "error" && editor && errorField &&
    (editor.kind === "built-in" ? ["model", "apiKey"] : ["name", "baseUrl", "model", "apiKey"]).includes(errorField)
    ? feedback.problem : undefined;
  const notice = feedback?.status === "success"
    ? <Alert role="status"><CheckIcon /><AlertDescription>{translate(locale, feedback.messageKey)}</AlertDescription></Alert>
    : feedback && !inlineError && <ProblemDisplay problem={feedback.problem} actions={{ retry: feedback.retry, reload: reloadProviders }} busy={busy} />;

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
    {settingsQuery.isError && <ProblemDisplay
      problem={problemFromError(settingsQuery.error)}
      actions={{ retry: () => void settingsQuery.refetch() }} busy={settingsQuery.isFetching} />}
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
              onClick={() => void update(confirmed => writes.activate(configuration.id, confirmed), "settings.provider.currentUpdated")}>
              {translate(locale, "settings.provider.setCurrent")}
            </Button>}
          </ProviderRow>;
        })}
      </ul> : providers.isSuccess && <Empty className="rounded-xl border p-4">
        <EmptyHeader><EmptyDescription>{translate(locale, "settings.provider.empty")}</EmptyDescription></EmptyHeader>
      </Empty>}
      {providers.isPending && <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground"><Spinner /> {translate(locale, "settings.provider.loadingConfigurations")}</p>}
      {providers.isError && <ProblemDisplay
        problem={problemFromError(providers.error)}
        actions={{ retry: () => void providers.refetch() }} busy={providers.isFetching} />}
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
            keyStored={settings.storedCredentials[editor.provider]} disabled={disabled} saving={busy} renderActions={renderActions}
            problem={inlineError} clearError={clearError}
            save={(model, apiKey) => void update(confirmed => writes.saveBuiltIn(editor.provider, model, apiKey, confirmed),
              "settings.provider.daemonSettingsSaved")} /> : writable ? <ProviderForm
            configuration={editor.configuration} scope={scope} disabled={disabled} saving={busy} renderActions={renderActions}
            problem={inlineError} clearError={clearError} reloadProviders={reloadProviders}
            save={(connection, name, model) => void update(confirmed => writes.saveCustom({ ...connection, name, model }, editor.configuration, confirmed),
              "settings.provider.configurationSaved")} /> : editor.configuration && <dl className="grid grid-cols-[max-content_minmax(0,1fr)] gap-x-4 gap-y-2">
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
