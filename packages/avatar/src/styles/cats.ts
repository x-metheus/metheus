import { loadDefinition } from "../definition";
import { chest, eyes, head, pet, petEyes, pupils } from "./pet-parts";

// Articulated from DiceBear Cats v11.2.0 (CC0), seed Mia.
export const cats = loadDefinition({
  ...pet, id: "cats", name: "Cats", defaultPalette: "silver",
  contrast: [...pet.contrast, ["nose", "muzzle"]],
  palettes: {
    silver: { coat: "#b0c0d1", shade: "#7489a1", muzzle: "#edf4fc", pink: "#f3afb3", nose: "#cd5168", white: "#ffffff", ink: "#1e293b" },
    marmalade: { coat: "#ffb668", shade: "#cf7438", muzzle: "#fff0d3", pink: "#fa9991", nose: "#c04c51", white: "#fffdfa", ink: "#422431" },
    lilac: { coat: "#b8a6df", shade: "#8065a7", muzzle: "#f1eaff", pink: "#f4a2bf", nose: "#b74570", white: "#ffffff", ink: "#302049" },
    biscuit: { coat: "#ddba91", shade: "#9e7155", muzzle: "#fff0dc", pink: "#f29998", nose: "#b64955", white: "#fffefa", ink: "#452736" },
    smoke: { coat: "#73829a", shade: "#434e68", muzzle: "#cbd7e7", pink: "#f7aec1", nose: "#b83b61", white: "#ffffff", ink: "#141d33" },
    peach: { coat: "#f4a191", shade: "#b95a5a", muzzle: "#ffe4df", pink: "#ffd1c6", nose: "#b6385b", white: "#fffafa", ink: "#492032" },
    willow: { coat: "#90c7be", shade: "#428582", muzzle: "#dff9f3", pink: "#ffaeb3", nose: "#ba4964", white: "#ffffff", ink: "#11343e" },
    cocoa: { coat: "#aa8278", shade: "#68494a", muzzle: "#ffeade", pink: "#ef9e98", nose: "#b24359", white: "#fffefe", ink: "#311d29" },
  },
  variants: {
    ears: { default: "tall", choices: ["tall", "tufted", "rounded"] },
    pattern: { default: "tabby", choices: ["tabby", "blaze", "patch"] },
    tail: { default: "curl", choices: ["curl", "ringed", "bobtail"] },
    eyes: petEyes,
  },
  parts: [
    chest("left"),
    {
      id: "tail", order: -1, pivot: [34, 91], parent: { part: "chest", anchor: "root", follow: 0.45 },
      spring: { frequency: 2.1, damping: 0.51, strength: 1.65 },
      paths: [
        { when: { tail: "curl" }, fill: "shade", d: "M36 96C6 99 0 69 13 54C18 49 25 55 21 61C11 72 19 88 36 86Z" },
        { when: { tail: "ringed" }, fill: "coat", d: "M36 96C15 98 6 83 5 65C4 56 16 56 16 64Q17 87 36 86Z" },
        { when: { tail: "ringed" }, fill: "shade", d: "M5 65C4 56 16 56 16 64ZM6 72L17 70L19 76L8 80ZM12 87L22 81L26 84L18 92Z" },
        { when: { tail: "bobtail" }, fill: "shade", d: "M36 96Q13 98 14 85C15 75 28 75 29 84L36 86Z" },
      ],
    },
    {
      id: "left-ear", pivot: [30, 35], parent: { part: "head", anchor: "left" },
      spring: { frequency: 5.2, damping: 0.52, strength: 1.2 },
      paths: [
        { when: { ears: "tall" }, fill: "coat", d: "M21 46L21 8Q21 3 25 7L47 32Z" },
        { when: { ears: "tall" }, fill: "pink", d: "M24 35L24 13L38 28Z" },
        { when: { ears: "tufted" }, fill: "coat", d: "M22 46L15 29L19 30L14 14L21 17L20 9L47 30Z" },
        { when: { ears: "tufted" }, fill: "pink", d: "M25 35L21 20L38 28Z" },
        { when: { ears: "rounded" }, fill: "coat", d: "M21 45C12 11 29 10 46 33Z" },
        { when: { ears: "rounded" }, fill: "pink", d: "M24 35Q21 16 38 29Z" },
      ],
    },
    {
      id: "right-ear", pivot: [70, 35], parent: { part: "head", anchor: "right" },
      spring: { frequency: 4.4, damping: 0.57, strength: 1.4 },
      paths: [
        { when: { ears: "tall" }, fill: "coat", d: "M79 46L79 8Q79 3 75 7L53 32Z" },
        { when: { ears: "tall" }, fill: "pink", d: "M76 35L76 13L62 28Z" },
        { when: { ears: "tufted" }, fill: "coat", d: "M78 46L85 29L81 30L86 14L79 17L80 9L53 30Z" },
        { when: { ears: "tufted" }, fill: "pink", d: "M75 35L79 20L62 28Z" },
        { when: { ears: "rounded" }, fill: "coat", d: "M79 45C88 11 71 10 54 33Z" },
        { when: { ears: "rounded" }, fill: "pink", d: "M76 35Q79 16 62 29Z" },
      ],
    },
    head({ left: [30, 35], right: [70, 35], eyes: [50, 49], mouth: [50, 66] }, [
      { fill: "coat", d: "M16 52a34 29 0 1 0 68 0a34 29 0 1 0 -68 0" },
      { when: { pattern: "tabby" }, fill: "shade", d: "M41 25L46 24L45 34Q43 38 42 34ZM47 23H53L52 34Q50 39 48 34ZM54 24L59 25L58 34Q57 38 55 34Z" },
      { when: { pattern: "blaze" }, fill: "muzzle", d: "M42 24Q50 22 58 24Q49 40 54 54H46Q51 40 42 24Z" },
      { when: { pattern: "patch" }, fill: "shade", d: "M42 24Q52 43 41 51Q22 61 17 45Q22 28 42 24Z" },
      { fill: "pink", circle: { cx: 28, cy: 57, r: 4.5 } }, { fill: "pink", circle: { cx: 72, cy: 57, r: 4.5 } },
      { fill: "muzzle", d: "M50 58C32 51 28 72 44 72Q50 72 50 70Q50 72 56 72C72 72 68 51 50 58Z" },
      { fill: "nose", d: "M45 59Q50 57 55 59L50 65Z" },
      { fill: "ink", d: "M38 59L10 52V54L38 61ZM37 62H9V64H37ZM38 65L10 69V71L38 67ZM62 59L90 52V54L62 61ZM63 62H91V64H63ZM62 65L90 69V71L62 67Z", compact: "M36 59L6 51V55L36 63ZM36 65L6 69V73L36 69ZM64 59L94 51V55L64 63ZM64 65L94 69V73L64 69Z" },
      { fill: "ink", darkFill: "muzzle", d: "M16 54L10 52V54L16 56ZM17 62H9V64H17ZM21 67L10 69V71L21 69ZM84 54L90 52V54L84 56ZM83 62H91V64H83ZM79 67L90 69V71L79 69Z", compact: "M16 54L6 51V55L16 58ZM20 67L6 69V73L20 71ZM84 54L94 51V55L84 58ZM80 67L94 69V73L80 71Z" },
    ]),
    eyes, pupils,
    {
      id: "mouth", pivot: [0, 0], parent: { part: "head", anchor: "mouth" }, motion: { role: "mouth", gaze: 0 },
      paths: [
        { fill: "ink", d: "M-7 -2Q0 0 7 -2Q7 5 0 5Q-7 5 -7 -2Z", frown: "M-7 3Q0 -8 7 3Q7 5 0 1Q-7 5 -7 3Z",
          compact: "M-9 -2Q0 0 9 -2Q9 6 0 6Q-9 6 -9 -2Z", compactFrown: "M-9 4Q0 -10 9 4Q9 7 0 1Q-9 7 -9 4Z" },
        { fill: "nose", d: "M-4 2Q0 0 4 2Q0 6 -4 2Z", frown: "M-1 0Q0 -1 1 0Q0 -1 -1 0Z", compact: "M0 0Z" },
      ],
    },
  ],
});
