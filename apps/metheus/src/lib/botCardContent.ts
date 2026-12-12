import { fromMarkdown } from "mdast-util-from-markdown";
import { SVGPathData } from "svg-pathdata";
import { EXIT, visit } from "unist-util-visit";
import definition from "../../../../crates/daemon-core/src/cards/bot-card-v1.json";
import { record, type ResolveBinding } from "./botCardActions.ts";

// Check authored Markdown before rendering. Code spans and fenced code are
// separate nodes, so examples containing literal tags remain readable.
function validMarkdown(value: unknown, resolve?: ResolveBinding): boolean {
  const props = record(value);
  if (typeof props?.["@path"] === "string") value = resolve?.(props["@path"]);
  if (props?.["@call"] === "formatString") return validMarkdown(record(props.args)?.value, resolve);
  if (typeof value !== "string" || !/[<\[]/.test(value)) return true;
  let allowed = true;
  visit(fromMarkdown(value), node => {
    if (node.type === "html" || ("url" in node && !/^https?:\/\//i.test(node.url))) {
      allowed = false;
      return EXIT;
    }
  });
  return allowed;
}

export function validIconPath(path: unknown): path is string {
  if (typeof path !== "string") return false;
  try {
    const commands = SVGPathData.parse(path);
    return commands[0]?.type === SVGPathData.MOVE_TO && commands.every(command =>
      Object.values(command).every(value => typeof value !== "number" || Number.isFinite(value)));
  } catch {
    return false;
  }
}

const iconNames = new Set(definition.components.Icon.properties.name.oneOf.flatMap(option => option.enum ?? []));

function validIcon(name: unknown, resolve?: ResolveBinding): boolean {
  const binding = record(name)?.["@path"];
  if (typeof binding === "string") {
    if (!resolve) return true;
    name = resolve(binding);
  }
  if (typeof name === "string") return iconNames.has(name);
  const icon = record(name);
  if (!icon || Object.keys(icon).length !== 1) return false;
  const path = icon.svgPath;
  const pointer = record(path)?.["@path"];
  if (typeof pointer === "string") return !resolve || validIconPath(resolve(pointer));
  return validIconPath(path);
}

export function validCardContent(component: string, props: Record<string, unknown>, resolve?: ResolveBinding): boolean {
  if (component === "Icon") return validIcon(props.name, resolve);
  return component !== "Text" || validMarkdown(props.text, resolve);
}
