import type { AgentBot, BotUpdate } from "./agentDaemon.ts";

type BotPosition = Pick<AgentBot, "id" | "space" | "pinned">;
export type BotTarget =
  | { kind: "pins"; before?: string }
  | { kind: "space"; space?: string; before?: string }
  | { kind: "dot"; space?: string };

export function botDrop(bots: readonly BotPosition[], id: string, target: BotTarget): BotUpdate | undefined {
  const source = bots.find(bot => bot.id === id);
  if (!source) return;
  const list = bots.filter(bot => target.kind === "pins" ? bot.pinned : !bot.pinned && bot.space === target.space);
  const index = list.findIndex(bot => bot.id === id);
  const before = target.kind === "dot" ? undefined : target.before;
  if (index >= 0 && (before === id || before === list[index + 1]?.id)) return;
  const position = before ? { before } : {};
  if (target.kind === "pins") return { pin: { kind: "pin", ...position } };
  return {
    ...(source.pinned && { pin: { kind: "unpin" } }),
    space: target.space ? { kind: "space", id: target.space, ...position } : { kind: "home", ...position },
  };
}

// Replay a pending edit on each fresh list. The daemon alone knows the hidden
// position of a menu-unpinned Bot, so leave that order to the next list read.
export function placeBot(bots: AgentBot[], id: string, { pin, space }: BotUpdate) {
  const original = bots.find(bot => bot.id === id);
  if (!original) return bots;
  const moved = { ...original };
  if (pin?.kind === "pin") moved.pinned = true;
  if (pin?.kind === "unpin") delete moved.pinned;
  if (space?.kind === "space") moved.space = space.id;
  if (space?.kind === "home") delete moved.space;
  if ((!pin && moved.pinned) || (!space && pin?.kind === "unpin")) {
    return bots.map(bot => bot.id === id ? moved : bot);
  }
  const before = pin?.kind === "pin" ? pin.before : space?.before;
  const result = bots.filter(bot => bot.id !== id);
  const index = result.findIndex(bot => moved.pinned
    ? !bot.pinned || bot.id === before
    : !bot.pinned && bot.space === moved.space && bot.id === before);
  result.splice(index < 0 ? result.length : index, 0, moved);
  return result;
}
