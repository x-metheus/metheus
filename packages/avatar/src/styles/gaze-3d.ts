import { loadDefinition } from "../definition";
import { gazeEye, gazeMotion, gazeMouth, gazePalettes, gazeVariants } from "./gaze-parts";

export const gaze3d = loadDefinition({
  version: 1, id: "gaze-3d", name: "Gaze 3D", canvas: 100,
  defaultPalette: "leaf", palettes: gazePalettes,
  contrast: [["ink", "face"], ["ink", "shadow"], ["ink", "side"]], variants: gazeVariants, motion: gazeMotion,
  parts: [
    {
      // Each pair shares a contour on the left. The visible rim and front turn together.
      id: "orb", pivot: [50, 50], motion: { role: "body", body: 0.8 },
      paths: [
        { when: { shape: "round" }, fill: "side", d: "M43 15L51 14C94 10 100 80 57 85L49 86Z" },
        { when: { shape: "round" }, fill: "face", d: "M43 15a30 35.6 -5 1 1 6 71a30 35.6 -5 1 1 -6 -71Z" },
        { when: { shape: "cushion" }, fill: "side", d: "M42 16L53 15C79 13 84 19 86 47S86 82 59 84L48 85Z" },
        { when: { shape: "cushion" }, fill: "face", d: "M42 16C68 14 74 20 76 48S74 83 48 85S16 81 14 53S16 18 42 16Z" },
        { when: { shape: "pebble" }, fill: "side", d: "M41 15L51 14C71 12 90 42 89 58S80 84 56 85L46 86Z" },
        { when: { shape: "pebble" }, fill: "face", d: "M41 15C61 13 80 43 79 59S70 85 46 86S13 77 13 61S23 17 41 15Z" },
      ],
    },
    gazeEye("left", true), gazeEye("right", true), gazeMouth(45.5),
  ],
});
