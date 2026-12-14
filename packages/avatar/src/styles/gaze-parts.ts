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

// At the neutral end of the morph the lips coincide, leaving no visible ink.
// The jaw rounds the open contour while the smile adjusts its curvature.
export const faceMotion: AvatarDefinition["motion"] = {
  expressions: {
    neutral: { smile: 1 }, happy: { smile: 0.32 }, focused: { smile: 0.12 },
    curious: { smile: -0.16 }, concerned: { smile: -0.85 },
  },
  states: {
    waiting: { gazeX: -6, gazeY: -4 }, attention: { eyes: 1.22 },
    queued: { stretch: 0.89 }, blocked: { stretch: 0.88 },
    replying: { smile: 0, jaw: 0.5 }, sleeping: { smile: -0.12 },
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
  return { id: `${side}-eye`, pivot: [center + direction * 12, y], motion: { role: "eye" }, paths };
}

export function gazeMouth(x: number): AvatarPart {
  return {
    id: "mouth", pivot: [x, 68], motion: { role: "mouth", body: 0.75, gaze: 0.45 },
    paths: [{
      fill: "ink",
      d: `M${x - 10} 62q5 8 10 8q5 0 10 -8q-5 8 -10 8q-5 0 -10 -8z`,
      frown: `M${x - 10} 71q0 -11 10 -11q10 0 10 11q0 3 -10 2q-10 1 -10 -2z`,
      compact: `M${x - 12} 62q6 8 12 8q6 0 12 -8q-6 8 -12 8q-6 0 -12 -8z`,
      compactFrown: `M${x - 12} 72q0 -13 12 -13q12 0 12 13q0 4 -12 3q-12 1 -12 -3z`,
    }],
  };
}
