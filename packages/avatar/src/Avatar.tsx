import { useLayoutEffect, useRef } from "react";
import type { AvatarDefinition } from "./definition";
import { mountAvatar } from "./engine";
import { createLayout } from "./layout";
import type { AvatarClock } from "./clock";
import type { AvatarFrame, MotionMode } from "./frame";
import { resolveIdentity, type AvatarIdentity } from "./identity";

export interface AvatarProps {
  definition: AvatarDefinition;
  identity?: AvatarIdentity;
  frame?: AvatarFrame;
  /** Recorded events replace live frame input during playback. */
  clock?: AvatarClock;
  behaviorSeed?: string;
  mode?: MotionMode;
  size: number;
  detail?: "auto" | "compact" | "full";
  /** Omit for a decorative avatar next to an existing accessible name. */
  label?: string;
}

export function Avatar({ definition, identity = resolveIdentity(definition), frame, size, detail = "auto", label,
  clock, behaviorSeed, mode = "full" }: AvatarProps) {
  const small = detail === "compact" || (detail === "auto" && size <= 24);
  const { canvas } = definition;
  const { variants } = identity;
  const colors = definition.fixedColors ? definition.palettes[identity.palette]! : identity.colors;
  const artwork = [small, ...Object.keys(definition.variants).map(axis => variants[axis])].join("/");
  const parts = definition.parts.map(part => ({
    ...part,
    paths: part.paths.filter(({ when }) => !when || Object.entries(when).every(([axis, value]) => variants[axis] === value))
      .map(path => small && path.compact
        ? { ...path, d: path.compact, stroke: undefined, frown: path.compactFrown } : path),
  }));
  const initial = parts.some(part => part.parent || part.initial) ? createLayout(parts, canvas)() : [];
  const svg = useRef<SVGSVGElement>(null);
  const engine = useRef<ReturnType<typeof mountAvatar> | null>(null);
  const active = !!(frame || clock);
  useLayoutEffect(() => {
    if (!active) return;
    const mounted = mountAvatar(svg.current!, definition, behaviorSeed ?? String(Math.random()), clock);
    engine.current = mounted;
    return () => {
      engine.current = null;
      mounted.dispose();
    };
  }, [active, definition, clock, behaviorSeed]);
  const turn = !small && size >= (definition.motion?.turnAtSize ?? Infinity);
  useLayoutEffect(() => { engine.current?.update(frame, mode, artwork, parts, turn); });
  return (
    <svg ref={svg} xmlns="http://www.w3.org/2000/svg" viewBox={`0 0 ${canvas} ${canvas}`}
      width={size} height={size} style={{ width: size, height: size }} role={label ? "img" : undefined}
      aria-label={label} aria-hidden={label ? undefined : true}>
      {parts.map((part, i) => (
        <g key={part.id} data-part={part.id} transform={initial[i]} opacity={part.motion?.temporary ? 0 : undefined}>
          {part.paths.map(({ d, fill, darkFill, stroke }, index) => (
            <path key={`${artwork}-${index}`} d={d} stroke={stroke && colors[stroke]} strokeLinejoin="round"
              fill={darkFill ? `light-dark(${colors[fill]}, ${colors[darkFill]})` : colors[fill]} />
          ))}
        </g>
      ))}
    </svg>
  );
}
