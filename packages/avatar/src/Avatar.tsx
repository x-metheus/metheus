import type { AvatarDefinition } from "./definition";
import type { AvatarFrame } from "./frame";
import { resolveIdentity, type AvatarIdentity } from "./identity";

export interface AvatarProps {
  definition: AvatarDefinition;
  identity?: AvatarIdentity;
  frame?: AvatarFrame;
  size: number;
  /** Omit for a decorative avatar next to an existing accessible name. */
  label?: string;
}

export function Avatar({ definition, identity = resolveIdentity(definition), size, label }: AvatarProps) {
  const { canvas, parts } = definition;
  const { colors } = identity;
  return (
    <svg xmlns="http://www.w3.org/2000/svg" viewBox={`0 0 ${canvas} ${canvas}`}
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
