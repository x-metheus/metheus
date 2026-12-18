import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useCallback, useEffect, useLayoutEffect, useState, useSyncExternalStore } from "react";
import { agentDaemon, supportsBotPlacement, type AgentBot, type BotUpdate, type Space } from "../lib/agentDaemon.ts";
import { restoreCurrentSpace, switchSpace, useAppUi } from "../lib/appUiStore.ts";
import { placeBot } from "../lib/botDrop.ts";
import { subscribeDaemonHealthProtocol } from "../lib/daemonProtocol.ts";
import { daemonQueries, retainBotLibraries } from "../lib/daemonQueries.ts";
import type { ConnectionScope } from "../lib/generated/bindings.ts";
import { isCurrentConnection } from "../lib/pairing.ts";
import { ProblemError } from "../lib/problems.ts";
import { createBotEdits } from "./BotEditor.tsx";

type ListChange<T> = (list: T[] | undefined) => T[] | undefined;
export type BotLists = ReturnType<typeof useBotLists>;

export function useBotLists(scope: ConnectionScope, onLoaded: (bots: AgentBot[]) => void) {
  const client = useQueryClient();
  const [edits] = useState(createBotEdits);
  const { expectedOrigin: origin } = scope;
  const supported = useSyncExternalStore(subscribeDaemonHealthProtocol, () => supportsBotPlacement(scope));
  const bots = useQuery(daemonQueries.bots(scope, onLoaded));
  useLayoutEffect(() => {
    if (!bots.data) return;
    edits.retain(bots.data);
    retainBotLibraries(client, scope, bots.data);
  }, [bots.data, client, edits, scope]);
  const spaceQuery = useQuery({ ...daemonQueries.spaces(scope), enabled: supported });
  const spaces = supported ? spaceQuery.data ?? [] : [];
  const saved = useAppUi(state => state.currentSpaces[origin]);
  useLayoutEffect(() => restoreCurrentSpace(origin), [origin]);
  const currentSpace = supported && (!spaceQuery.data || spaces.some(space => space.id === saved)) ? saved : undefined;
  useEffect(() => {
    if (supported && saved && !currentSpace && isCurrentConnection(scope)) switchSpace(origin, undefined);
  }, [origin, scope, supported, saved, currentSpace]);

  const refreshList = useCallback(<T>(queryKey: readonly string[], apply?: ListChange<T>) => {
    // Restart even a pending first load. Silent cancellation lets callers awaiting
    // that load (including notification navigation) follow its replacement.
    void client.cancelQueries({ queryKey }, { silent: true });
    if (apply) client.setQueryData<T[]>(queryKey, apply);
    return client.invalidateQueries({ queryKey });
  }, [client]);
  const refresh = useCallback((event?: "caught_up" | "bot_list_changed" | "bot_profile_changed") => Promise.all([
    refreshList(daemonQueries.bots(scope).queryKey),
    supported && event !== "bot_profile_changed" && refreshList(daemonQueries.spaces(scope).queryKey),
  ]), [refreshList, scope, supported]);

  const commit = useCallback((changes: { bots?: ListChange<AgentBot>; spaces?: ListChange<Space> }) => {
    if (!isCurrentConnection(scope)) return;
    if (changes.bots) void refreshList(daemonQueries.bots(scope).queryKey, changes.bots);
    if (changes.spaces) void refreshList(daemonQueries.spaces(scope).queryKey, changes.spaces);
    return true;
  }, [refreshList, scope]);
  const forgetBot = useCallback((id: string) => commit({ bots: list => list?.filter(bot => bot.id !== id) }), [commit]);

  async function createSpace(name: string) {
    const space = await agentDaemon.createSpace(name, scope);
    if (commit({ spaces: list => appendNew(list, space) })) return space;
  }
  async function renameSpace(id: string, name: string) {
    const saved = await agentDaemon.renameSpace(id, name, scope);
    commit({ spaces: list => list?.map(space => space.id === id ? saved : space) });
  }
  async function deleteSpace(id: string) {
    await agentDaemon.deleteSpace(id, scope);
    commit({
      spaces: list => list?.filter(space => space.id !== id),
      bots: list => list?.map(bot => {
        if (bot.space !== id) return bot;
        const { space, ...home } = bot;
        return home;
      }),
    });
  }
  async function createBot(name: string, avatar: AgentBot["avatar"]) {
    const bot = await agentDaemon.create(name, scope, avatar, currentSpace);
    if (commit({ bots: list => appendNew(list, bot) })) return bot;
  }
  async function saveBot(id: string, patch: BotUpdate) {
    if (patch.name === "") throw new ProblemError({ code: "bot_name_required", field: "name" });
    const saved = await agentDaemon.updateBot(id, patch, scope);
    commit({ bots: list => list && (patch.pin || patch.space ? placeBot(list, id, patch) : list.map(bot => bot.id === id ? saved : bot)) });
  }
  const reload = () => void bots.refetch();
  const placement = useMutation({
    networkMode: "always",
    mutationFn: ({ id, patch }: { id: string; patch: BotUpdate }) => saveBot(id, patch),
    onError: reload,
  });
  const pending = placement.isPending && placement.variables;
  const confirmed = bots.data ?? [];
  const placed = pending ? placeBot(confirmed, pending.id, pending.patch) : confirmed;
  const pins = supported ? placed.filter(bot => bot.pinned) : [];
  const rows = supported ? placed.filter(bot => !bot.pinned && bot.space === currentSpace) : placed;
  return { bots, edits, spaceQuery, spaces, currentSpace, supported, refresh, reload, placement, placed, pins, rows, visible: pins.concat(rows),
    createSpace, renameSpace, deleteSpace, createBot, saveBot, forgetBot };
}

function appendNew<T extends { id: string }>(list: T[] = [], item: T) {
  return list.some(entry => entry.id === item.id) ? list : [...list, item];
}
