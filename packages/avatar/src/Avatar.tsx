import { useLayoutEffect, useRef } from "react";
import type { AvatarDefinition } from "./definition";
import { mountAvatar } from "./engine";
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
  /** Omit for a decorative avatar next to an existing accessible name. */
  label?: string;
}

export function Avatar({ definition, identity = resolveIdentity(definition), frame, size, label,
  clock, behaviorSeed, mode = "full" }: AvatarProps) {
  const { canvas, parts } = definition;
  const { colors } = identity;
  const svg = useRef<SVGSVGElement>(null);
  const engine = useRef<ReturnType<typeof mountAvatar> | null>(null);
  const active = !!(frame || clock);
  useLayoutEffect(() => {
    if (!active) return;
    const mounted = mountAvatar(svg.current!, definition, parts, behaviorSeed ?? String(Math.random()), clock);
    engine.current = mounted;
    return () => {
      engine.current = null;
      mounted.dispose();
    };
  }, [active, definition, parts, clock, behaviorSeed]);
  useLayoutEffect(() => { engine.current?.update(frame, mode); });
  return (
    <svg ref={svg} xmlns="http://www.w3.org/2000/svg" viewBox={`0 0 ${canvas} ${canvas}`}
      width={size} height={size} style={{ width: size, height: size }} role={label ? "img" : undefined}
      aria-label={label} aria-hidden={label ? undefined : true}>
      {parts.map(part => (
        <g key={part.id} data-part={part.id}>
          {part.paths.map(({ d, fill, stroke }, index) => (
            <path key={index} d={d} fill={colors[fill]} stroke={stroke && colors[stroke]} strokeLinejoin="round" />
          ))}
        </g>
      ))}
    </svg>
  );
}
