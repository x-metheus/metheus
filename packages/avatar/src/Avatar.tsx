import { useId, useLayoutEffect, useRef } from "react";
import { personalities, type AvatarBehavior } from "./behavior";
import { matchesVariants, type AvatarDefinition } from "./definition";
import { mountAvatar } from "./engine";
import { createLayout } from "./layout";
import type { AvatarClock } from "./clock";
import type { ClipCue } from "./clip";
import type { AvatarFrame, MotionMode } from "./frame";
import { resolveIdentity, type AvatarIdentity } from "./identity";
import { hasInteraction, type AvatarInteraction } from "./interaction";

export interface AvatarProps {
  definition: AvatarDefinition;
  identity?: AvatarIdentity;
  frame?: AvatarFrame;
  /** Play a standalone definition clip in the absence of activity or a recording. */
  clip?: ClipCue | undefined;
  /** Recorded events replace live frame input during playback. */
  clock?: AvatarClock;
  behaviorSeed?: string;
  behavior?: AvatarBehavior;
  /** Without a frame or clock, react to the pointer without starting an animation loop. */
  interaction?: AvatarInteraction;
  mode?: MotionMode;
  /** Omit when the host sizes the SVG with CSS. */
  size?: number;
  className?: string;
  detail?: "auto" | "compact" | "full";
  /** Omit for a decorative avatar next to an existing accessible name. */
  label?: string;
}

export function Avatar({ definition, identity = resolveIdentity(definition), frame, size, className, detail = "auto", label,
  clock, clip, behaviorSeed, behavior, interaction, mode = "full" }: AvatarProps) {
  const small = detail === "compact" || (detail === "auto" && size !== undefined && size <= 24);
  const { canvas, origin = [0, 0] } = definition;
  const { variants, personality } = identity;
  const instance = useId();
  const colors = definition.fixedColors ? definition.palettes[identity.palette]! : identity.colors;
  const artwork = [small, ...Object.keys(definition.variants).map(axis => variants[axis])].join("/");
  const parts = definition.parts.map(part => ({
    ...part,
    paths: part.paths.filter(({ when }) => !when || matchesVariants(variants, when))
      .map(path => small && "d" in path && path.compact
        ? { ...path, d: path.compact, stroke: undefined, frown: path.compactFrown } : path),
  }));
  const initial = parts.some(part => part.parent || part.initial) ? createLayout(parts, canvas)() : [];
  const svg = useRef<SVGSVGElement>(null);
  const engine = useRef<ReturnType<typeof mountAvatar> | null>(null);
  const standaloneClip = !frame && !clock && clip;
  const active = standaloneClip ? "clip" : frame || clock || hasInteraction(interaction) ? "activity" : undefined;
  useLayoutEffect(() => {
    if (!active) return;
    const mounted = mountAvatar(svg.current!, definition, clock);
    engine.current = mounted;
    return () => {
      engine.current = null;
      mounted.dispose();
    };
  }, [active, definition, clock]);
  const turn = !small && size !== undefined && size >= (definition.motion?.turnAtSize ?? Infinity);
  useLayoutEffect(() => {
    engine.current?.update(frame, mode, artwork, parts, {
      seed: behaviorSeed ?? instance, personality: personalities[personality], behavior, interaction, turn,
      clip: active === "clip" ? clip : undefined,
    });
  });
  return (
    <svg ref={svg} xmlns="http://www.w3.org/2000/svg" viewBox={`${origin[0]} ${origin[1]} ${canvas} ${canvas}`}
      className={className} width={size} height={size} style={size === undefined ? undefined : { width: size, height: size }} role={label ? "img" : undefined}
      aria-label={label} aria-hidden={label ? undefined : true}>
      {parts.map((part, i) => (
        <g key={`${definition.id}:${part.id}`} data-part={part.id} transform={initial[i]} opacity={part.motion?.temporary ? 0 : undefined}>
          {part.paths.map((path, index) => {
            const key = `${artwork}-${index}`;
            const { fill, darkFill, stroke } = path;
            const paint = { fill: darkFill ? `light-dark(${colors[fill]}, ${colors[darkFill]})` : colors[fill],
              stroke: stroke && colors[stroke] };
            return "circle" in path ? <circle key={key} {...path.circle} {...paint} />
              : <path key={key} d={path.d} {...paint} strokeLinejoin="round" />;
          })}
        </g>
      ))}
    </svg>
  );
}
