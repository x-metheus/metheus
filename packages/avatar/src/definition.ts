import { parseXml, XmlElement } from "@rgrove/parse-xml";
import { SVGPathData } from "svg-pathdata";
import type { z } from "zod";
import { contrastErrors } from "./contrast";
import { definitionSchema } from "./schema";

type Source = z.infer<typeof definitionSchema>;
type PartSource = Source["parts"][number];
type Path = Exclude<PartSource["paths"][number], { svg: string }>;
export type AvatarPart = Omit<PartSource, "paths"> & { paths: Path[] };
export type AvatarDefinition = Omit<Source, "parts"> & { parts: AvatarPart[] };

/** A path or conflict applies when every required variant has been selected. */
export function matchesVariants(variants: Record<string, string>, when: Record<string, string>) {
  return Object.entries(when).every(([axis, choice]) => variants[axis] === choice);
}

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
  const { palettes, defaultPalette, parts, variants, conflicts } = result.data;
  const errors: string[] = [];
  if (!Object.hasOwn(palettes, defaultPalette)) errors.push(`Unknown defaultPalette ${defaultPalette}`);
  for (const [name, colors] of Object.entries(palettes)) {
    errors.push(...contrastErrors(name, colors, result.data.contrast));
  }
  const defaults: Record<string, string> = {};
  for (const [axis, spec] of Object.entries(variants)) {
    defaults[axis] = spec.default;
    if (axis === "palette") errors.push("The palette axis is reserved for color selection");
    if (!spec.choices.includes(spec.default)) errors.push(`Unknown default ${axis} ${spec.default}`);
    if (new Set(spec.choices).size !== spec.choices.length) errors.push(`Duplicate choice for ${axis}`);
  }
  function checkCondition(when: Record<string, string>, context: string) {
    for (const [axis, choice] of Object.entries(when)) {
      if (!Object.hasOwn(variants, axis) || !variants[axis]?.choices.includes(choice)) {
        errors.push(`${context} refers to unknown ${axis} ${choice}`);
      }
    }
  }
  for (const { when, reason } of conflicts) {
    checkCondition(when, "Conflict");
    if (matchesVariants(defaults, when)) {
      errors.push(`Incompatible defaults. ${reason}`);
    }
  }
  for (const [name, clip] of Object.entries(result.data.motion?.clips ?? {})) {
    let previous = 0;
    for (const { at } of clip.keyframes) {
      if (at <= previous || at >= clip.duration) errors.push(`${name} keyframes must increase within the clip duration`);
      previous = at;
    }
  }
  const byId = new Map(parts.map(part => [part.id, part]));
  const checked = new Set<string>();
  for (const part of parts) {
    if (!part.parent) continue;
    if (part.fixed) errors.push(`Fixed part ${part.id} cannot have a parent`);
    const { part: name, anchor } = part.parent;
    const parent = byId.get(name);
    if (!parent) errors.push(`${part.id} needs parent ${name}`);
    else if (!Object.hasOwn(parent.anchors ?? {}, anchor)) errors.push(`${part.id} needs anchor ${name}.${anchor}`);
    const chain = new Set<string>();
    let node: PartSource | undefined = part;
    while (node?.parent && !checked.has(node.id)) {
      if (chain.has(node.id)) {
        errors.push(`Parent cycle through ${node.id}`);
        break;
      }
      chain.add(node.id);
      node = byId.get(node.parent.part);
    }
    for (const id of chain) checked.add(id);
  }
  const ids = new Set<string>();
  const resolved = parts.map(part => {
    if (ids.has(part.id)) errors.push(`Duplicate part ${part.id}`);
    ids.add(part.id);
    const paths = part.paths.map(path => {
      if (path.when) checkCondition(path.when, part.id);
      for (const [name, colors] of Object.entries(palettes)) {
        for (const key of [path.fill, path.darkFill, path.stroke]) {
          if (key && !Object.hasOwn(colors, key)) errors.push(`${part.id} needs ${name}.${key}`);
        }
      }
      if ("circle" in path) return path;
      const file = "svg" in path ? path.svg : "inline";
      if ("svg" in path && !Object.hasOwn(artwork, path.svg)) {
        throw new DefinitionError([`${part.id} needs artwork ${path.svg}`]);
      }
      try {
        const d = "d" in path ? path.d : readPath(artwork[path.svg]!);
        for (const geometry of path.compact ? [d, path.compact] : [d]) {
          const commands = SVGPathData.parse(geometry);
          if (commands[0]?.type !== SVGPathData.MOVE_TO || commands.length < 2) throw new Error("Expected a drawable path");
        }
        const { fill, darkFill, stroke, when, compact, frown, compactFrown, openEye } = path;
        if (openEye) {
          if (part.motion?.role !== "eye" || frown || compactFrown) throw new Error("openEye requires an eye without a mouth morph");
          morphPaths(d, openEye);
          if (compact) morphPaths(compact, openEye);
        }
        if (frown) morphPaths(d, frown);
        if (compactFrown) {
          if (!compact) throw new Error("compactFrown requires a compact path");
          morphPaths(compact, compactFrown);
        }
        return { fill, darkFill, stroke, when, compact, frown, compactFrown, openEye, d };
      } catch (error) {
        throw new DefinitionError([`${part.id} (${file}) invalid SVG path. ${error}`]);
      }
    });
    return { ...part, paths };
  });
  if (errors.length) throw new DefinitionError(errors);
  resolved.sort((a, b) => (a.order ?? 0) - (b.order ?? 0));
  return { ...result.data, parts: resolved };
}

export function morphPaths(start: string, end: string) {
  const normalize = (path: string) => new SVGPathData(path).toAbs().normalizeHVZ().normalizeST().qtToC().aToC().commands;
  const from = normalize(start), to = normalize(end);
  if (from.length !== to.length || from.some((command, i) => command.type !== to[i]?.type)) {
    throw new Error("Expression paths need matching commands");
  }
  return { from, to };
}

export function createCatalog(...styles: AvatarDefinition[]): ReadonlyMap<string, AvatarDefinition> {
  const catalog = new Map<string, AvatarDefinition>();
  for (const style of styles) {
    if (catalog.has(style.id)) throw new DefinitionError([`Duplicate style ${style.id}`]);
    catalog.set(style.id, style);
  }
  return catalog;
}
