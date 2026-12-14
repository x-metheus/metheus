import { parseXml, XmlElement } from "@rgrove/parse-xml";
import { SVGPathData } from "svg-pathdata";
import type { z } from "zod";
import { definitionSchema } from "./schema";

type Source = z.infer<typeof definitionSchema>;
type PartSource = Source["parts"][number];
type Path = Extract<PartSource["paths"][number], { d: string }>;
export type AvatarPart = Omit<PartSource, "paths"> & { paths: Path[] };
export type AvatarDefinition = Omit<Source, "parts"> & { parts: AvatarPart[] };

export class DefinitionError extends Error {
  constructor(readonly diagnostics: string[]) {
    super(diagnostics.join("\n"));
  }
}

// Only geometry crosses this boundary. SVG markup never reaches the host DOM.
function readPath(svg: string) {
  const root = parseXml(svg).root;
  const elements = root?.children.filter(child => child instanceof XmlElement);
  const path = elements?.[0];
  if (root?.name !== "svg" || elements?.length !== 1 || path?.name !== "path" || !path.attributes.d) {
    throw new Error("Expected one path in an SVG document");
  }
  return path.attributes.d;
}

export function loadDefinition(input: unknown, artwork: Readonly<Record<string, string>> = {}): AvatarDefinition {
  const result = definitionSchema.safeParse(input);
  if (!result.success) {
    throw new DefinitionError(result.error.issues.map(issue => `${issue.path.join(".")} ${issue.message}`));
  }
  const { palettes, defaultPalette, parts } = result.data;
  const errors: string[] = [];
  if (!Object.hasOwn(palettes, defaultPalette)) errors.push(`Unknown defaultPalette ${defaultPalette}`);
  const ids = new Set<string>();
  const resolved = parts.map(part => {
    if (ids.has(part.id)) errors.push(`Duplicate part ${part.id}`);
    ids.add(part.id);
    const paths = part.paths.map(path => {
      for (const [name, colors] of Object.entries(palettes)) {
        for (const key of [path.fill, path.stroke]) {
          if (key && !Object.hasOwn(colors, key)) errors.push(`${part.id} needs ${name}.${key}`);
        }
      }
      const file = "svg" in path ? path.svg : "inline";
      if ("svg" in path && !Object.hasOwn(artwork, path.svg)) {
        throw new DefinitionError([`${part.id} needs artwork ${path.svg}`]);
      }
      try {
        const d = "d" in path ? path.d : readPath(artwork[path.svg]);
        const commands = SVGPathData.parse(d);
        if (commands[0]?.type !== SVGPathData.MOVE_TO || commands.length < 2) throw new Error("Expected a drawable path");
        return { fill: path.fill, stroke: path.stroke, d };
      } catch (error) {
        throw new DefinitionError([`${part.id} (${file}) invalid SVG path. ${error}`]);
      }
    });
    return { ...part, paths };
  });
  if (errors.length) throw new DefinitionError(errors);
  return { ...result.data, parts: resolved };
}

export function createCatalog(...styles: AvatarDefinition[]): ReadonlyMap<string, AvatarDefinition> {
  const catalog = new Map<string, AvatarDefinition>();
  for (const style of styles) {
    if (catalog.has(style.id)) throw new DefinitionError([`Duplicate style ${style.id}`]);
    catalog.set(style.id, style);
  }
  return catalog;
}
