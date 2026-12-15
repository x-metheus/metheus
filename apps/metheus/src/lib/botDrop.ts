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
