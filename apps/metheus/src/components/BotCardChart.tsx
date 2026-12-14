import { animate } from "motion/react";
import { useLayoutEffect, useMemo, useState, type PointerEvent } from "react";
import { translate } from "../lib/i18n/catalogs.ts";
import { useDisplayLanguage } from "../lib/i18n/displayLanguage.tsx";
import { useMotionLevel } from "../lib/MotionProvider.tsx";
import { motionTokens } from "../lib/motionTokens.ts";
import { useCardRevision } from "./BotCardBoundary.tsx";
import { useLiveArrival } from "./TimelineItem.tsx";

type Point = { label: string; value: number | null };
type Series = { label: string; period: string; unit: string; points: Point[] };
type Mark = { index: number; x: number; y: number; label: string; value: number };

export function validChartPoints(points: unknown): points is Point[] {
  return Array.isArray(points) && points.length > 0 && points.length <= 100
    && points.every(point => point && typeof point.label === "string" && point.label.trim()
      && (point.value === null || Number.isFinite(point.value)));
}

// Retain the original indices so a missing value takes up space but never joins two runs.
function project(points: Point[]) {
  const values = points.flatMap(({ value }) => value === null ? [] : [value]);
  if (!values.length) return null;
  const low = Math.min(...values);
  const high = Math.max(...values);
  const scale = Number.isFinite(high - low) ? 1 : 2;
  const marks = points.flatMap(({ label, value }, index) => {
    if (value === null) return [];
    const x = points.length === 1 ? 50 : index / (points.length - 1) * 100;
    const y = high === low ? 50 : (high / scale - value / scale) / (high / scale - low / scale) * 100;
    return [{ index, x, y, label, value }];
  });
  return { low, high, marks };
}

function nearest(marks: Mark[], count: number, offset: number, width: number) {
  if (width <= 0 || offset < 0 || offset > width) return;
  // Compare with each midpoint before division to keep exact ties on the left.
  return marks.find((mark, i) => {
    const next = marks[i + 1];
    return !next || 2 * offset * (count - 1) <= (mark.index + next.index) * width;
  });
}

function segmentEnd(start: Mark, next: Mark | undefined, reveal: number) {
  if (!next || next.index !== start.index + 1) return;
  if (next.x <= reveal) return next;
  const fraction = (reveal - start.x) / (next.x - start.x);
  return { x: reveal, y: start.y + (next.y - start.y) * fraction };
}

function Line({ marks, reveal = 100 }: { marks: Mark[]; reveal?: number }) {
  return marks.map((mark, i) => {
    if (mark.x > reveal) return null;
    const end = segmentEnd(mark, marks[i + 1], reveal);
    return <g key={mark.index}>
      {end && <line x1={`${mark.x}%`} y1={`${mark.y}%`} x2={`${end.x}%`} y2={`${end.y}%`} stroke="currentColor" strokeWidth={2} />}
      <circle cx={`${mark.x}%`} cy={`${mark.y}%`} r={3} fill="currentColor" />
    </g>;
  });
}

function compatible(a: Point[], b: Point[]) {
  return a.length === b.length && a.every(({ label, value }, i) =>
    label === b[i]!.label && (value === null) === (b[i]!.value === null));
}

function samePoints(a: Point[], b: Point[]) {
  return a.length === b.length && a.every(({ label, value }, i) => label === b[i]!.label && value === b[i]!.value);
}

