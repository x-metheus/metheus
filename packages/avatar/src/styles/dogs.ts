import { loadDefinition } from "../definition";
import { chest, eyes, head, pet, petEyes, pupils } from "./pet-parts";

// Articulated from DiceBear Dogs v11.2.0 (CC0), seed Mia.
export const dogs = loadDefinition({
  ...pet, id: "dogs", name: "Dogs", defaultPalette: "chocolate",
  palettes: {
    chocolate: { coat: "#79543f", shade: "#57392f", muzzle: "#e2ae84", white: "#ffffff", ink: "#1e2332" },
    honey: { coat: "#eca956", shade: "#b96736", muzzle: "#ffe4ab", white: "#fffdf7", ink: "#422326" },
    collie: { coat: "#52637c", shade: "#303a54", muzzle: "#e7edf7", white: "#ffffff", ink: "#111b2f" },
    russet: { coat: "#be6543", shade: "#823c2c", muzzle: "#ffdbb5", white: "#fff9ee", ink: "#371c26" },
    oat: { coat: "#e5cda3", shade: "#bc9161", muzzle: "#fff2d7", white: "#ffffff", ink: "#3e2b27" },
    blue: { coat: "#84a8c8", shade: "#4a729b", muzzle: "#d9f1fb", white: "#ffffff", ink: "#152849" },
    truffle: { coat: "#967283", shade: "#69475e", muzzle: "#f6d1cb", white: "#fffafa", ink: "#32182e" },
    sand: { coat: "#ca9270", shade: "#894f40", muzzle: "#ffe8c9", white: "#ffffff", ink: "#3b202a" },
  },
  variants: {
    ears: { default: "tipped", choices: ["tipped", "floppy", "pricked"] },
    pattern: { default: "plain", choices: ["plain", "blaze", "spots"] },
    tail: { default: "saber", choices: ["saber", "plume", "curled"] },
    eyes: { ...petEyes, default: "wide" },
  },
  parts: [
    chest("right"),
    {
      id: "tail", order: -1, pivot: [66, 91], parent: { part: "chest", anchor: "root", follow: 0.36 },
      spring: { frequency: 2.8, damping: 0.44, strength: 1.4 },
      paths: [
        { when: { tail: "saber" }, fill: "coat", d: "M65 97C92 98 101 73 90 57C85 49 75 56 80 64C86 76 80 85 65 85Z" },
        { when: { tail: "saber" }, fill: "muzzle", d: "M94 66Q87 65 83 71L80 64C75 56 85 49 90 57Z" },
        { when: { tail: "plume" }, fill: "coat", d: "M65 96C93 99 102 76 94 57L88 64L86 57Q77 65 79 78L75 74L72 84L65 86Z" },
        { when: { tail: "curled" }, fill: "shade", d: "M65 96C105 98 104 60 84 65C72 68 76 84 85 80Q91 72 87 81Q82 86 65 85Z" },
      ],
    },
    {
      id: "left-ear", pivot: [30, 30], parent: { part: "head", anchor: "left" },
      spring: { frequency: 4.6, damping: 0.56, strength: 1.22 },
      paths: [
        ...["tipped", "pricked"].flatMap(ears => [
          { when: { ears }, fill: "coat", d: "M18 42C21 30 17 16 25 6Q28 2 31 7Q37 19 46 25Z" },
          { when: { ears }, fill: "shade", d: "M24 34Q21 22 28 12Q32 20 40 26Z" },
        ]),
        { when: { ears: "floppy" }, fill: "shade", d: "M40 25C17 14 8 38 8 55C8 73 29 69 30 53Z" },
      ],
    },
    head({ left: [30, 30], right: [70, 30], eyes: [50, 45], mouth: [50, 65] }, [
      { fill: "coat", d: "M17 48a33 29 0 1 0 66 0a33 29 0 1 0 -66 0" },
      { when: { pattern: "blaze" }, fill: "muzzle", d: "M42 20Q50 18 58 20Q49 41 61 57H39Q51 41 42 20Z" },
      { when: { pattern: "spots" }, fill: "shade", d: "M18 42Q21 29 38 22C61 39 31 71 18 53Z" },
      { when: { pattern: "spots" }, fill: "shade", circle: { cx: 70, cy: 59, r: 5 } },
      { fill: "muzzle", d: "M33 63a17 13 0 1 0 34 0a17 13 0 1 0 -34 0" },
      { fill: "ink", d: "M42.86 56.33c0-2.31 3.15-3.15 7.14-3.15s7.14.84 7.14 3.15c0 3.36-4.2 6.09-7.14 6.09s-7.14-2.73-7.14-6.09M49 60H51V65H49Z" },
      { fill: "white", d: "M45 56a2.1 1.16 0 1 0 4.2 0a2.1 1.16 0 1 0 -4.2 0", compact: "M50 56Z" },
    ]),
    {
      id: "right-ear", pivot: [70, 30], parent: { part: "head", anchor: "right" },
      spring: { frequency: 3.25, damping: 0.48, strength: 1.6 },
      paths: [
        { when: { ears: "tipped" }, fill: "shade", d: "M57 20C62 21 75 13 81 20C84 24 83 30 80 33C78 35 76 39 73 39Q71 39 70 36Q66 26 57 20Z" },
        { when: { ears: "floppy" }, fill: "shade", d: "M62 23C83 15 92 38 92 55C92 73 74 69 75 53Q75 34 62 23Z" },
        { when: { ears: "pricked" }, fill: "coat", d: "M82 42C79 30 83 16 75 6Q72 2 69 7Q63 19 54 25Z" },
        { when: { ears: "pricked" }, fill: "shade", d: "M76 34Q79 22 72 12Q68 20 60 26Z" },
      ],
    },
    eyes, pupils,
    {
      id: "mouth", pivot: [0, 0], parent: { part: "head", anchor: "mouth" }, motion: { role: "mouth", gaze: 0, jawScale: 0.9 },
      paths: [{
        fill: "ink", d: "M-11 -1Q-6 3 0 -2Q6 3 11 -1Q8 7 0 2Q-8 7 -11 -1Z",
        frown: "M-11 3Q-6 -4 0 -2Q6 -4 11 3Q8 4 0 1Q-8 4 -11 3Z",
        compact: "M-13 -1Q-6 3 0 -2Q6 3 13 -1Q8 10 0 4Q-8 10 -13 -1Z",
        compactFrown: "M-13 5Q-6 -5 0 -2Q6 -5 13 5Q8 6 0 2Q-8 6 -13 5Z",
      }],
    },
  ],
});
