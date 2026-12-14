import type { AvatarDefinition, AvatarPart } from "../definition";

// The two Gaze styles share the green orb and dot eyes from the CC0 study.
// Keep the side and contact shadow on the same hue as each face.
export const gazePalettes = {
  leaf: { face: "#9bd78d", side: "#80b275", shadow: "#87bc7f", ink: "#0f172a" },
  sky: { face: "#89d8fb", side: "#589fcf", shadow: "#72b8df", ink: "#122849" },
  peach: { face: "#ffb78a", side: "#dc805c", shadow: "#e99970", ink: "#431f27" },
  iris: { face: "#cbbaff", side: "#9781d6", shadow: "#ac98e4", ink: "#271c48" },
  lemon: { face: "#ffdf70", side: "#ddac40", shadow: "#e9c250", ink: "#382916" },
  bubblegum: { face: "#fcaacc", side: "#dc749f", shadow: "#e58ab2", ink: "#431934" },
  lagoon: { face: "#71dfcb", side: "#3eafab", shadow: "#55c2b4", ink: "#0b3036" },
  moon: { face: "#bacbe1", side: "#8599bf", shadow: "#9badca", ink: "#15213d" },
};

export const gazeVariants = {
  shape: { default: "round", choices: ["round", "cushion", "pebble"] },
  eyes: { default: "dots", choices: ["dots", "tall", "arches"] },
  spacing: { default: "regular", choices: ["close", "regular", "wide"] },
};

export const gazeMotion: AvatarDefinition["motion"] = {
  bodyPivot: [50, 50],
  expressions: {
    happy: { mouthOpacity: 1 }, focused: { smile: 0.64, mouthOpacity: 1 },
    curious: { mouthOpacity: 1 }, concerned: { mouthOpacity: 1 },
  },
  states: {
    idle: { mouthOpacity: 0 }, queued: { stretch: 0.89, mouthOpacity: 0 },
    waiting: { gazeX: -6, gazeY: -4, mouthOpacity: 0 }, attention: { eyes: 1.22 },
    blocked: { stretch: 0.88 }, unknown: { mouthOpacity: 0 },
  },
};

function eyeShape(eyes: string, x: number, y: number, compact: boolean, depth: boolean) {
  if (eyes === "arches") return compact
    ? `M${x - 7} ${y + 4}q0 -14 7 -14t7 14h-5q-2 -13 -4 0z`
    : `M${x - 6} ${y + 3}c0 -12 12 -12 12 0q-1.8 3 -3.5 0q-2.5 -10 -5 0q-1.7 3 -3.5 0z`;
  const tall = eyes === "tall";
  const rx = (tall ? 4 : 5.3) + (compact ? 1.6 : 0) - (depth ? 0.7 : 0);
  const ry = (tall ? 7.4 : 5.3) + (compact ? 1.5 : 0);
  // Grow the tall variant upwards, leaving room for the jaw at full attention.
  const top = y - ry - (tall ? 2.5 : 0);
  return `M${x} ${top}a${rx} ${ry} 0 1 1 0 ${2 * ry}a${rx} ${ry} 0 1 1 0 ${-2 * ry}z`;
}

export function gazeEye(side: "left" | "right", depth: boolean): AvatarPart {
  const direction = side === "left" ? -1 : 1;
  const center = depth ? 45.5 : 50;
  const y = 52 + direction * (depth ? -1 : 1);
  const paths: AvatarPart["paths"] = [];
  for (const [spacing, distance] of Object.entries({ close: 10, regular: 13, wide: 16 })) {
    const x = center + direction * (distance - (depth ? 1.5 : 0));
    for (const eyes of gazeVariants.eyes.choices) {
      const when = { eyes, spacing };
      if (depth) paths.push({ when, fill: "shadow", d: eyeShape(eyes, x + 0.5, y + 1.9, false, depth) });
      paths.push({ when, fill: "ink", d: eyeShape(eyes, x, y, false, depth), compact: eyeShape(eyes, x, y, true, depth) });
    }
  }
  return { id: `${side}-eye`, pivot: [center + direction * 12, y], motion: { role: "eye", body: 0.8 }, paths };
}

export function gazeMouth(x: number): AvatarPart {
  return {
    id: "mouth", pivot: [x, 68], motion: { role: "mouth", temporary: true, body: 0.8, gaze: 0.45, jawScale: 0.9 },
    paths: [{
      fill: "ink",
      d: `M${x - 10} 64q5 4 10 4q5 0 10 -4q0 9 -10 9q-10 0 -10 -9z`,
      frown: `M${x - 10} 71q0 -10 10 -10q10 0 10 10q-5 -4 -10 -4q-5 0 -10 4z`,
      compact: `M${x - 12} 64q6 4 12 4q6 0 12 -4q0 11 -12 11q-12 0 -12 -11z`,
      compactFrown: `M${x - 12} 72q0 -11 12 -11q12 0 12 11q-6 -4 -12 -4q-6 0 -12 4z`,
    }],
  };
}
