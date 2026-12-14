import { useLayoutEffect, useRef, useState } from "react";
import type { AvatarClock, MotionMode } from "@metheus/avatar";
import { NativeSelect, NativeSelectOption } from "@/components/ui/native-select";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { useControls } from "./controls";

export interface Inspection {
  guides: string[];
  isolate: string;
}

export function InspectionControls({ value, change }: { value: Inspection; change: (next: Inspection) => void }) {
  const { definition } = useControls();
  return (
    <section aria-label="Part inspection" className="flex flex-wrap items-center gap-2 border-b bg-background px-4 py-2">
      <NativeSelect size="sm" aria-label="Isolate part" value={value.isolate}
        onChange={event => change({ ...value, isolate: event.target.value })}>
        <NativeSelectOption value="">All parts</NativeSelectOption>
        {definition.parts.map(part => <NativeSelectOption key={part.id} value={part.id}>{part.id}</NativeSelectOption>)}
      </NativeSelect>
      <ToggleGroup multiple aria-label="Guides" variant="outline" size="sm" className="flex-wrap"
        value={value.guides} onValueChange={guides => change({ ...value, guides })}>
        {["Hierarchy", "Pivots", "Anchors", "Bounds", "Clipping", "Trails"].map(name =>
          <ToggleGroupItem key={name} value={name}>{name}</ToggleGroupItem>)}
      </ToggleGroup>
    </section>
  );
}

type Point = { x: number; y: number };
type Mark = {
  id: string;
  pivot: Point;
  parent?: Point;
  anchors: Point[];
  box: Point[];
  trail: Point[];
};
const coordinates = (points: Point[]) => points.map(({ x, y }) => `${x},${y}`).join(" ");

/** Observe the production SVG after its clock subscriber paints. No second animation or timer. */
export function Guides({ clock, value, mode }: { clock: AvatarClock; value: Inspection; mode: MotionMode }) {
  const { definition, identity, controls } = useControls();
  const { canvas, origin: [left, top] = [0, 0], parts } = definition;
  const overlay = useRef<SVGSVGElement>(null);
  const [marks, setMarks] = useState<Mark[]>([]);
  const show = (guide: string) => value.guides.includes(guide);
  useLayoutEffect(() => {
    const avatar = overlay.current!.previousElementSibling as SVGSVGElement;
    const nodes = new Map(parts.map(part => [part.id, avatar.querySelector<SVGGElement>(`[data-part="${part.id}"]`)!]));
    const trails = new Map<string, (Point & { time: number })[]>();
    const hidden = [...nodes].filter(([id]) => value.isolate && id !== value.isolate);
    for (const [, node] of hidden) node.setAttribute("visibility", "hidden");
    function measure() {
      const inverse = avatar.getCTM()?.inverse();
      if (!inverse) return;
      const points = parts.map(part => {
        const node = nodes.get(part.id)!;
        const transform = inverse.multiply(node.getCTM()!);
        const point = ([x, y]: [number, number]) => new DOMPoint(x, y).matrixTransform(transform);
        const pivot = point(part.pivot);
        const box: Point[] = [];
        if (value.guides.includes("Bounds") || value.guides.includes("Clipping")) {
          const { x, y, width, height } = node.getBBox();
          box.push(point([x, y]), point([x + width, y]), point([x + width, y + height]), point([x, y + height]));
        }
        const trail = (trails.get(part.id) ?? []).filter(p => p.time < clock.time && clock.time - p.time < 600);
        if (value.guides.includes("Trails")) {
          trail.push({ x: pivot.x, y: pivot.y, time: clock.time });
          trails.set(part.id, trail);
        }
        return { id: part.id, pivot, box, trail, anchors: Object.values(part.anchors ?? {}).map(point), parentId: part.parent?.part };
      });
      setMarks(points.filter(p => !value.isolate || p.id === value.isolate).map(p => ({
        ...p, parent: points.find(parent => parent.id === p.parentId)?.pivot,
      })));
    }
    if (value.guides.length) measure();
    const unsubscribe = value.guides.length ? clock.subscribe(measure) : undefined;
    return () => {
      unsubscribe?.();
      for (const [, node] of hidden) node.removeAttribute("visibility");
    };
  }, [clock, value, parts, mode, identity, controls.size, controls.behavior, controls.behaviorSeed]);

  const unit = canvas / controls.size;
  const clipped = marks.some(mark => mark.box.some(p =>
    p.x < left || p.y < top || p.x > left + canvas || p.y > top + canvas));
  return (
    <svg ref={overlay} data-inspection="" aria-hidden="true" viewBox={`${left} ${top} ${canvas} ${canvas}`}
      className="pointer-events-none absolute inset-0 size-full overflow-visible" fill="none" strokeWidth={1.5 * unit}>
      {show("Clipping") && <rect data-guide="Clipping" x={left} y={top} width={canvas} height={canvas} stroke={clipped ? "#ef4444" : "#0d9488"}
        strokeDasharray={`${4 * unit} ${3 * unit}`} />}
      {marks.map(({ id, parent, pivot, box, anchors, trail }) => (
        <g key={id}>
          {show("Bounds") && <polygon data-guide="Bounds" points={coordinates(box)} stroke="#0891b2" />}
          {show("Hierarchy") && parent && <line data-guide="Hierarchy" x1={parent.x} y1={parent.y}
            x2={pivot.x} y2={pivot.y} stroke="#7c3aed" />}
          {show("Trails") && <polyline data-guide="Trails" points={coordinates(trail)} stroke="#ea580c" />}
          {show("Anchors") && anchors.map(({ x, y }, i) => <circle data-guide="Anchors" key={i} cx={x} cy={y}
            r={5 * unit} stroke="#2563eb" />)}
          {show("Pivots") && <circle data-guide="Pivots" cx={pivot.x} cy={pivot.y} r={2.5 * unit} fill="#f43f5e" stroke="white" />}
        </g>
      ))}
    </svg>
  );
}
