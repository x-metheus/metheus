import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import type { LocalLifecycleMode } from "../lib/generated/bindings.ts";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";

export function LocalLifecycleOptions<Mode extends LocalLifecycleMode>({ labelledBy, options, mode, disabled, onChange }: {
  labelledBy: string;
  options: readonly Mode[];
  mode: Mode | null;
  disabled: boolean;
  onChange: (mode: Mode) => void;
}) {
  const { locale } = useDisplayLanguage();
  return <ToggleGroup aria-labelledby={labelledBy} orientation="vertical" variant="outline" className="w-full"
    disabled={disabled} value={mode ? [mode] : []} onValueChange={([value]) => {
      const next = options.find(option => option === value);
      if (next) onChange(next);
    }}>
    {options.map((option: LocalLifecycleMode) => <ToggleGroupItem key={option} value={option}
      className="h-auto flex-col items-start gap-0.5 px-3 py-2 text-start whitespace-normal">
      <span>{translate(locale, `general.localMode.${option}`)}</span>
      <span className="font-normal text-muted-foreground">{translate(locale, `general.localMode.${option}.description`)}</span>
    </ToggleGroupItem>)}
  </ToggleGroup>;
}
