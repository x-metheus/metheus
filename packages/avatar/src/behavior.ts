import type { AvatarPersonality } from "./frame";
import type { Pose } from "./motion";

/** Switches for spontaneous movement. State-directed expressions remain intact. */
export interface AvatarBehavior {
  blink?: boolean;
  gaze?: boolean;
  breathing?: boolean;
}

// Response scales ordinary transition duration. Elasticity controls oscillation relative to spring decay.
export const personalities = {
  calm:      { tempo: 1,    amplitude: 0.85, response: 1,    elasticity: 0 },
  curious:   { tempo: 1.12, amplitude: 1.05, response: 0.9,  elasticity: 0.7 },
  playful:   { tempo: 1.17, amplitude: 1.24, response: 0.96, elasticity: 1.2 },
  focused:   { tempo: 1.06, amplitude: 0.62, response: 0.82, elasticity: 0 },
  energetic: { tempo: 1.32, amplitude: 1.35, response: 0.8,  elasticity: 0.95 },
  sleepy:    { tempo: 0.72, amplitude: 0.7,  response: 1.25, elasticity: 0 },
} satisfies Record<AvatarPersonality, object>;

export type Personality = typeof personalities[AvatarPersonality];

// Mix each time slot independently so a seek needs no RNG history or catch-up loop.
function noise(key: number) {
  let x = Math.imul(key ^ (key >>> 16), 0x7feb352d);
  x = Math.imul(x ^ (x >>> 15), 0x846ca68b);
  return ((x ^ (x >>> 16)) >>> 0) / 4294967296;
}

function smooth(value: number) {
  const t = Math.min(1, Math.max(0, value));
  return t * t * (3 - 2 * t);
}

function blink(ms: number, seed: number) {
  const slot = seed + Math.floor(ms / 3200) * 4;
  const elapsed = ms % 3200 - (700 + noise(slot) * 1750);
  const width = 85 + noise(slot + 1) * 32;
  const first = smooth(1 - Math.abs(elapsed) / width);
  if (noise(slot + 2) > 0.2) return first;
  return first + smooth(1 - Math.abs(elapsed - 270) / (width * 0.85));
}

function glance(ms: number, seed: number) {
  const index = Math.floor(ms / 960);
  const slot = seed + index * 2;
  // Alternate sides so consecutive random holds still read as a scan.
  const direction = (seed + index) % 2 ? 1 : -1;
  const from = -direction * (0.55 + noise(slot - 2) * 0.45);
  const to = direction * (0.55 + noise(slot) * 0.45);
  const shift = smooth((ms % 960 - noise(slot + 1) * 550) / 210);
  return from + (to - from) * shift;
}

export function createBehavior(seed: string, { tempo, amplitude }: Personality) {
  let hash = 2166136261;
  for (let i = 0; i < seed.length; i++) hash = Math.imul(hash ^ seed.charCodeAt(i), 16777619);
  const offset = noise(hash) * 3200;
  return (p: Pose, at: number, options?: AvatarBehavior) => {
    const ms = at * tempo + offset;
    if (options?.blink !== false && p.blink) p.eyes *= 1 - 0.93 * p.blink * blink(ms, hash);
    if (options?.gaze !== false && p.scan) p.gazeX += Math.min(1, amplitude) * p.scan * glance(ms, hash ^ 0x9e3779b9);
    if (options?.breathing !== false && p.breath) {
      const breath = ms * 0.0023 + 0.42 * Math.sin(ms * 0.00083);
      p.lift += amplitude * p.breath * Math.sin(breath);
      p.stretch += amplitude * p.breath * 0.018 * Math.cos(breath);
      p.pulse = p.breath * Math.sin(ms * 0.009);
    }
    const beat = ms * 0.011 + 0.55 * Math.sin(ms * 0.003);
    p.lift += amplitude * p.bob * Math.sin(beat);
    p.lean += amplitude * p.bob * Math.sin(beat * 0.46);
    p.jaw += p.speech * (0.32 * Math.sin(ms * 0.026) + 0.13 * Math.sin(ms * 0.039));
    return p;
  };
}