function useChartMotion(points: Point[], marks: Mark[]) {
  const live = useLiveArrival();
  const level = useMotionLevel();
  const { current, previous } = useCardRevision("Chart");
  // Arrival expires after the first frame. Sample it only at surface install.
  const [transition] = useState(() => {
    if (level === "off" || !marks.length) return;
    if (!previous) return live && level === "full" && marks.length > 1 ? { kind: "draw" as const, level } : undefined;
    if (!current || samePoints(previous.points, current.points)) return;
    const from = project(previous.points);
    if (!from) return;
    if (!compatible(previous.points, current.points)) return { kind: "fade" as const, level, from: from.marks };
    if (level === "full") return { kind: "move" as const, level, from: from.marks };
  });
  const [progress, setProgress] = useState(transition ? 0 : 1);
  const running = transition?.level === level && progress < 1 && (!current || samePoints(points, current.points));
  useLayoutEffect(() => {
    if (!running) {
      setProgress(1);
      return;
    }
    const tween = animate(0, 1, {
      duration: motionTokens.duration.slow, ease: motionTokens.ease.enter, onUpdate: setProgress,
    });
    return () => tween.stop();
  }, [running]);
  if (!running) return { marks };
  if (transition.kind === "draw") return { marks, reveal: progress * 100 };
  if (transition.kind === "fade") return { marks, fade: { from: transition.from, progress } };
  return { marks: marks.map((mark, i) => ({
    ...mark, y: transition.from[i]!.y * (1 - progress) + mark.y * progress,
  })) };
}

function Trend({ points, unit, format }: { points: Point[]; unit: string; format: Intl.NumberFormat }) {
  const [hovered, setHovered] = useState<number>();
  const plot = useMemo(() => project(points), [points]);
  const { marks, reveal = 100, fade } = useChartMotion(points, plot?.marks ?? []);
  if (!plot) return null;
  const { high, low } = plot;
  // Read out only what the draw-in has already revealed.
  const selected = marks.find(mark => mark.index === hovered && mark.x <= reveal);
  function hover(event: PointerEvent<SVGSVGElement>) {
    const { left, width } = event.currentTarget.getBoundingClientRect();
    setHovered(nearest(marks, points.length, event.clientX - left, width)?.index);
  }
  return <div aria-hidden="true" className="flex min-w-0 items-stretch gap-3 py-1 text-xs text-muted-foreground">
    <div className="flex max-w-1/3 flex-col justify-between">
      <span className={high === low ? "my-auto" : undefined}>{format.format(high)}</span>
      {high !== low && <span>{format.format(low)}</span>}
    </div>
    <div className="relative my-2 h-20 min-w-0 flex-1">
      <svg className="size-full overflow-visible text-primary" onPointerEnter={hover} onPointerMove={hover}
        onPointerLeave={() => setHovered(undefined)} onPointerCancel={() => setHovered(undefined)}>
        <line x2="100%" stroke="var(--border)" />
        <line x2="100%" y1="100%" y2="100%" stroke="var(--border)" />
        {fade ? <>
          <g opacity={1 - fade.progress}><Line marks={fade.from} /></g>
          <g opacity={fade.progress}><Line marks={marks} /></g>
        </> : <Line marks={marks} reveal={reveal} />}
        {selected && <g stroke="currentColor" strokeDasharray="3 3" className="pointer-events-none">
          <line x1={`${selected.x}%`} x2={`${selected.x}%`} y2="100%" />
          <line y1={`${selected.y}%`} y2={`${selected.y}%`} x2="100%" />
        </g>}
      </svg>
      {selected && <span aria-hidden="true" data-chart-readout=""
        className="pointer-events-none absolute w-max max-w-full rounded-md bg-popover px-2 py-1 text-popover-foreground shadow-sm ring-1 ring-border"
        style={{ left: `${selected.x}%`, transform: `translateX(-${selected.x}%)`, [selected.y < 50 ? "bottom" : "top"]: 0 }}>
        {selected.label} · {format.format(selected.value)} {unit}
      </span>}
    </div>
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
    <Trend points={points} unit={unit} format={format} />
    <dl tabIndex={0} aria-label={period}
      className="grid max-h-48 grid-cols-[repeat(auto-fit,minmax(min(5rem,100%),1fr))] gap-2 overflow-y-auto text-xs focus-visible:outline-ring">
      {points.map(({ label, value }, index) => <div key={index}>
        <dt className="text-muted-foreground">{label}</dt>
        <dd>{value === null ? translate(locale, "conversation.card.missing") : `${format.format(value)} ${unit}`}</dd>
      </div>)}
    </dl>
  </figure>;
}
