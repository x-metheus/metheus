import { useState, type ReactNode } from "react";
import { CircleAlertIcon } from "@/components/icons";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import { Spinner } from "@/components/ui/spinner";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { DaemonError, type AgentSettings } from "../lib/agentDaemon.ts";
import { skipProviderStep } from "../lib/appUiStore.ts";
import type { ConnectionScope } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../lib/i18n/problems/types.ts";
import { problemControls, problemFromError } from "../lib/problems.ts";
import type { useAgentSettings } from "../lib/useAgentSettings.ts";
import { useProviderWrites } from "../lib/useProviderWrites.ts";
import { OnboardingShell } from "./OnboardingShell.tsx";
import { ProblemDisplay } from "./ProblemDisplay.tsx";
import { builtInProviders, ModelForm, ProviderForm } from "./settings/ProviderForms.tsx";

export function ProviderOnboarding({ phase, scope, local, settings, disconnect, children }: {
  phase: "settings-loading" | "settings-error" | "provider-setup";
  scope: ConnectionScope;
  local: boolean;
  settings: ReturnType<typeof useAgentSettings>;
  disconnect: ReactNode;
  children: ReactNode;
}) {
  const { locale } = useDisplayLanguage();
  const data = settings.data;
  const recheck = () => void settings.refetch();
  const continueToWorkspace = () => skipProviderStep(scope.connectionGeneration);
  const retry = <Button type="button" onClick={recheck} disabled={settings.isFetching}>{problemControls[locale].retry}</Button>;

  return <OnboardingShell step={2} title={translate(locale, "onboarding.provider.title")}>
    {children}
    {settings.isError && <ProblemDisplay problem={problemFromError(settings.error)} />}
    {phase !== "provider-setup" ? <>
      {phase === "settings-loading" && <p role="status" className="flex items-center gap-2 text-sm text-muted-foreground">
        <Spinner aria-hidden="true" /> {translate(locale, "settings.provider.loadingSettings")}
      </p>}
      <div className="flex flex-wrap justify-end gap-2">
        {disconnect}
        {phase === "settings-error" && retry}
      </div>
    </> : data && (data.writable ? <>
      {settings.isRefetchError && <div className="self-start">{retry}</div>}
      <p className="text-sm text-muted-foreground">
        {translate(locale, local ? "onboarding.provider.localHint" : "onboarding.provider.remoteHint")}
      </p>
      <InlineProviderEditor scope={scope} local={local} settings={data} recheck={recheck} skip={continueToWorkspace} />
    </> : <>
      <Alert>
        <CircleAlertIcon />
        <AlertDescription>{translate(locale, "providerGuard.readOnly")}</AlertDescription>
      </Alert>
      <div className="flex flex-wrap justify-end gap-2">
        <Button type="button" variant="outline" onClick={recheck} disabled={settings.isFetching}>
          {settings.isFetching && <Spinner data-icon="inline-start" />}
          {translate(locale, "onboarding.provider.recheck")}
        </Button>
        <Button type="button" onClick={continueToWorkspace}>{translate(locale, "onboarding.provider.continue")}</Button>
      </div>
    </>)}
  </OnboardingShell>;
}

const providerChoices = ["openai", "anthropic", "custom"] as const;
type ProviderChoice = (typeof providerChoices)[number];
type Save = (confirmed: boolean) => Promise<void>;

function InlineProviderEditor({ scope, local, settings, recheck, skip }: {
  scope: ConnectionScope;
  local: boolean;
  settings: AgentSettings;
  recheck: () => void;
  skip: () => void;
}) {
  const { locale } = useDisplayLanguage();
  const writes = useProviderWrites(scope);
  const [provider, setProvider] = useState<ProviderChoice>("openai");
  const [saving, setSaving] = useState(false);
  const [feedback, setFeedback] = useState<{ problem: DisplayProblem; retry: () => void; confirm?: () => void }>();
  const clearError = () => setFeedback(undefined);

  async function save(action: Save, confirmed = false) {
    if (saving) return;
    setSaving(true);
    clearError();
    try {
      await action(confirmed);
    } catch (error) {
      const needsConfirmation = !confirmed && error instanceof DaemonError && error.code === "provider_switch_confirmation_required";
      setFeedback({ problem: problemFromError(error), retry: () => void save(action, confirmed),
        ...(needsConfirmation && { confirm: () => void save(action, true) }) });
    } finally {
      setSaving(false);
    }
  }

  const renderActions = (submit: ReactNode) => <div className="flex flex-wrap justify-end gap-2">
    <Button type="button" variant="ghost" disabled={saving} onClick={skip}>{translate(locale, "onboarding.provider.skip")}</Button>
    {submit}
  </div>;
  const fields = provider === "custom" ? ["name", "baseUrl", "apiKey", "model"] : ["apiKey", "model"];
  const inlineProblem = feedback?.problem.field && fields.includes(feedback.problem.field) ? feedback.problem : undefined;
  const formProps = { disabled: saving || Boolean(feedback?.confirm), saving, problem: inlineProblem, clearError, renderActions };

  return <Tabs value={provider} onValueChange={value => {
    const choice = providerChoices.find(choice => choice === value);
    if (!choice) return;
    setProvider(choice);
    clearError();
  }} className="gap-4">
    <TabsList className="w-full" aria-label={translate(locale, "onboarding.provider.choose")}>
      {providerChoices.map(choice => <TabsTrigger key={choice} value={choice} disabled={saving}>
        {choice === "custom" ? translate(locale, "settings.provider.custom") : builtInProviders[choice]}
      </TabsTrigger>)}
    </TabsList>
    {feedback && !inlineProblem && <div className="flex flex-col gap-2">
      <ProblemDisplay problem={feedback.problem} actions={{ retry: feedback.retry, reload: recheck }} />
      {feedback.confirm && <div className="flex flex-wrap gap-2">
        <Button type="button" variant="outline" onClick={clearError}>{translate(locale, "settings.common.cancel")}</Button>
        <Button type="button" onClick={feedback.confirm}>{translate(locale, "settings.provider.switch")}</Button>
      </div>}
    </div>}
    {providerChoices.map(choice => <TabsContent key={choice} value={choice}>
      {choice === "custom" ? <ProviderForm {...formProps} scope={scope} reloadProviders={recheck}
        baseUrlHint={translate(locale, local ? "onboarding.provider.localBaseUrl" : "onboarding.provider.remoteBaseUrl")}
        save={(connection, name, model) => void save(confirmed => writes.saveCustom({ ...connection, name, model }, undefined, confirmed))} />
        : <ModelForm {...formProps} modelId="" keyStored={settings.storedCredentials[choice]}
          save={(model, apiKey) => void save(confirmed => writes.saveBuiltIn(choice, model, apiKey, confirmed))} />}
    </TabsContent>)}
  </Tabs>;
}
