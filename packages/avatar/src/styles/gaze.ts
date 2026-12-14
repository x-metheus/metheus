import { loadDefinition } from "../definition";
import { gazeEye, gazeMotion, gazeMouth, gazePalettes, gazeVariants } from "./gaze-parts";

export const gaze = loadDefinition({
  version: 1, id: "gaze", name: "Gaze", canvas: 100,
  defaultPalette: "leaf",
  palettes: Object.fromEntries(Object.entries(gazePalettes).map(([name, { face, ink }]) => [name, { face, ink }])),
  contrast: [["ink", "face"]], variants: gazeVariants, motion: gazeMotion,
  parts: [
    {
      id: "orb", pivot: [50, 50], motion: { role: "body", body: 0.8 },
      paths: [
        { when: { shape: "round" }, fill: "face", d: "M50 16a34 34 0 1 1 0 68a34 34 0 1 1 0-68z" },
        { when: { shape: "cushion" }, fill: "face", d: "M51 15C80 17 86 24 84 53S76 87 47 85S13 75 16 46S22 13 51 15Z" },
        { when: { shape: "pebble" }, fill: "face", d: "M56 15C74 15 88 43 85 60S68 85 48 85S13 75 14 58S36 15 56 15Z" },
      ],
    },
    gazeEye("left", false), gazeEye("right", false), gazeMouth(50),
  ],
});
