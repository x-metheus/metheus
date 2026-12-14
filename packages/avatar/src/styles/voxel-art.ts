import { loadDefinition } from "../definition";

// DiceBear Voxel Art v11.2.0 (CC0), redrawn around the waist and neck joints.
// Blink the whole socket. Let only the inset pupil travel across the white.
function eye(side: string) {
  return {
    id: `${side}-eye`, pivot: [0, 0], parent: { part: "head", anchor: side },
    motion: { role: "eye", gaze: 0.15 },
    paths: [
      { when: { eyes: "stepped" }, fill: "white", d: "M-6 -8H6V-5H9V5H6V8H-6V5H-9V-5H-6Z", compact: "M-11 -9H11V9H-11Z" },
      { when: { eyes: "wide" }, fill: "white", d: "M-11 -6H11V6H-11Z", compact: "M-12 -7H12V7H-12Z" },
      { when: { eyes: "tall" }, fill: "white", d: "M-8 -9H8V9H-8Z", compact: "M-9 -11H9V11H-9Z" },
    ],
  };
}

function pupil(side: string) {
  return {
    id: `${side}-pupil`, pivot: [0, 0], parent: { part: "head", anchor: side },
    motion: { role: "eye", gaze: 0.46 },
    paths: [
      { fill: "ink", d: "M-4.5 -5H4.5V5H-4.5Z", compact: "M-6 -6H6V6H-6Z" },
      { fill: "white", d: "M0 -3H3V0H0Z", compact: "M0 -3H1V-2H0Z" },
    ],
  };
}

