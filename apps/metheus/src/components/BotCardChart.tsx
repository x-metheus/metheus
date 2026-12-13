import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";

type Point = { label: string; value: number | null };
type Series = { label: string; period: string; unit: string; points: Point[] };

export function validChartPoints(points: unknown): points is Point[] {
  return Array.isArray(points) && points.length > 0 && points.length <= 100
    && points.every(point => point && typeof point.label === "string" && point.label.trim()
      && (point.value === null || Number.isFinite(point.value)));
}

function Trend({ points, format }: { points: Point[]; format: Intl.NumberFormat }) {
  const values = points.flatMap(({ value }) => value === null ? [] : [value]);
  if (!values.length) return null;
  const low = Math.min(...values);
  const high = Math.max(...values);
  const x = (index: number) => points.length === 1 ? "50%" : `${index / (points.length - 1) * 100}%`;
  const scale = Number.isFinite(high - low) ? 1 : 2;
  const y = (value: number) => high === low ? "50%" : `${(high / scale - value / scale) / (high / scale - low / scale) * 100}%`;
  return <div aria-hidden="true" className="flex min-w-0 items-stretch gap-3 py-1 text-xs text-muted-foreground">
    <div className="flex max-w-1/3 flex-col justify-between">
      <span className={high === low ? "my-auto" : undefined}>{format.format(high)}</span>
      {high !== low && <span>{format.format(low)}</span>}
    </div>
    <svg className="my-2 h-20 min-w-0 flex-1 overflow-visible text-primary">
      <line x2="100%" stroke="var(--border)" />
      <line x2="100%" y1="100%" y2="100%" stroke="var(--border)" />
      {points.map(({ value }, index) => {
        const previous = points[index - 1]?.value;
        if (value === null) return null;
        return <g key={index}>
          {previous != null && <line x1={x(index - 1)} y1={y(previous)} x2={x(index)} y2={y(value)} stroke="currentColor" strokeWidth={2} />}
          <circle cx={x(index)} cy={y(value)} r={3} fill="currentColor" />
        </g>;
      })}
    </svg>
  </div>;
}

export function BotCardChart({ label, period, unit, points }: Series) {
  const { locale } = useDisplayLanguage();
  const format = new Intl.NumberFormat(locale, { maximumSignificantDigits: 17 });
  if (!validChartPoints(points)) return null;
  return <figure aria-label={label} className="flex min-w-0 flex-col gap-2 wrap-anywhere tabular-nums">
    <figcaption className="flex flex-wrap items-baseline justify-between gap-x-2">
      <span className="text-sm font-medium">{label} ({unit})</span>
      <span className="text-xs text-muted-foreground">{period}</span>
    </figcaption>
    <Trend points={points} format={format} />
    <dl tabIndex={0} aria-label={period}
      className="grid max-h-48 grid-cols-[repeat(auto-fit,minmax(min(5rem,100%),1fr))] gap-2 overflow-y-auto text-xs focus-visible:outline-ring">
      {points.map(({ label, value }, index) => <div key={index}>
        <dt className="text-muted-foreground">{label}</dt>
        <dd>{value === null ? translate(locale, "conversation.card.missing") : `${format.format(value)} ${unit}`}</dd>
      </div>)}
    </dl>
  </figure>;
}
