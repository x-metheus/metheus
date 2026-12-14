import { loadDefinition, type AvatarPart } from "../definition";
import { faceMotion } from "./gaze-parts";

function eye(side: "left" | "right"): AvatarPart {
  const direction = side === "left" ? -1 : 1;
  const y = 35 - direction * 3;
  const paths: AvatarPart["paths"] = [];
  for (const [spacing, distance] of Object.entries({ close: 12, regular: 15, wide: 18 })) {
    const x = 46 + direction * distance;
    const tip = x - direction * 7;
    // Inward chevrons redrawn from the reference's CC0 pinched eyes.
    paths.push(
      { when: { spacing, eyes: "pinch" }, fill: "ink",
        d: `M${tip} ${y}c0 -4 ${direction * 15} -11 ${direction * 14} -8s${-direction * 8} 6 ${-direction * 8} 8s${direction * 7} 5 ${direction * 8} 8s${-direction * 14} -4 ${-direction * 14} -8z`,
        compact: `M${tip} ${y - 3}l${direction * 12} -7v7l${-direction * 5} 3l${direction * 5} 3v7l${-direction * 12} -7z` },
      { when: { spacing, eyes: "drops" }, fill: "ink",
        d: `M${x} ${y - 9}c7 -1 10 17 2 18s-10 -17 -2 -18z`,
        compact: `M${x} ${y - 10}a7 10 0 1 1 0 20a7 10 0 1 1 0 -20z` },
      { when: { spacing, eyes: "crescent" }, fill: "ink",
        d: `M${x - 8} ${y + 4}q1 -18 13 -13q4 2 3 8q-1 3 -4 0q-4 -7 -8 5q-2 5 -4 0z`,
        compact: `M${x - 8} ${y + 7}q0 -16 9 -16q7 0 7 12h-6q-2 -14 -4 4z` },
    );
  }
  return { id: `${side}-eye`, pivot: [46 + direction * 15, y], motion: { role: "eye", body: 0.85, gaze: 0.85 }, paths };
}

// Draw letters as closed outlines so the same identity works without fonts.
// Fold each outline into the center of the opening mouth as the expression changes.
const initials = {
  m: "M44 77L40 59L45 58L52 66L55 56L60 55L64 73L59 74L57 64L54 73L50 74L46 67L48 76Z",
  w: "M40 59L45 58L50 69L51 57L55 56L60 67L60 55L65 54L64 73L58 74L54 65L53 75L47 76Z",
  u: "M41 59L46 58L48 69L51 71L55 70L57 68L55 56L60 55L63 68L60 73L51 76L44 73Z",
};
const letters = Object.entries(initials).map(([initial, d]) => ({
  when: { initial }, fill: "ink", d,
  // Collapse before the lips fully open. The face-colored inset covers the folded outline.
  frown: d.replace(/(\d+) (\d+)/g, (_, x, y) => `${53 - (x - 53) / 2} ${66 - (y - 66) / 2}`),
}));

export const initialFace = loadDefinition({
  version: 1, id: "initial-face", name: "Initial Face", canvas: 100,
  defaultPalette: "lime",
  palettes: {
    lime: { face: "#e2f299", ink: "#28321b" },
    apricot: { face: "#ffbd91", ink: "#412024" },
    mint: { face: "#98edd3", ink: "#133e36" },
    periwinkle: { face: "#b9c3fd", ink: "#241e48" },
    petal: { face: "#ffc6e0", ink: "#532441" },
    butter: { face: "#ffd968", ink: "#402500" },
    glacier: { face: "#aff1fa", ink: "#1c3451" },
    orchid: { face: "#e4b5f6", ink: "#361648" },
  },
  contrast: [["ink", "face"]], motion: faceMotion,
  variants: {
    initial: { default: "m", choices: Object.keys(initials) },
    eyes: { default: "pinch", choices: ["pinch", "drops", "crescent"] },
    spacing: { default: "regular", choices: ["close", "regular", "wide"] },
  },
  parts: [
    { id: "panel", fixed: true, pivot: [50, 50], paths: [{ fill: "face", d: "M50 8a42 42 0 1 1 0 84a42 42 0 1 1 0 -84z" }] },
    eye("left"), eye("right"),
    {
      id: "mouth", pivot: [53, 66], motion: { role: "mouth", body: 0.7, gaze: 0.42 },
      paths: [
        ...letters,
        { fill: "face", d: "M53 66L53 66L53 66L53 66L53 66L53 66Z", frown: "M29 43L77 43L77 76L65 84L41 84L29 76Z" },
        { fill: "ink", d: "M39 58Q46 69 53 69Q60 69 67 58Q60 69 53 69Q46 69 39 58Z",
          frown: "M39 72Q39 55 53 55Q67 55 67 72Q67 75 53 73Q39 75 39 72Z" },
      ],
    },
  ],
});
