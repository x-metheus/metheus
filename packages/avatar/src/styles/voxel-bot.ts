import { loadDefinition } from "../definition";

// DiceBear Voxel Bot v11.2.0 (CC0). The screen travels with the casing,
// while the antenna rotates about its socket in the top plane.
function eye(side: string) {
  return {
    id: `${side}-eye`, pivot: [0, 0], parent: { part: "head", anchor: side }, motion: { role: "eye", gaze: 0.68 },
    paths: [{ fill: "ink", d: "M-2 -6H2V-2H6V2H2V6H-2V2H-6V-2H-2Z", compact: "M-4 -7H4V-4H8V4H4V7H-4V4H-8V-4H-4Z" }],
  };
}

export const voxelBot = loadDefinition({
  version: 1, id: "voxel-bot", name: "Voxel Bot", canvas: 140, origin: [-6, -9],
  motion: {
    states: {
      working: { eyes: 1, smile: 0.75 },
      waiting: { gazeX: -5, lean: -9, eyes: 0.72 },
      attention: { eyes: 1.32, scale: 1.07 },
      sleeping: { eyes: 0.32 },
    },
  },
  defaultPalette: "sky",
  palettes: {
    sky: { shell: "#74c0fc", top: "#b2dfff", side: "#478bc5", joint: "#4e5d6c", steel: "#8a9aa9", shadow: "#253645", screen: "#211016", ink: "#69ed92", glow: "#c3ffd3" },
    citrus: { shell: "#ffc240", top: "#ffe5a1", side: "#cf7421", joint: "#694d50", steel: "#ac8073", shadow: "#422e36", screen: "#302034", ink: "#8bfbfa", glow: "#d4ffff" },
    rose: { shell: "#ff88ac", top: "#ffd1d9", side: "#c74575", joint: "#6c5074", steel: "#ac8bc0", shadow: "#40294b", screen: "#2c1630", ink: "#fff087", glow: "#fffbd2" },
    sage: { shell: "#9cc88a", top: "#d4efab", side: "#4e8f70", joint: "#425a62", steel: "#819c91", shadow: "#253e48", screen: "#142c38", ink: "#ffb789", glow: "#ffe2c9" },
    violet: { shell: "#af98ff", top: "#e0d2ff", side: "#7456bb", joint: "#554f77", steel: "#9592c7", shadow: "#322e52", screen: "#1e173d", ink: "#fdb0ed", glow: "#ffe0f6" },
    ceramic: { shell: "#dae7ef", top: "#f6fcff", side: "#96adc4", joint: "#5f728e", steel: "#aebed1", shadow: "#304058", screen: "#132442", ink: "#68e4ff", glow: "#d5fbff" },
    ember: { shell: "#fb7452", top: "#ffb987", side: "#b13d36", joint: "#635065", steel: "#a58c96", shadow: "#363345", screen: "#291b30", ink: "#ffde74", glow: "#fff5c4" },
    lagoon: { shell: "#43c7ba", top: "#adf6e0", side: "#247f8b", joint: "#435575", steel: "#879cbd", shadow: "#263558", screen: "#12213a", ink: "#c5ff83", glow: "#edffd9" },
  },
  contrast: [["ink", "screen"]],
  variants: {
    head: { default: "cube", choices: ["cube", "bevel", "headphones"] },
    antenna: { default: "array", choices: ["array", "mast", "fork"] },
    panel: { default: "inset", choices: ["inset", "visor", "octagon"] },
    body: { default: "box", choices: ["box", "vents", "armor"] },
  },
  parts: [
    {
      id: "base", fixed: true, pivot: [60, 125], anchors: { waist: [60, 106] },
      paths: [
        { fill: "shadow", d: "M43 96H61V113L54 119H43ZM65 96H83V113L76 119H65Z" },
        { fill: "joint", d: "M43 96H54V119H43ZM65 96H76V119H65Z" },
        { fill: "shadow", d: "M35 119L43 113H64V119L56 125H35ZM61 119L69 113H90V119L82 125H61Z" },
        { fill: "steel", d: "M35 119L43 113H64L56 119ZM61 119L69 113H90L82 119Z" },
        { fill: "joint", d: "M35 119H56V125H35ZM61 119H82V125H61Z" },
      ],
    },
    {
      id: "chest", pivot: [60, 106], parent: { part: "base", anchor: "waist" }, anchors: { neck: [60, 82] },
      motion: { role: "body", body: 0.55 },
      paths: [
        { fill: "joint", d: "M29 102H39V114H36V108H32V114H29ZM80 102H90V114H87V108H83V114H80Z", compact: "M29 102H39V114H29ZM80 102H90V114H80Z" },
        { fill: "shadow", d: "M90 103L96 98V109L90 114Z" },
        { fill: "side", d: "M29 86L36 81H96V100L90 105H29Z" },
        { fill: "shell", d: "M29 86H90V105H29Z" },
        { fill: "side", d: "M38 85L46 79H89V101L81 107H38Z" },
        { fill: "top", d: "M38 85L46 79H89L81 85Z" },
        { fill: "shell", d: "M38 85H81V107H38Z" },
        { when: { body: "vents" }, fill: "joint", d: "M46 91H73V95H46ZM46 98H73V102H46Z", compact: "M45 92H74V101H45Z" },
        { when: { body: "armor" }, fill: "steel", d: "M24 86H38V100H24ZM81 86H95V100H81ZM49 85H70V95H66V101H53V95H49Z" },
        { when: { body: "armor" }, fill: "joint", d: "M24 90H38V101H24ZM81 90H95V101H81ZM53 85H66V96H53Z" },
        { fill: "shadow", d: "M52 73H74V80L69 84H52Z" },
        { fill: "joint", d: "M52 73H69V84H52Z" },
      ],
    },
    {
      id: "head", parent: { part: "chest", anchor: "neck", follow: 0.75 }, pivot: [60, 82],
      anchors: { socket: [64, 26], left: [43, 50], right: [75, 50], mouth: [59, 64] },
      spring: { frequency: 4.1, damping: 0.68, strength: 0.7 },
      paths: [
        { fill: "side", d: "M24 29L36 20H106V71L94 80H24Z" },
        { fill: "top", d: "M24 29L36 20H106L94 29Z" },
        { fill: "shell", d: "M24 29H94V80H24Z" },
        { when: { head: "cube" }, fill: "joint", d: "M21 49H24V61H21ZM96 49H101V61H96Z" },
        { when: { head: "cube" }, fill: "steel", d: "M96 49L101 45H106L101 49Z" },
        { when: { head: "cube" }, fill: "shadow", d: "M101 49L106 45V57L101 61Z" },
        { when: { head: "bevel" }, fill: "top", d: "M19 36L28 29H94L89 36ZM94 36L103 29H111L102 36Z" },
        { when: { head: "bevel" }, fill: "side", d: "M19 36H102L111 29V65L102 72H19Z" },
        { when: { head: "bevel" }, fill: "shell", d: "M19 36H96V72H19Z" },
        { when: { head: "headphones" }, fill: "shadow", d: "M14 44L22 38H24V69H14ZM90 44L98 38H113V63L105 69H90Z" },
        { when: { head: "headphones" }, fill: "joint", d: "M14 44H26V69H14ZM90 44H105V69H90Z" },
        { when: { head: "headphones" }, fill: "steel", d: "M90 44L98 38H113L105 44ZM95 49H101V64H95ZM14 44L22 38H26V44Z" },
        { when: { panel: "inset" }, fill: "screen", d: "M32 35H86V38H89V71H86V74H32V71H29V38H32Z", compact: "M28 34H90V75H28Z" },
        { when: { panel: "visor" }, fill: "screen", d: "M26 37H90V61H80V75H38V61H26Z", compact: "M25 35H92V61H81V75H37V61H25Z" },
        { when: { panel: "octagon" }, fill: "screen", d: "M41 32H77L89 44V66L78 77H40L29 66V44Z" },
      ],
    },
    {
      id: "antenna", parent: { part: "head", anchor: "socket" }, pivot: [0, 0],
      spring: { frequency: 3.4, damping: 0.58, strength: 1.15 },
      paths: [
        { when: { antenna: "array" }, fill: "shadow", d: "M-18 -6L-15 -9H19V-3L16 0H-18Z" },
        { when: { antenna: "array" }, fill: "joint", d: "M-18 -6H16V0H-18Z" },
        { when: { antenna: "array" }, fill: "joint", d: "M-9 -11L-6 -13V-8L-9 -6ZM2 -11L5 -13V-8L2 -6ZM13 -11L16 -13V-8L13 -6Z" },
        { when: { antenna: "array" }, fill: "ink", d: "M-16 -11H-9V-6H-16ZM-5 -11H2V-6H-5ZM6 -11H13V-6H6Z" },
        { when: { antenna: "array" }, fill: "glow", d: "M-16 -11L-13 -13H-6L-9 -11ZM-5 -11L-2 -13H5L2 -11ZM6 -11L9 -13H16L13 -11Z" },
        { when: { antenna: "mast" }, fill: "joint", d: "M-9 -5H-3V-13H3V-5H9V0H-9Z" },
        { when: { antenna: "mast" }, fill: "shadow", d: "M-6 -10V-17L-3 -19H9V-12L6 -10Z" },
        { when: { antenna: "mast" }, fill: "ink", d: "M-6 -17H6V-10H-6Z" },
        { when: { antenna: "mast" }, fill: "glow", d: "M-6 -17L-3 -19H9L6 -17Z" },
        { when: { antenna: "fork" }, fill: "joint", d: "M-17 -12H-11V-6H11V-12H17V-3H7V0H-7V-3H-17Z" },
        { when: { antenna: "fork" }, fill: "shadow", d: "M-9 -16L-6 -18V-12L-9 -10ZM19 -16L22 -18V-12L19 -10Z" },
        { when: { antenna: "fork" }, fill: "ink", d: "M-19 -16H-9V-10H-19ZM9 -16H19V-10H9Z" },
        { when: { antenna: "fork" }, fill: "glow", d: "M-19 -16L-16 -18H-6L-9 -16ZM9 -16L12 -18H22L19 -16Z" },
      ],
    },
    eye("left"), eye("right"),
    {
      id: "mouth", parent: { part: "head", anchor: "mouth" }, pivot: [0, 0], motion: { role: "mouth", gaze: 0.16, jawScale: 0.68 },
      paths: [{ fill: "ink", d: "M-12 -3H-8V1H-12ZM-8 1H-4V5H-8ZM-4 -3H4V1H-4ZM4 1H8V5H4ZM8 -3H12V1H8Z",
        frown: "M-12 0H-8V4H-12ZM-8 -3H-4V1H-8ZM-4 -3H4V1H-4ZM4 -3H8V1H4ZM8 0H12V4H8Z",
        compact: "M-13 -4H-8V-1H8V-4H13V2H8V5H-8V2H-13Z", compactFrown: "M-13 -1H-8V-4H8V-1H13V5H8V2H-8V5H-13Z" }],
    },
  ],
});
