import { useState, type ReactNode } from "react";
import { KeyRoundIcon, RefreshCwIcon, SaveIcon } from "@/components/icons";
import { Button } from "@/components/ui/button";
import { Combobox, ComboboxContent, ComboboxEmpty, ComboboxInput, ComboboxItem, ComboboxList } from "@/components/ui/combobox";
import { Field, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Spinner } from "@/components/ui/spinner";
import type { Provider, ProviderConfiguration, ProviderConnection } from "../../lib/agentDaemon.ts";
import type { ConnectionScope } from "../../lib/generated/bindings.ts";
import { translate } from "../../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../../lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../../lib/i18n/problems/types.ts";
import { problemField } from "../../lib/problems.ts";
import { useProviderModelDiscovery, type ProviderConnectionDraft } from "../../lib/providerDiscovery.ts";
import { ProblemDisplay } from "../ProblemDisplay.tsx";

export const builtInProviders = { openai: "OpenAI", anthropic: "Anthropic" } satisfies Record<Provider, string>;

function fieldFeedback(problem: DisplayProblem | undefined, field: string, inputId: string, descriptionId?: string) {
  const { error, id, control: input } = problemField(problem, field, inputId, descriptionId);
  return { error, id, input };
}

type FormProps = {
  problem: DisplayProblem | undefined;
  clearError: () => void;
  disabled: boolean;
  saving: boolean;
  renderActions: (submit: ReactNode) => ReactNode;
};

export function ModelForm({ modelId, keyStored, disabled, saving, renderActions, save, problem, clearError }: FormProps & {
  modelId: string;
  keyStored: boolean;
  save: (model: string, apiKey: string) => void;
}) {
  const { locale } = useDisplayLanguage();
  const [model, setModel] = useState(modelId);
  const [apiKey, setApiKey] = useState("");
  const canSave = !disabled && !!model.trim() && (keyStored || !!apiKey);
  const modelField = fieldFeedback(problem, "model", "builtin-model");
  const keyField = fieldFeedback(problem, "apiKey", "builtin-key", "builtin-key-help");

  return <form onSubmit={event => {
    event.preventDefault();
    if (canSave) save(model.trim(), apiKey);
  }}>
    <FieldGroup className="gap-4">
      <Field data-disabled={disabled} data-invalid={modelField.input["aria-invalid"]}>
        <FieldLabel htmlFor="builtin-model">{translate(locale, "settings.provider.modelId")}</FieldLabel>
        <Input id="builtin-model" value={model} {...modelField.input} onChange={event => {
          setModel(event.target.value);
          clearError();
        }} required disabled={disabled} />
        {modelField.error && <ProblemDisplay problem={modelField.error} id={modelField.id} variant="field" />}
      </Field>
      <Field data-disabled={disabled} data-invalid={keyField.input["aria-invalid"]}>
        <FieldLabel htmlFor="builtin-key">{translate(locale, keyStored ? "settings.provider.replacementKey" : "settings.provider.apiKey")}</FieldLabel>
        <Input id="builtin-key" type="password" autoComplete="new-password" {...keyField.input}
          value={apiKey} onChange={event => {
            setApiKey(event.target.value);
            clearError();
          }} required={!keyStored} disabled={disabled} />
        <FieldDescription id="builtin-key-help">
          {translate(locale, keyStored ? "settings.provider.keepStoredKey" : "settings.provider.daemonStoresKey")}
        </FieldDescription>
        {keyField.error && <ProblemDisplay problem={keyField.error} id={keyField.id} variant="field" />}
      </Field>
      {renderActions(<Button type="submit" disabled={!canSave}>
        {saving ? <Spinner data-icon="inline-start" /> : <SaveIcon data-icon="inline-start" />} {translate(locale, "settings.provider.saveDaemonSettings")}
      </Button>)}
    </FieldGroup>
  </form>;
}

