import { useState } from "react";
import { MonitorIcon, MoonIcon, SunIcon } from "@/components/icons";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Switch } from "@/components/ui/switch";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { isColorMode, useAppearance } from "../../lib/appearance.tsx";
import { translate } from "../../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../../lib/i18n/displayLanguage.tsx";
import { isLanguagePreference, languageNames } from "../../lib/i18n/locale.ts";
import type { LocalDaemonController } from "../../lib/localDaemon.ts";
import { shellNotice, type ShellNotice } from "../../lib/problems.ts";
import { ProblemDisplay } from "../ProblemDisplay.tsx";

export function GeneralSettings({ local }: { local: LocalDaemonController }) {
  const [launchError, setLaunchError] = useState<ShellNotice>();
  const [saving, setSaving] = useState(false);
  const { mode, setMode } = useAppearance();
  const { locale, preference, setPreference, systemFallsBackToEnglish } = useDisplayLanguage();
  const systemLabel = systemFallsBackToEnglish
    ? translate(locale, "general.systemFallback", { language: languageNames.en })
    : translate(locale, "general.system");
  const languageOptions = { system: systemLabel, ...languageNames };

  async function changeAutostart(enabled: boolean) {
    setLaunchError(undefined);
    setSaving(true);
    try { await local.setAutostart(enabled); }
    catch (error) { setLaunchError(shellNotice(error, { code: "shell_local_autostart_failed" })); }
    finally { setSaving(false); }
  }

  return <FieldGroup>
    <Field orientation="responsive" data-disabled={saving}>
      <FieldLabel htmlFor="autostart" className="flex-1">{translate(locale, "general.autostart")}</FieldLabel>
      <Switch id="autostart" checked={local.autostart} disabled={saving} onCheckedChange={enabled => void changeAutostart(enabled)} />
    </Field>
    {launchError && <ProblemDisplay problem={launchError} actions={{ retry: () => void changeAutostart(!local.autostart) }} busy={saving} />}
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
