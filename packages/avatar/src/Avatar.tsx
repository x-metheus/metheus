import { useLayoutEffect, useRef } from "react";
import type { AvatarDefinition } from "./definition";
import { mountAvatar } from "./engine";
import type { AvatarClock } from "./clock";
import type { ClipCue } from "./clip";
import type { AvatarFrame, MotionMode } from "./frame";
import { resolveIdentity, type AvatarIdentity } from "./identity";

export interface AvatarProps {
  definition: AvatarDefinition;
  identity?: AvatarIdentity;
  frame?: AvatarFrame;
  /** Play a standalone definition clip in the absence of activity or a recording. */
  clip?: ClipCue | undefined;
  /** Recorded events replace live frame input during playback. */
  clock?: AvatarClock;
  behaviorSeed?: string;
  mode?: MotionMode;
  /** Omit when the host sizes the SVG with CSS. */
  size?: number;
  className?: string;
  detail?: "auto" | "compact" | "full";
  /** Omit for a decorative avatar next to an existing accessible name. */
  label?: string;
}

export function Avatar({ definition, identity = resolveIdentity(definition), frame, size, className, detail = "auto", label,
  clock, clip, behaviorSeed, mode = "full" }: AvatarProps) {
  const small = detail === "compact" || (detail === "auto" && size !== undefined && size <= 24);
  const { canvas, origin = [0, 0] } = definition;
  const { colors, variants } = identity;
  const artwork = [small, ...Object.keys(definition.variants).map(axis => variants[axis])].join("/");
  const parts = definition.parts.map(part => ({
    ...part,
    paths: part.paths.filter(({ when }) => !when || Object.entries(when).every(([axis, value]) => variants[axis] === value))
      .map(path => small && "d" in path && path.compact
        ? { ...path, d: path.compact, stroke: undefined, frown: path.compactFrown } : path),
  }));
  const svg = useRef<SVGSVGElement>(null);
  const engine = useRef<ReturnType<typeof mountAvatar> | null>(null);
  const active = frame || clock ? "activity" : clip ? "clip" : undefined;
  useLayoutEffect(() => {
    if (!active) return;
    const mounted = mountAvatar(svg.current!, definition, behaviorSeed ?? String(Math.random()), clock);
    engine.current = mounted;
    return () => {
      engine.current = null;
      mounted.dispose();
    };
  }, [active, definition, clock, behaviorSeed]);
  useLayoutEffect(() => { engine.current?.update(frame, mode, artwork, parts, active === "clip" ? clip : undefined); });
  return (
    <svg ref={svg} xmlns="http://www.w3.org/2000/svg" viewBox={`${origin[0]} ${origin[1]} ${canvas} ${canvas}`}
      className={className} width={size} height={size} style={size === undefined ? undefined : { width: size, height: size }} role={label ? "img" : undefined}
      aria-label={label} aria-hidden={label ? undefined : true}>
      {parts.map(part => (
        <g key={part.id} data-part={part.id}>
          {part.paths.map((path, index) => {
            const key = `${artwork}-${index}`;
            const paint = { fill: colors[path.fill], stroke: path.stroke && colors[path.stroke] };
            return "circle" in path ? <circle key={key} {...path.circle} {...paint} />
              : <path key={key} d={path.d} {...paint} strokeLinejoin="round" />;
          })}
        </g>
      ))}
    </svg>
  );
}
