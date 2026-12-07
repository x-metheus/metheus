import { useState } from "react";
import { MonitorIcon, MoonIcon, SunIcon } from "@/components/icons";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Field, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { isColorMode, useAppearance } from "../../lib/appearance.tsx";
import type { LocalLifecycleMode } from "../../lib/generated/bindings.ts";
import { translate } from "../../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../../lib/i18n/displayLanguage.tsx";
import { isLanguagePreference, languageNames } from "../../lib/i18n/locale.ts";
import type { LocalDaemonController } from "../../lib/localDaemon.ts";
import { shellNotice, type ShellNotice } from "../../lib/problems.ts";
import { ProblemDisplay } from "../ProblemDisplay.tsx";

const localModes = ["background", "app-bound", "manual"] as const satisfies readonly LocalLifecycleMode[];

export function GeneralSettings({ local }: { local: LocalDaemonController }) {
  const [modeError, setModeError] = useState<{ problem: ShellNotice; mode: LocalLifecycleMode }>();
  const [saving, setSaving] = useState(false);
  const { mode, setMode } = useAppearance();
  const { locale, preference, setPreference, systemFallsBackToEnglish } = useDisplayLanguage();
  const systemLabel = systemFallsBackToEnglish
    ? translate(locale, "general.systemFallback", { language: languageNames.en })
    : translate(locale, "general.system");
  const languageOptions = { system: systemLabel, ...languageNames };

  async function changeMode(next: LocalLifecycleMode) {
    setModeError(undefined);
    setSaving(true);
    try { await local.setMode(next); }
    catch (error) { setModeError({ mode: next, problem: shellNotice(error, { code: "shell_local_autostart_failed" }) }); }
    finally { setSaving(false); }
  }

  return <FieldGroup>
    {local.canSetMode && <Field data-disabled={saving}>
      <FieldLabel id="autostart" tabIndex={-1}>{translate(locale, "general.autostart")}</FieldLabel>
      {local.mode === null && <FieldDescription>{translate(locale, "general.localMode.legacy")}</FieldDescription>}
      <ToggleGroup aria-labelledby="autostart" orientation="vertical" variant="outline" className="w-full"
        disabled={saving} value={local.mode ? [local.mode] : []} onValueChange={([value]) => {
          const next = localModes.find(candidate => candidate === value);
          if (next) void changeMode(next);
        }}>
        {localModes.map(option => <ToggleGroupItem key={option} value={option}
          className="h-auto flex-col items-start gap-0.5 px-3 py-2 text-start whitespace-normal">
          <span>{translate(locale, `general.localMode.${option}`)}</span>
          <span className="font-normal text-muted-foreground">{translate(locale, `general.localMode.${option}.description`)}</span>
        </ToggleGroupItem>)}
      </ToggleGroup>
      {local.mode === "app-bound" && local.attached && !local.managed && <Alert role="status">
        <AlertDescription>{translate(locale, "general.localMode.unmanaged")}</AlertDescription>
      </Alert>}
      {modeError && <ProblemDisplay problem={modeError.problem} actions={{ retry: () => void changeMode(modeError.mode) }} busy={saving} />}
    </Field>}
    <Field orientation="responsive">
      <FieldLabel id="appearance-label" tabIndex={-1} className="flex-1">{translate(locale, "general.appearance")}</FieldLabel>
      <ToggleGroup aria-labelledby="appearance-label" size="sm" variant="outline" spacing={0} value={[mode]} onValueChange={([value]) => {
        if (isColorMode(value)) setMode(value);
      }}>
        <ToggleGroupItem value="system"><MonitorIcon data-icon="inline-start" /> {translate(locale, "general.system")}</ToggleGroupItem>
        <ToggleGroupItem value="light"><SunIcon data-icon="inline-start" /> {translate(locale, "general.light")}</ToggleGroupItem>
        <ToggleGroupItem value="dark"><MoonIcon data-icon="inline-start" /> {translate(locale, "general.dark")}</ToggleGroupItem>
      </ToggleGroup>
    </Field>
    <Field orientation="responsive">
      <FieldLabel id="display-language-label" tabIndex={-1} className="flex-1">{translate(locale, "general.language")}</FieldLabel>
      <ToggleGroup aria-labelledby="display-language-label" size="sm" variant="outline" spacing={1} className="flex-wrap"
        value={[preference]} onValueChange={([value]) => {
          if (isLanguagePreference(value)) setPreference(value);
        }}>
        {Object.entries(languageOptions).map(([value, label]) =>
          <ToggleGroupItem key={value} value={value} lang={value === "system" ? undefined : value}>{label}</ToggleGroupItem>,
        )}
      </ToggleGroup>
    </Field>
  </FieldGroup>;
}
