import { contrastErrors, hexColor } from "./contrast";
import { DefinitionError, type AvatarDefinition } from "./definition";
import { avatarPersonalities, type AvatarPersonality } from "./frame";

/** Serializable appearance, independent of activity, size and playback time. */
export interface AvatarIdentity {
  style: string;
  seed: string;
  palette: string;
  colors: Record<string, string>;
  variants: Record<string, string>;
  personality: AvatarPersonality;
}

// FNV-1a over UTF-16 code units. Each axis starts its own sequence.
function startIndex(key: string, count: number) {
  let hash = 2166136261;
  for (let i = 0; i < key.length; i++) hash = Math.imul(hash ^ key.charCodeAt(i), 16777619);
  return (hash >>> 0) % count;
}

function resolveVariants(definition: AvatarDefinition, seed: string, explicit: AvatarIdentity["variants"] = {}) {
  const variants = { ...explicit };
  for (const [axis, value] of Object.entries(explicit)) {
    if (!Object.hasOwn(definition.variants, axis) || !definition.variants[axis]?.choices.includes(value)) {
      throw new DefinitionError([`Unknown ${axis} choice ${value}`]);
    }
  }
  const pending = Object.entries(definition.variants).filter(([axis]) => !Object.hasOwn(explicit, axis));
  // Keep explicit choices fixed. Backtrack only when a constraint rules out a candidate.
  const reasons = new Set<string>();
  function complete(index: number): boolean {
    for (const { when, reason } of definition.conflicts) {
      if (Object.entries(when).every(([axis, value]) => variants[axis] === value)) {
        reasons.add(reason);
        return false;
      }
    }
    const next = pending[index];
    if (!next) return true;
    const [axis, spec] = next;
    const count = spec.choices.length;
    const first = seed ? startIndex(`${definition.id}:${axis}:${seed}`, count) : spec.choices.indexOf(spec.default);
    for (let offset = 0; offset < count; offset++) {
      variants[axis] = spec.choices[(first + offset) % count]!;
      if (complete(index + 1)) return true;
    }
    delete variants[axis];
    return false;
  }
  if (!complete(0)) throw new DefinitionError([...reasons]);
  return variants;
}

export function resolveIdentity(definition: AvatarDefinition, choices: Partial<AvatarIdentity> = {}): AvatarIdentity {
  const seed = choices.seed ?? "";
  const personality = choices.personality ?? definition.defaultPersonality ?? "calm";
  if (!avatarPersonalities.includes(personality)) throw new DefinitionError([`Unknown personality ${personality}`]);
  const palettes = Object.keys(definition.palettes);
  const seededPalette = seed ? palettes[startIndex(`${definition.id}:palette:${seed}`, palettes.length)] : undefined;
  const palette = choices.palette ?? seededPalette ?? definition.defaultPalette;
  if (!Object.hasOwn(definition.palettes, palette)) throw new DefinitionError([`Unknown palette ${palette}`]);
  const variants = resolveVariants(definition, seed, choices.variants);
  const colors = { ...definition.palettes[palette] };
  if (choices.colors) {
    for (const [name, color] of Object.entries(choices.colors)) {
      if (!Object.hasOwn(colors, name) || !hexColor.test(color)) throw new DefinitionError([`Invalid ${name} color ${color}`]);
      if (!definition.fixedColors) colors[name] = color;
      else if (color.toLowerCase() !== colors[name]?.toLowerCase()) {
        throw new DefinitionError([`The ${name} color is fixed`]);
      }
    }
    const errors = contrastErrors(palette, colors, definition.contrast);
    if (errors.length) throw new DefinitionError(errors);
  }
  return {
    style: definition.id,
    seed,
    palette,
    colors,
    variants,
    personality,
  };
}
