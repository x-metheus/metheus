import { Progress } from "@/components/ui/progress";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { Highlight, Reading, usePreviousReading } from "./BotCardBoundary.tsx";

type Measurement = { label: string; unit: string; min: number; max: number; value?: number | null };

export function validProgress(min: unknown, max: unknown, value: unknown) {
  return typeof min === "number" && typeof max === "number" && min < max && Number.isFinite(max - min)
    && (value == null || (typeof value === "number" && value >= min && value <= max));
}

export function BotCardProgress({ label, unit, min, max, value }: Measurement) {
  const { locale } = useDisplayLanguage();
  const previous = usePreviousReading("Progress", value);
  if (!validProgress(min, max, value)) return null;
  const format = new Intl.NumberFormat(locale, { maximumSignificantDigits: 17 });
  const range = `${format.format(min)}–${format.format(max)} ${unit}`;
  const display = (v: Measurement["value"], suffix: string) => v == null
    ? translate(locale, "conversation.card.missing") : `${format.format(v)} ${suffix}`;
  const reading = display(value, unit);
  const changed = Boolean(previous && display(previous.value, previous.unit) !== reading);
  return <div data-card-progress="" className="flex min-w-0 flex-col gap-1.5 wrap-anywhere tabular-nums">
    <div className="flex flex-wrap items-baseline justify-between gap-x-2 text-sm font-medium">
      <span>{label}</span>
      <span><Highlight changed={changed}>
        {changed && previous?.value != null && value != null && previous.min === min && previous.max === max && previous.unit === unit
          ? <Reading previous={previous.value} value={value} format={v => display(v, unit)} range={{ min, max }} /> : reading}
      </Highlight></span>
    </div>
    {value != null && <Progress aria-label={label} min={min} max={max} value={value} locale={locale}
      getAriaValueText={() => `${reading} (${range})`} />}
    <span className="text-xs text-muted-foreground">{range}</span>
  </div>;
}
