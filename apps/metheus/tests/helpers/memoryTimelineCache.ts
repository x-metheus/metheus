import type { CachedTimelineItem, PositionRange, TimelineCacheStore } from "../../src/lib/timelineCache.ts";

type BotCache = { items: Map<bigint, CachedTimelineItem>; ranges: PositionRange[] };

export function memoryTimelineCacheStore(): TimelineCacheStore {
  const daemons = new Map<string, Map<string, BotCache>>();
  let pending = Promise.resolve();
  function transaction<T>(run: () => T | Promise<T>): Promise<T> {
    const result = pending.then(run);
    pending = result.then(() => {}, () => {});
    return result;
  }

  return {
    withBot: ({ daemon, bot }, mode, run) => transaction(async () => {
      const bots = daemons.get(daemon) ?? new Map<string, BotCache>();
      const previous = bots.get(bot);
      const items = new Map(previous?.items);
      let ranges = previous?.ranges ?? [];
      const result = await run({
        ranges: async () => structuredClone(ranges),
        saveRanges: next => { ranges = next; },
        newestItems: async ({ start, end }, limit) => [...items]
          .filter(([position]) => start <= position && position <= end)
          .sort(([a], [b]) => a > b ? -1 : 1)
          .slice(0, limit)
          .map(([, record]) => record),
        remember: async record => {
          const position = BigInt(record.item.position);
          const cachedAt = items.get(position)?.cachedAt ?? record.cachedAt;
          items.set(position, structuredClone({ ...record, cachedAt }));
        },
        deleteItems: ({ start, end }) => {
          for (const position of items.keys()) {
            if (start <= position && position <= end) items.delete(position);
          }
        },
        newestExpired: async cutoff => {
          let latest: bigint | undefined;
          for (const [position, record] of items) {
            if (record.cachedAt < cutoff && (latest === undefined || latest < position)) latest = position;
          }
          return latest;
        },
      });
      if (mode === "readwrite") {
        bots.set(bot, { items, ranges });
        daemons.set(daemon, bots);
      }
      return result;
    }),
    daemons: () => transaction(() => [...daemons.keys()]),
    bots: daemon => transaction(() => [...(daemons.get(daemon)?.keys() ?? [])]),
    remove: (daemon, bot) => transaction(() => {
      if (bot === undefined) daemons.delete(daemon);
      else daemons.get(daemon)?.delete(bot);
    }),
  };
}
