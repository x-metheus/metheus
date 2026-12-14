import { z } from "zod";
import { hexColor } from "./contrast";

const id = z.string().regex(/^[a-z][a-z0-9-]*$/);
const paint = {
  fill: id,
  stroke: id.optional(),
  when: z.record(id, id).optional(),
  // A simplified silhouette replaces fine outlines at small sizes.
  compact: z.string().min(1).optional(),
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
    pivot: z.tuple([z.number(), z.number()]),
    paths: z.array(path).min(1),
  })).min(1),
});

export const avatarJsonSchema = () => z.toJSONSchema(definitionSchema);