export const voxelArt = loadDefinition({
  version: 1, id: "voxel-art", name: "Voxel Art", canvas: 140, origin: [-6, -9],
  motion: {
    states: {
      working: { eyes: 1, smile: 0.65 },
      waiting: { gazeX: -5, lean: -11, eyes: 0.66 },
      attention: { eyes: 1.22, scale: 1.08 },
      sleeping: { eyes: 0.29 },
    },
  },
  defaultPalette: "honey",
  palettes: {
    honey: { skin: "#9c5e36", shade: "#6e381e", cheek: "#c38760", hair: "#ad775a", beard: "#ad775a", crown: "#d5b39c", lock: "#805139", shirt: "#fab005", stripe: "#ffe392", seam: "#bf7406", denim: "#3b5b8c", boot: "#1971c2", sole: "#163960", white: "#fffdf8", ink: "#231308" },
    lagoon: { skin: "#f4bd86", shade: "#cb8158", cheek: "#ffdbc0", hair: "#265577", beard: "#658ba4", crown: "#5b8cac", lock: "#163459", shirt: "#29b7ae", stripe: "#a6f7da", seam: "#067675", denim: "#6b5592", boot: "#33476b", sole: "#192a4a", white: "#fffdf2", ink: "#261938" },
    orchid: { skin: "#b87b59", shade: "#85462f", cheek: "#e2a582", hair: "#6e416e", beard: "#b3798d", crown: "#b67eac", lock: "#4b2959", shirt: "#b496ef", stripe: "#f9d2f8", seam: "#7956b8", denim: "#466083", boot: "#ce558b", sole: "#763f69", white: "#fff8fe", ink: "#23152e" },
    pine: { skin: "#e1a077", shade: "#b46b49", cheek: "#ffc3a2", hair: "#583f35", beard: "#b47755", crown: "#926d5b", lock: "#342a2b", shirt: "#48a686", stripe: "#c9ef8a", seam: "#206550", denim: "#2e5563", boot: "#d38830", sole: "#794422", white: "#fcfff8", ink: "#1d1928" },
    poppy: { skin: "#ffd4ab", shade: "#df9678", cheek: "#ffeaca", hair: "#ac452d", beard: "#d47149", crown: "#e08456", lock: "#732c26", shirt: "#ed5157", stripe: "#ffc18b", seam: "#a12d4a", denim: "#52598a", boot: "#795699", sole: "#3b345c", white: "#fffcf3", ink: "#371425" },
    frost: { skin: "#955943", shade: "#683625", cheek: "#c8876b", hair: "#dedbdb", beard: "#cebdb3", crown: "#fff3e4", lock: "#a5969f", shirt: "#73c7f6", stripe: "#d4f6ff", seam: "#3979c9", denim: "#434569", boot: "#674ca5", sole: "#302954", white: "#fffcff", ink: "#160c18" },
    apricot: { skin: "#d69163", shade: "#a15c3c", cheek: "#f7b98f", hair: "#403451", beard: "#a07470", crown: "#75688b", lock: "#29233a", shirt: "#fd8764", stripe: "#ffe28f", seam: "#c34442", denim: "#27526c", boot: "#287f95", sole: "#163e59", white: "#fffaf5", ink: "#291428" },
    blueberry: { skin: "#f5b097", shade: "#c47664", cheek: "#ffd2af", hair: "#d89639", beard: "#ecac5b", crown: "#ffe499", lock: "#99542d", shirt: "#556dde", stripe: "#b4dfff", seam: "#37328d", denim: "#30405d", boot: "#e36d56", sole: "#7c3444", white: "#fffafd", ink: "#2e1a34" },
  },
  contrast: [["ink", "skin"], ["ink", "white"], ["ink", "beard"]],
  variants: {
    hair: { default: "sweep", choices: ["sweep", "crest", "bob"] },
    outfit: { default: "stripes", choices: ["stripes", "overalls", "jacket"] },
    eyes: { default: "stepped", choices: ["stepped", "wide", "tall"] },
  },
  parts: [
    {
      id: "base", fixed: true, pivot: [60, 125], anchors: { waist: [60, 106] },
      paths: [
        { fill: "sole", d: "M41 101H84V113L77 119H41Z" },
        { fill: "denim", d: "M41 100H57V120H41ZM62 100H78V120H62Z" },
        { fill: "sole", d: "M39 119L47 113H63V119L55 125H39ZM60 119L68 113H85V119L77 125H60Z" },
        { fill: "boot", d: "M39 119H55V125H39ZM60 119H77V125H60Z" },
        { fill: "denim", d: "M39 119L42 116H58L55 119ZM60 119L63 116H80L77 119Z" },
      ],
    },
    {
      id: "chest", parent: { part: "base", anchor: "waist" }, pivot: [60, 106], anchors: { neck: [60, 82] },
      motion: { role: "body", body: 0.62 },
      paths: [
        { fill: "shade", d: "M30 98H93V105L86 111H79V108H38V111H30Z" },
        { fill: "skin", d: "M30 99H39V111H30ZM80 99H89V111H80Z" },
        { fill: "seam", d: "M30 85L39 78H95V97L88 103H30Z" },
        { fill: "shirt", d: "M30 85H89V103H30Z" },
        { fill: "seam", d: "M38 84H86V104L79 110H38Z" },
        { fill: "shirt", d: "M39 83H79V110H39Z" },
        { when: { outfit: "stripes" }, fill: "stripe", d: "M30 92H89V96H30ZM39 100H79V104H39Z", compact: "M30 94H89V101H30Z" },
        { when: { outfit: "overalls" }, fill: "denim", d: "M44 84H50V94H68V84H74V99H79V110H39V99H44Z" },
        { when: { outfit: "overalls" }, fill: "stripe", d: "M45 94H49V98H45ZM69 94H73V98H69Z", compact: "M54 98H64V105H54Z" },
        { when: { outfit: "jacket" }, fill: "seam", d: "M45 84H73V94H68V110H50V94H45Z" },
        { when: { outfit: "jacket" }, fill: "stripe", d: "M51 84H67V93H64V110H54V93H51ZM30 98H38V103H30ZM80 98H89V103H80Z" },
      ],
    },
    {
      id: "head", parent: { part: "chest", anchor: "neck", follow: 0.65 }, pivot: [60, 82],
      anchors: { left: [41, 55], right: [77, 55], mouth: [59, 75] },
      spring: { frequency: 3.6, damping: 0.72, strength: 0.7 },
      paths: [
        { fill: "shade", d: "M25 30L37 20H105V77L93 87H25Z" },
        { fill: "skin", d: "M25 30H93V87H25ZM94 54H100V65H94ZM21 54H26V65H21Z" },
        { fill: "cheek", d: "M94 54L98 51H104L100 54ZM32 66H36V69H32ZM82 66H86V69H82ZM55 62L58 60H64L61 62Z" },
        { fill: "shade", d: "M61 62L64 60V68L61 70ZM55 70H61V71H55Z" },
        { when: { hair: "sweep" }, fill: "beard", d: "M29 70H89V87H29Z" },
        { when: { hair: "sweep" }, fill: "hair", d: "M28 32H56V43H28ZM71 39H86V42H71Z" },
        { when: { hair: "sweep" }, fill: "lock", d: "M56 32H60V40L56 43ZM20 25L34 14H109V22L95 34H20Z" },
        { when: { hair: "sweep" }, fill: "hair", d: "M20 25H95V34H20Z" },
        { when: { hair: "sweep" }, fill: "crown", d: "M20 25L34 14H109L95 25Z" },
        { when: { hair: "crest" }, fill: "lock", d: "M24 30L36 20H106V36L94 46H88V37H24Z" },
        { when: { hair: "crest" }, fill: "crown", d: "M24 30L36 20H106L94 30Z" },
        { when: { hair: "crest" }, fill: "lock", d: "M36 24L48 14H96V20L84 30H36Z" },
        { when: { hair: "crest" }, fill: "hair", d: "M24 30H94V46H88V37H31V46H24ZM36 24H84V31H36Z" },
        { when: { hair: "crest" }, fill: "crown", d: "M36 24L48 14H96L84 24Z" },
        { when: { hair: "crest" }, fill: "lock", d: "M73 18L85 9V15L73 24Z" },
        { when: { hair: "crest" }, fill: "hair", d: "M47 18H73V24H47Z" },
        { when: { hair: "crest" }, fill: "crown", d: "M47 18L59 9H85L73 18Z" },
        { when: { hair: "bob" }, fill: "lock", d: "M18 27L32 16H112V76L98 87H89V40H18Z" },
        { when: { hair: "bob" }, fill: "hair", d: "M18 27H98V87H89V40H67V35H54V40H29V87H18Z" },
        { when: { hair: "bob" }, fill: "crown", d: "M18 27L32 16H112L98 27Z" },
      ],
    },
    eye("left"), eye("right"), pupil("left"), pupil("right"),
    {
      id: "mouth", parent: { part: "head", anchor: "mouth" }, pivot: [0, 0], motion: { role: "mouth", gaze: 0.18, jawScale: 0.86 },
      paths: [{ fill: "ink", d: "M-11 -3H-7V0H7V-3H11V1H7V4H-7V1H-11Z", frown: "M-11 0H-7V-3H7V0H11V4H7V1H-7V4H-11Z",
        compact: "M-13 -5H-8V-1H8V-5H13V2H8V5H-8V2H-13Z", compactFrown: "M-13 -1H-8V-5H8V-1H13V5H8V2H-8V5H-13Z" }],
    },
  ],
});
