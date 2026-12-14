import { z } from "zod";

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
  parts: z.array(z.strictObject({
    id,
    fixed: z.boolean().optional(),
    pivot: z.tuple([z.number(), z.number()]),
    paths: z.array(path).min(1),
  })).min(1),
});

export const avatarJsonSchema = () => z.toJSONSchema(definitionSchema);
