import { z } from "zod";
import { avatarEmotions, avatarStates } from "./frame";

const expression = z.strictObject({
  smile: z.number().min(-1).max(1).optional(),
  jaw: z.number().min(0).max(1).optional(),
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
const paint = { fill: id, stroke: id.optional() };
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
  palettes: z.record(id, z.record(id, z.string().regex(/^#[0-9a-fA-F]{6}$/))),
  motion: z.strictObject({
    expressions: z.partialRecord(z.enum(avatarEmotions), expression).optional(),
    states: z.partialRecord(z.enum(avatarStates), state).optional(),
    transitions: z.strictObject({ ordinary: z.number().positive(), attention: z.number().positive() }).optional(),
  }).optional(),
  parts: z.array(z.strictObject({
    id,
    fixed: z.boolean().optional(),
    motion: z.strictObject({
      role: z.enum(["eye", "mouth", "body"]),
      body: z.number().optional(), gaze: z.number().optional(),
      pixel: z.number().positive().optional(),
    }).optional(),
    pivot: z.tuple([z.number(), z.number()]),
    paths: z.array(path).min(1),
  })).min(1),
});

export const avatarJsonSchema = () => z.toJSONSchema(definitionSchema);
