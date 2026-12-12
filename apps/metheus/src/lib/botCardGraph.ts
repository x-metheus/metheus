import { DataModel } from "@a2ui/web_core";
import { CreateSurfaceMessageSchema, UpdateComponentsMessageSchema, UpdateDataModelMessageSchema } from "@a2ui/web_core/v1_0";
import extension from "../../../../crates/daemon-core/src/cards/metheus-v1.json";
import definition from "../../../../crates/daemon-core/src/cards/bot-card-v1.json";
import type { BotCardPart, ReplyCard } from "./agentDaemon.ts";
import type { BotCardComponent } from "./generated/daemonApi.ts";
import { isFormField, isResponseButton, record, resolveA2uiPointer } from "./botCardActions.ts";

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

type Template = { path: string; items: unknown[]; keys: string[]; rowKey: string | undefined };
type Placement = { outside?: boolean; template?: Template };
type Edge = { child: string; count: number };

export function buildCardGraph(components: BotCardComponent[], data: Record<string, unknown>) {
  const graph = new Map<string, Edge[]>();
  const templates = new Map<string, Template>();
  const placements = new Map<string, Placement>();
  for (const { id, component, children, child, tabs, rowKey, rows, rowActions } of components) {
    if (graph.has(id)) return;
    const template = component === "List" ? record(children) : undefined;
    if (template || (component === "Table" && rowActions !== undefined)) {
      const path = template ? template.path : record(rows)?.["@path"];
      const ids = template ? [template.componentId] : rowActions;
      if (typeof path !== "string" || !path || path === "." || !validPointer(path, true)) return;
      if (!Array.isArray(ids) || !ids.every(id => typeof id === "string")) return;
      if (!template && (!rowKey || !ids.every(id => components.some(c => c.id === id && c.component === "Button")))) return;
      const items = resolveA2uiPointer(path, data);
      if (!Array.isArray(items) || items.length > maxItems) return;
      const keys: string[] = [];
      if (rowKey !== undefined) {
        if (typeof rowKey !== "string" || !rowKey.trim()) return;
        for (const item of items) {
          const key = record(item)?.[rowKey];
          if (typeof key !== "string" || !key.trim() || keys.includes(key)) return;
          keys.push(key);
        }
      }
      templates.set(id, { path, items, keys, rowKey });
      graph.set(id, ids.map(child => ({ child, count: items.length })));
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
    templates,
    frozenBinding(path: string, placement: Placement) {
      return Boolean(placement.template) || [...templates.values()].some(template => overlaps(path, template.path))
        || components.some(component => {
          const rows = record(component.rows)?.["@path"];
          return component.component === "Table" && component.rowKey && typeof rows === "string" && overlaps(path, rows);
        });
    },
    interactive: components.some(component => {
      const placement = placements.get(component.id)!;
      return (placement.outside || placement.template?.items.length) && isResponseButton(component);
    }),
  };
}

// Check the same immutable component graph as the daemon before enabling controls.
export function fieldOwners(rules: BotCardPart["responses"], byId: Map<string, BotCardComponent>, placements: Map<string, Placement>) {
  const owners = new Map<string, NonNullable<BotCardPart["responses"]>[number]>();
  const fields = [...byId.values()].filter(entry => isFormField(entry.component));
  for (const rule of rules ?? []) {
    const { componentId, groupId, fieldIds = [] } = rule;
    const button = byId.get(componentId);
    const placement = placements.get(componentId);
    if (!button || !isResponseButton(button) || !placement || new Set(fieldIds).size !== fieldIds.length) return;
    const inputs = fields.filter(field => fieldIds.includes(field.id));
    if (inputs.length !== fieldIds.length) return;
    for (const { id } of inputs) {
      const field = placements.get(id)!;
      if (field.template !== placement.template || field.outside !== placement.outside
        || (owners.has(id) && owners.get(id)?.groupId !== groupId)) return;
      owners.set(id, rule);
    }
    const excluded = fields.flatMap(field => {
      const path = record(field.value)?.["@path"];
      return typeof path === "string" && !fieldIds.includes(field.id) ? [path] : [];
    });
    function crosses(value: unknown): boolean {
      if (!value || typeof value !== "object") return false;
      const path = record(value)?.["@path"];
      if (typeof path === "string") {
        // Relative bindings read a frozen list item, outside all writable slots.
        return (Boolean(placement?.outside) || path.startsWith("/")) && excluded.some(other => overlaps(path, other));
      }
      return Object.values(value).some(crosses);
    }
    if (excluded.length && [button, byId.get(String(button.child)), ...inputs].some(crosses)) return;
  }
  return owners.size === fields.length ? owners : undefined;
}

export function supportsBotCardCatalog(card: BotCardPart): boolean {
  return card.catalogVersion === definition.metadata.extensions.metheus.catalogVersion
    && card.catalogVersion === extension.metadata.extensions.metheus.catalogVersion;
}

// Derive both timeline interactivity and the renderer's immutable defaults from
// the same sequence. The live SDK data model can subsequently contain drafts.
export function readCardSurface(card: BotCardPart) {
  const create = CreateSurfaceMessageSchema.safeParse(card.messages[0]);
  if (!create.success || !supportsBotCardCatalog(card) || !Number.isSafeInteger(card.revision) || card.revision < 1) return;
  const { surfaceId, catalogId, sendDataModel, components, dataModel, ...extra } = create.data.createSurface;
  if (surfaceId !== card.id || catalogId !== definition.catalogId || sendDataModel || Object.keys(extra).length) return;
  const byId = new Map<string, BotCardComponent>();
  const batches: BotCardComponent[][] = [];
  const data = new DataModel(structuredClone(dataModel ?? {}));
  if (components) batches.push(components);
  for (const message of card.messages.slice(1)) {
    if (message.updateComponents) {
      const parsed = UpdateComponentsMessageSchema.safeParse(message);
      if (!parsed.success || parsed.data.updateComponents.surfaceId !== surfaceId) return;
      batches.push(parsed.data.updateComponents.components);
    } else {
      const parsed = UpdateDataModelMessageSchema.safeParse(message);
      if (!parsed.success || parsed.data.updateDataModel.surfaceId !== surfaceId) return;
      const { path = "/", value } = parsed.data.updateDataModel;
      // The SDK accepts an absent `value` through z.any(). Only an explicit null can delete data.
      if (value === undefined || !validPointer(path, false) || path.includes("//") || (path.length > 1 && path.endsWith("/"))) return;
      if ((!path || path === "/") && !record(value)) return;
      try {
        if (path.length > 1) {
          const parent = data.get(path.slice(0, path.lastIndexOf("/")) || "/");
          if (!record(parent) && !(Array.isArray(parent) && value !== null && data.get(path) !== undefined)) return;
        }
        data.set(path || "/", structuredClone(value));
      } catch { return; }
    }
  }
  for (const batch of batches) {
    const ids = new Set<string>();
    if (!batch.length) return;
    for (const entry of batch) {
      const { id, component, "@catalogId": explicit = catalogId } = entry;
      const catalog = explicit === definition.catalogId ? definition : explicit === extension.catalogId ? extension : undefined;
      if (!catalog || catalog.protocolVersion !== "1.0" || !Object.hasOwn(catalog.components, component) || ids.has(id)) return;
      ids.add(id);
      byId.set(id, entry);
      if (byId.size > 200) return;
    }
  }
  const root = record(data.get("/"));
  if (root) return { components: [...byId.values()], dataModel: root, batches, surfaceId };
}

export function isInteractiveCard(card: ReplyCard): boolean {
  if (card.kind === "question") return true;
  if (card.kind === "withdrawn" || !supportsBotCardCatalog(card)) return false;
  const state = readCardSurface(card);
  return state ? buildCardGraph(state.components, state.dataModel)?.interactive ?? false : false;
}

export function instanceKey(id: string, itemKey?: string) {
  return itemKey === undefined ? id : JSON.stringify([id, itemKey]);
}
