import { useMutation } from "@tanstack/react-query";
import { MonitorIcon, MoonIcon, SunIcon } from "@/components/icons";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Field, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { setMotion, useAppUi } from "../../lib/appUiStore.ts";
import { isColorMode, useAppearance } from "../../lib/appearance.ts";
import type { LocalLifecycleMode } from "../../lib/generated/bindings.ts";
import { translate } from "../../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../../lib/i18n/displayLanguage.tsx";
import { isLanguagePreference, languageNames } from "../../lib/i18n/locale.ts";
import type { LocalDaemonController } from "../../lib/localDaemon.ts";
import { isMotionLevel, motionLevels } from "../../lib/motion.ts";
import { shellNotice } from "../../lib/problems.ts";
import { useMutationGuard } from "../../lib/useMutationGuard.ts";
import { LocalLifecycleOptions } from "../LocalLifecycleOptions.tsx";
import { ProblemDisplay } from "../ProblemDisplay.tsx";

const localModes = ["background", "app-bound", "manual"] as const satisfies readonly LocalLifecycleMode[];

export function GeneralSettings({ local }: { local: LocalDaemonController }) {
  const changeMode = useMutation({
    networkMode: "always",
    mutationFn: (next: LocalLifecycleMode) => local.setMode(next),
  });
  const write = useMutationGuard();
  const saveMode = (next: LocalLifecycleMode) => void write.run(() => changeMode.mutateAsync(next));
  const saving = changeMode.isPending;
  const failedMode = changeMode.isError ? changeMode.variables : undefined;
  const modeError = changeMode.isError && shellNotice(changeMode.error, { code: "shell_local_autostart_failed" });
  const { mode, setMode } = useAppearance();
  const motion = useAppUi(state => state.motion);
  const { locale, preference, setPreference, systemFallsBackToEnglish } = useDisplayLanguage();
  const systemLabel = systemFallsBackToEnglish
    ? translate(locale, "general.systemFallback", { language: languageNames.en })
    : translate(locale, "general.system");
  const languageOptions = { system: systemLabel, ...languageNames };

  return <FieldGroup>
    {local.canSetMode && <Field data-disabled={saving}>
      <FieldLabel id="autostart" tabIndex={-1}>{translate(locale, "general.autostart")}</FieldLabel>
      {!modeError && local.modeProblem && <ProblemDisplay problem={local.modeProblem} />}
      {local.mode === null && !local.modeProblem && <FieldDescription>{translate(locale, "general.localMode.legacy")}</FieldDescription>}
      <LocalLifecycleOptions labelledBy="autostart" options={localModes} mode={local.mode}
        disabled={saving} onChange={saveMode} />
      {local.mode === "app-bound" && local.attached && !local.managed && <Alert role="status">
        <AlertDescription>{translate(locale, "general.localMode.unmanaged")}</AlertDescription>
      </Alert>}
      {modeError && failedMode && <ProblemDisplay problem={modeError} actions={{ retry: () => saveMode(failedMode) }} busy={saving} />}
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
      <FieldLabel id="motion-label" tabIndex={-1} className="flex-1">{translate(locale, "general.motion")}</FieldLabel>
      <ToggleGroup aria-labelledby="motion-label" size="sm" variant="outline" spacing={0} value={[motion]} onValueChange={([value]) => {
        if (isMotionLevel(value)) setMotion(value);
      }}>
        {motionLevels.map(level =>
          <ToggleGroupItem key={level} value={level}>{translate(locale, `general.motion.${level}`)}</ToggleGroupItem>,
        )}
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
