import { z } from "zod";
import { hexColor } from "./contrast";
import { avatarEmotions, avatarPersonalities, avatarStates } from "./frame";

const expression = z.strictObject({
  smile: z.number().min(-1).max(1).optional(),
  jaw: z.number().min(0).max(1).optional(),
  mouthOpacity: z.number().min(0).max(1).optional(),
  eyes: z.number().positive().optional(),
});
const state = expression.extend({
  emotion: z.enum(avatarEmotions).optional(),
  gazeX: z.number().optional(), gazeY: z.number().optional(),
  lean: z.number().optional(), lift: z.number().optional(),
  scale: z.number().positive().optional(), stretch: z.number().positive().optional(),
  scan: z.number().optional(), bob: z.number().optional(),
});

const id = z.string().regex(/^[a-z][a-z0-9-]*$/);
const paint = {
  fill: id,
  darkFill: id.optional(),
  stroke: id.optional(),
  when: z.record(id, id).optional(),
  // A simplified silhouette replaces fine outlines at small sizes.
  compact: z.string().min(1).optional(),
  // Opposite ends of a smile morph use the same path commands.
  frown: z.string().min(1).optional(),
  compactFrown: z.string().min(1).optional(),
};
const path = z.union([
  z.strictObject({ ...paint, d: z.string().min(1) }),
  z.strictObject({ ...paint, svg: z.string().endsWith(".svg") }),
]);

// Parts are painted in document order, in the same square coordinate space.
export const definitionSchema = z.strictObject({
  version: z.literal(1),
  id,
  name: z.string().trim().min(1),
  canvas: z.number().positive(),
  defaultPalette: id,
  defaultPersonality: z.enum(avatarPersonalities).optional(),
  fixedColors: z.boolean().optional(),
  motion: z.strictObject({
    turnAtSize: z.number().positive().optional(),
    bodyPivot: z.tuple([z.number(), z.number()]).optional(),
    expressions: z.partialRecord(z.enum(avatarEmotions), expression).optional(),
    states: z.partialRecord(z.enum(avatarStates), state).optional(),
    transitions: z.strictObject({ ordinary: z.number().positive(), attention: z.number().positive() }).optional(),
  }).optional(),
  palettes: z.record(id, z.record(id, z.string().regex(hexColor))),
  contrast: z.array(z.tuple([id, id])).default([]),
  variants: z.record(id, z.strictObject({
    default: id,
    choices: z.array(id).min(1),
  })).default({}),
  conflicts: z.array(z.strictObject({
    when: z.record(id, id),
    reason: z.string().trim().min(1),
  })).default([]),
  parts: z.array(z.strictObject({
    id,
    fixed: z.boolean().optional(),
    motion: z.strictObject({
      role: z.enum(["eye", "mouth", "body"]),
      body: z.number().optional(), gaze: z.number().optional(),
      pulse: z.number().min(0).max(0.5).optional(),
      temporary: z.boolean().optional(),
      jawScale: z.number().nonnegative().optional(),
    }).optional(),
    pivot: z.tuple([z.number(), z.number()]),
    paths: z.array(path).min(1),
  })).min(1),
});

export const avatarJsonSchema = () => z.toJSONSchema(definitionSchema);
