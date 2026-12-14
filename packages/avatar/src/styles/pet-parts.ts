import type { AvatarPart } from "../definition";

// Both CC0 studies use the same seated body. Leave room for the paws and
// airborne ear tips outside the original 100-unit artwork.
export const pet = {
  version: 1, canvas: 120, origin: [-10, -12],
  contrast: [["ink", "white"], ["ink", "muzzle"]],
  motion: {
    states: {
      queued: { stretch: 0.88, lift: 1.5 }, working: { smile: 0.64, eyes: 0.95 },
      replying: { eyes: 1.04 }, searching: { scan: 4.6 },
      waiting: { gazeX: -5, gazeY: -2.5, lean: -10, eyes: 0.76 },
      attention: { eyes: 1.15, scale: 1.07 }, blocked: { stretch: 0.88, lift: 2 },
      unknown: { scale: 0.86 },
    },
  },
};

export const petEyes = { default: "round", choices: ["round", "wide", "oval"] };

export function chest(tail: "left" | "right"): AvatarPart {
  return {
    id: "chest", pivot: [50, 98], motion: { role: "body", body: 0.72 },
    anchors: { neck: [50, 70], root: [tail === "left" ? 34 : 66, 91] },
    paths: [
      { fill: "shade", d: "M26 98V85c0-6 3.5-9.6 8.5-11 3.1-.9 4.9-3.5 6-8h19c1.1 4.5 2.9 7.1 6 8 5 1.4 8.5 5 8.5 11v13Z" },
      { fill: "coat", d: "M27 98V85Q27 82 29 80Q50 90 71 80Q73 82 73 85V98Z" },
      { fill: "muzzle", d: "M28 98C28 85 46 85 46 98ZM54 98C54 85 72 85 72 98Z" },
      { fill: "shade", d: "M33 98v-4q1-2 2 0v4zm6 0v-4q1-2 2 0v4zm20 0v-4q1-2 2 0v4zm6 0v-4q1-2 2 0v4z", compact: "M50 98Z" },
    ],
  };
}

export function head(anchors: AvatarPart["anchors"], paths: AvatarPart["paths"]): AvatarPart {
  return {
    id: "head", pivot: [50, 70], parent: { part: "chest", anchor: "neck", follow: 0.62 },
    spring: { frequency: 3.8, damping: 0.7, strength: 0.55 },
    anchors, paths,
  };
}

function eyePair(rx: number, ry: number) {
  const oval = `a${rx} ${ry} 0 1 0 ${2 * rx} 0a${rx} ${ry} 0 1 0 ${-2 * rx} 0Z`;
  return `M${-12 - rx} 0${oval}M${12 - rx} 0${oval}`;
}

export const eyes: AvatarPart = {
  id: "eyes", pivot: [0, 0], parent: { part: "head", anchor: "eyes" }, motion: { role: "eye", gaze: 0 },
  anchors: { center: [0, 0] },
  paths: [{ fill: "white", d: eyePair(9, 9), compact: eyePair(11, 10) }],
};

export const pupils: AvatarPart = {
  // Carry gaze in the shrinking eye's coordinates so a blink closes over the pupils.
  id: "pupils", pivot: [0, 0], parent: { part: "eyes", anchor: "center" },
  motion: { role: "eye", gaze: 0.39 },
  paths: [
    { when: { eyes: "round" }, fill: "ink", d: eyePair(5, 5), compact: eyePair(6, 6) },
    { when: { eyes: "wide" }, fill: "ink", d: eyePair(6, 6), compact: eyePair(7, 7) },
    { when: { eyes: "oval" }, fill: "ink", d: eyePair(4, 6), compact: eyePair(5, 7) },
    { fill: "white", d: "M-15.5 -2a1.7 1.7 0 1 0 3.4 0a1.7 1.7 0 1 0 -3.4 0M8.5 -2a1.7 1.7 0 1 0 3.4 0a1.7 1.7 0 1 0 -3.4 0", compact: "M0 0Z" },
  ],
};
