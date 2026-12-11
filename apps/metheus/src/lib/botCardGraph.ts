import definition from "../../../../crates/daemon-core/src/cards/bot-card-v1.json";
import type { BotCardPart, ReplyCard } from "./agentDaemon.ts";
import { isResponseButton, record, resolveA2uiPointer } from "./botCardActions.ts";

const maxItems = 100;
const maxInstances = 2_000;
const maxDepth = 50;
const pointer = /^(?:[^~/]|~[01]|\/)*$/;
export const forbiddenSegment = /^(?:__proto__|constructor|prototype)$/;

export function validPointer(path: string, relative: boolean) {
  return (relative || !path || path.startsWith("/")) && pointer.test(path)
    && !path.split("/").some(segment => forbiddenSegment.test(segment));
}

function overlaps(left: string, right: string) {
  const lhs = left.split("/").filter(Boolean);
  const rhs = right.split("/").filter(Boolean);
  return lhs.slice(0, rhs.length).every((segment, index) => segment === rhs[index]);
}

type Template = { path: string; items: unknown[] };
type Placement = { outside?: boolean; template?: Template };
type Component = { id: string; component: string; [key: string]: unknown };
type Edge = { child: string; count: number };

export function buildCardGraph(components: Component[], data: Record<string, unknown>) {
  const graph = new Map<string, Edge[]>();
  const templates = new Map<string, Template>();
  const placements = new Map<string, Placement>();
  for (const { id, component, children, child, tabs } of components) {
    if (graph.has(id)) return;
    const template = component === "List" ? record(children) : undefined;
    if (template) {
      const { componentId, path } = template;
      if (typeof componentId !== "string" || typeof path !== "string" || !path || path === "." || !validPointer(path, true)) return;
      const items = resolveA2uiPointer(path, data);
      if (!Array.isArray(items) || items.length > maxItems) return;
      templates.set(id, { path, items });
      graph.set(id, [{ child: componentId, count: items.length }]);
    } else {
      const ids = Array.isArray(tabs) ? tabs.map(tab => record(tab)?.child)
        : Array.isArray(children) ? children : child === undefined ? [] : [child];
      if (!ids.every(id => typeof id === "string")) return;
      graph.set(id, ids.map(child => ({ child, count: 1 })));
    }
  }

  const active = new Set<string>();
  type Subtree = { height: number; instances: number };
  const sizes = new Map<string, Subtree>();
  function size(id: string, depth: number): Subtree | undefined {
    if (depth > maxDepth || active.has(id)) return;
    const cached = sizes.get(id);
    if (cached) return depth + cached.height - 1 <= maxDepth ? cached : undefined;
    const edges = graph.get(id);
    if (!edges) return;
    active.add(id);
    const subtree = { height: 1, instances: 1 };
    for (const { child, count } of edges) {
      const next = size(child, depth + 1);
      if (!next) return;
      subtree.height = Math.max(subtree.height, next.height + 1);
      subtree.instances = Math.min(maxInstances + 1, subtree.instances + next.instances * count);
    }
    sizes.set(id, subtree);
    active.delete(id);
    return subtree;
  }

  function place(id: string, template?: Template): boolean {
    let placement = placements.get(id);
    if (!placement) placements.set(id, placement = {});
    if (template) {
      if (templates.has(id)) return false;
      if (placement.template) return placement.template === template;
      placement.template = template;
    } else {
      if (placement.outside) return true;
      placement.outside = true;
    }
    return graph.get(id)!.every(({ child }) => place(child, templates.get(id) ?? template));
  }

  const root = size("root", 1);
  if (!root || root.instances > maxInstances || !place("root") || placements.size !== graph.size) return;
  return {
    placements,
    frozenBinding(path: string, placement: Placement) {
      return (placement.template && !path.startsWith("/"))
        || [...templates.values()].some(template => overlaps(path, template.path));
    },
    interactive: components.some(component => {
      const placement = placements.get(component.id)!;
      return (placement.outside || placement.template?.items.length) && isResponseButton(component);
    }),
  };
}

export function supportsBotCardCatalog(card: BotCardPart): boolean {
  return card.catalogVersion === definition.catalogVersion;
}

export function isInteractiveCard(card: ReplyCard): boolean {
  if (card.kind === "question") return true;
  if (!supportsBotCardCatalog(card)) return false;
  const components = record(record(card.messages[1])?.updateComponents)?.components;
  if (!Array.isArray(components)) return false;
  if (!components.some(component => record(component)?.component === "List")) {
    return components.some(component => isResponseButton(record(component)));
  }
  const data = record(record(record(card.messages[2])?.updateDataModel)?.value);
  if (!data || !components.every((component): component is Component =>
    typeof record(component)?.id === "string" && typeof record(component)?.component === "string")) return false;
  return buildCardGraph(components, data)?.interactive ?? false;
}

export function instanceKey(id: string, itemIndex?: number) {
  return itemIndex === undefined ? id : `${id}:${itemIndex}`;
}