export function ProviderForm({ configuration, scope, disabled, saving, renderActions, save, problem, clearError, reloadProviders, baseUrlHint }: FormProps & {
  configuration?: ProviderConfiguration | undefined;
  scope: ConnectionScope;
  save: (connection: ProviderConnection, name: string, model: string) => void;
  reloadProviders: () => void;
  baseUrlHint?: string;
}) {
  const { locale } = useDisplayLanguage();
  const [name, setName] = useState(configuration?.name ?? "");
  const [connection, setConnection] = useState<ProviderConnectionDraft>({ baseUrl: configuration?.baseUrl ?? "", apiKey: "" });
  const [model, setModel] = useState<string | null>(configuration?.model ?? null);
  const [baseUrlEdited, setBaseUrlEdited] = useState(false);
  const { apiKey, omitStoredKey } = connection;
  const { baseUrl, authentication, keyStored, ready, result, models, error, loading } = useProviderModelDiscovery(connection, configuration, { scope });
  const modelSelected = model !== null && models.includes(model);
  const canSave = !disabled && ready && Boolean(name.trim()) && modelSelected;
  const invalidUrl: DisplayProblem | undefined = baseUrlEdited && connection.baseUrl.trim() && !baseUrl
    ? { code: "provider_base_url_invalid", field: "baseUrl" } : undefined;
  const nameField = fieldFeedback(problem, "name", "custom-name");
  const baseUrlField = fieldFeedback(problem ?? invalidUrl ?? error, "baseUrl", "custom-base-url", "custom-base-url-help");
  const keyField = fieldFeedback(problem ?? error, "apiKey", "custom-key", "custom-key-help");
  const modelField = fieldFeedback(problem, "model", "custom-model");
  const discoveryNotice = !problem && error && !baseUrlField.error && !keyField.error ? error : undefined;

  function changeConnection(next: ProviderConnectionDraft) {
    setConnection(next);
    setModel(null);
    clearError();
  }

  function refreshModels() {
    setConnection(previous => ({ ...previous }));
    clearError();
  }

  return <form onSubmit={event => {
    event.preventDefault();
    if (canSave && baseUrl !== undefined && model !== null) {
      save({ baseUrl, authentication, ...(apiKey ? { apiKey } : {}) }, name.trim(), model);
    }
  }}>
    <FieldGroup className="gap-4">
      <Field data-disabled={disabled} data-invalid={nameField.input["aria-invalid"]}>
        <FieldLabel htmlFor="custom-name">{translate(locale, "settings.provider.name")}</FieldLabel>
        <Input id="custom-name" value={name} {...nameField.input} onChange={event => {
          setName(event.target.value);
          clearError();
        }} required disabled={disabled} />
        {nameField.error && <ProblemDisplay problem={nameField.error} id={nameField.id} variant="field" />}
      </Field>
      <Field data-disabled={disabled} data-invalid={baseUrlField.input["aria-invalid"]}>
        <FieldLabel htmlFor="custom-base-url">{translate(locale, "settings.provider.baseUrl")}</FieldLabel>
        <Input id="custom-base-url" value={connection.baseUrl} required disabled={disabled} {...baseUrlField.input}
          placeholder="https://example.com/v1" onBlur={() => setBaseUrlEdited(true)}
          onChange={event => changeConnection({ baseUrl: event.target.value, apiKey: "" })} />
        <FieldDescription id="custom-base-url-help">
          {translate(locale, "settings.provider.baseUrlHelp")}{baseUrlHint && ` ${baseUrlHint}`}
        </FieldDescription>
        {baseUrlField.error && <ProblemDisplay problem={baseUrlField.error} id={baseUrlField.id} variant="field" />}
      </Field>
      <Field data-disabled={disabled} data-invalid={keyField.input["aria-invalid"]}>
        <FieldLabel htmlFor="custom-key">{translate(locale, "settings.provider.apiKey")}</FieldLabel>
        <Input id="custom-key" type="password" autoComplete="new-password" disabled={disabled} {...keyField.input}
          value={apiKey} onChange={event => changeConnection({ ...connection, apiKey: event.target.value })} />
        <FieldDescription id="custom-key-help">
          {translate(locale, keyStored && !omitStoredKey ? "settings.provider.keepSavedKey" : "settings.provider.anonymousAccess")}
        </FieldDescription>
        {keyField.error && <ProblemDisplay problem={keyField.error} id={keyField.id} variant="field" />}
        {keyStored && !apiKey && <Button variant="outline" size="sm" className="self-start" disabled={disabled}
          onClick={() => changeConnection({ ...connection, omitStoredKey: !omitStoredKey })}>
          <KeyRoundIcon data-icon="inline-start" /> {translate(locale, omitStoredKey ? "settings.provider.useSavedKey" : "settings.provider.removeSavedKey")}
        </Button>}
      </Field>
      <Field data-disabled={disabled || models.length === 0} data-invalid={modelField.input["aria-invalid"]}>
        <FieldLabel htmlFor="custom-model">{translate(locale, "settings.provider.model")}</FieldLabel>
        <Combobox items={models} value={modelSelected ? model : null} onValueChange={value => {
          setModel(value);
          clearError();
        }} disabled={disabled || models.length === 0}>
          <ComboboxInput id="custom-model" placeholder={translate(locale, "settings.provider.searchModels")}
            showClear clearLabel={translate(locale, "settings.provider.clearModel")} disabled={disabled || models.length === 0} {...modelField.input} />
          <ComboboxContent>
            <ComboboxEmpty>{translate(locale, "settings.provider.noMatchingModels")}</ComboboxEmpty>
            <ComboboxList>
              {(model: string) => <ComboboxItem key={model} value={model}>{model}</ComboboxItem>}
            </ComboboxList>
          </ComboboxContent>
        </Combobox>
        {loading && <FieldDescription role="status" className="flex items-center gap-2"><Spinner /> {translate(locale, "settings.provider.loadingModels")}</FieldDescription>}
        {result && "models" in result && models.length === 0 && <FieldDescription role="status">{translate(locale, "settings.provider.noReturnedModels")}</FieldDescription>}
        {modelField.error && <ProblemDisplay problem={modelField.error} id={modelField.id} variant="field"
          actions={{ reload: () => changeConnection({ ...connection }) }} busy={disabled || loading} />}
        <Button variant="outline" size="sm" className="self-start" disabled={disabled || !ready || loading} onClick={refreshModels}>
          <RefreshCwIcon data-icon="inline-start" /> {translate(locale, "settings.provider.refreshModels")}
        </Button>
      </Field>
      {discoveryNotice && <ProblemDisplay problem={discoveryNotice}
        actions={{ retry: refreshModels, reload: reloadProviders }} busy={disabled || loading} />}
      {renderActions(<Button type="submit" disabled={!canSave}>
        {saving ? <Spinner data-icon="inline-start" /> : <SaveIcon data-icon="inline-start" />} {translate(locale, "settings.provider.saveConfiguration")}
      </Button>)}
    </FieldGroup>
  </form>;
}
