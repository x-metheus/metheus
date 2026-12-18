import type { WireConversationSnapshot, WireTimelineItem, WireTimelinePage } from "./agentDaemon.ts";

export type TimelineCacheKey = { daemon: string; bot: string };
export type PositionRange = { start: bigint; end: bigint };
export type CachedTimelineItem = { item: WireTimelineItem; cachedAt: number };

export interface TimelineCacheTransaction {
  ranges(): Promise<PositionRange[]>;
  saveRanges(ranges: PositionRange[]): void;
  newestItems(range: PositionRange, limit: number): Promise<CachedTimelineItem[]>;
  remember(record: CachedTimelineItem): Promise<void>;
  deleteItems(range: PositionRange): void;
  newestExpired(cutoff: number): Promise<bigint | undefined>;
}

export interface TimelineCacheStore {
  withBot<T>(key: TimelineCacheKey, mode: "readonly" | "readwrite", run: (tx: TimelineCacheTransaction) => Promise<T>): Promise<T>;
  daemons(): Promise<string[]>;
  bots(daemon: string): Promise<string[]>;
  remove(daemon: string, bot?: string): Promise<void>;
}

const retentionMs = 7 * 24 * 60 * 60 * 1000;

type SnapshotPage = Pick<WireConversationSnapshot, "items" | "unsettled" | "hasEarlier">;

export interface CachedConversationTimeline {
  saveSnapshot(page: SnapshotPage): Promise<void>;
  savePage(before: string, page: WireTimelinePage): Promise<void>;
  saveLive(previousLatest: string, item: WireTimelineItem): Promise<void>;
  readBefore(before: string, limit: number): Promise<WireTimelinePage | undefined>;
}

// Both collaboration and ordinary discovery references can be retired while offline.
function cacheable(item: WireTimelineItem): boolean {
  return item.settled && item.kind !== "collaboration" && !("message" in item && item.message.sourceLinks?.length);
}

function mergeRanges(ranges: PositionRange[]): PositionRange[] {
  const merged: PositionRange[] = [];
  ranges.sort((a, b) => a.start < b.start ? -1 : a.start > b.start ? 1 : 0);
  for (const range of ranges) {
    const last = merged.at(-1);
    if (!last || range.start > last.end + 1n) merged.push({ ...range });
    else if (range.end > last.end) last.end = range.end;
  }
  return merged;
}

function excludePosition(ranges: PositionRange[], position: bigint): PositionRange[] {
  return ranges.flatMap(range => {
    if (position < range.start || position > range.end) return [range];
    const remaining: PositionRange[] = [];
    if (range.start < position) remaining.push({ start: range.start, end: position - 1n });
    if (position < range.end) remaining.push({ start: position + 1n, end: range.end });
    return remaining;
  });
}

function pageRange(page: WireTimelinePage, end: bigint): PositionRange | undefined {
  const first = page.items[0];
  if (!page.hasEarlier) return { start: 0n, end };
  if (first) return { start: BigInt(first.position), end };
}

export class TimelineCache {
  private failed = false;

  constructor(
    private readonly store: TimelineCacheStore,
    private readonly protocolVersion: () => number,
    private readonly now = Date.now,
  ) {}

  private daemonKey(daemon: string): string {
    return `${this.protocolVersion()}:${daemon}`;
  }

  forBot({ daemon, bot }: TimelineCacheKey, isCurrent = () => true): CachedConversationTimeline {
    const key = { daemon: this.daemonKey(daemon), bot };
    return {
      saveSnapshot: page => {
        const latest = BigInt(page.items.at(-1)?.position ?? "0");
        return this.save(key, isCurrent, [...page.items, ...page.unsettled], pageRange(page, latest), latest);
      },
      savePage: (before, page) => this.save(key, isCurrent, page.items, pageRange(page, BigInt(before) - 1n)),
      saveLive: (previousLatest, item) => {
        const previous = BigInt(previousLatest);
        const end = BigInt(item.position);
        // Only new positions on the open stream establish coverage between items.
        const start = end > previous ? previous + 1n : end;
        return this.save(key, isCurrent, [item], { start, end });
      },
      readBefore: (before, limit) => this.use(async () => {
        if (!isCurrent()) return;
        return this.store.withBot(key, "readonly", async tx => {
          if (!isCurrent()) return;
          const end = BigInt(before) - 1n;
          // A range that ends earlier than this boundary is separated by a gap.
          const range = (await tx.ranges()).find(range => range.start <= end && end <= range.end);
          if (!range) return;
          const records = await tx.newestItems({ start: range.start, end }, limit + 1);
          if (!isCurrent() || (!records.length && range.start > 0n)) return;
          // Same-protocol entries from earlier clients may still contain links.
          if (records.some(({ item }) => !cacheable(item))) return;
          return {
            items: records.slice(0, limit).reverse().map(({ item }) => item),
            hasEarlier: range.start > 0n || records.length > limit,
          };
        });
      }),
    };
  }

  async cleanup(daemon: string): Promise<void> {
    const key = this.daemonKey(daemon);
    const cutoff = this.now() - retentionMs;
    await this.use(async () => {
      for (const bot of await this.store.bots(key)) {
        await this.store.withBot({ daemon: key, bot }, "readwrite", async tx => {
          const expired = await tx.newestExpired(cutoff);
          if (expired === undefined) return;
          const ranges = await tx.ranges();
          tx.deleteItems({ start: 0n, end: expired });
          tx.saveRanges(ranges.filter(range => range.end > expired).map(range =>
            range.start > expired ? range : { ...range, start: expired + 1n },
          ));
        });
      }
    });
  }

  async removeUnpairedDaemons(paired: string | undefined): Promise<void> {
    const keep = paired === undefined ? undefined : this.daemonKey(paired);
    await this.purge(async () => {
      const daemons = await this.store.daemons();
      await Promise.all(daemons.filter(daemon => daemon !== keep).map(daemon => this.store.remove(daemon)));
    });
  }

  async removeMissingBots(daemon: string, current: ReadonlySet<string>, isCurrent = () => true): Promise<void> {
    const key = this.daemonKey(daemon);
    await this.purge(async () => {
      const bots = await this.store.bots(key);
      if (!isCurrent()) return;
      await Promise.all(bots.filter(bot => !current.has(bot)).map(bot => this.store.remove(key, bot)));
    });
  }

  remove(daemon: string, bot?: string): Promise<void> {
    return this.purge(() => this.store.remove(this.daemonKey(daemon), bot));
  }

  private async purge(run: () => Promise<void>): Promise<void> {
    try {
      await run();
    } catch (error) {
      this.failed = true;
      throw error;
    }
  }

  private async save(
    key: TimelineCacheKey, isCurrent: () => boolean, items: WireTimelineItem[], complete?: PositionRange, latest?: bigint,
  ): Promise<void> {
    if (!isCurrent()) return;
    await this.use(() => this.store.withBot(key, "readwrite", async tx => {
      let ranges = await tx.ranges();
      if (!isCurrent()) return;
      const newest = ranges.at(-1);
      if (latest !== undefined && newest && latest < newest.end) {
        tx.deleteItems({ start: 0n, end: newest.end });
        ranges = [];
      }
      if (complete) ranges = mergeRanges([...ranges, complete]);
      const writes: Promise<void>[] = [];
      const cachedAt = this.now();
      for (const item of items) {
        if (cacheable(item)) {
          writes.push(tx.remember({ item, cachedAt }));
        } else {
          const position = BigInt(item.position);
          tx.deleteItems({ start: position, end: position });
          ranges = excludePosition(ranges, position);
        }
      }
      await Promise.all(writes);
      tx.saveRanges(ranges);
    }));
  }

  private async use<T>(run: () => Promise<T>): Promise<T | undefined> {
    if (this.failed) return;
    try {
      const result = await run();
      if (!this.failed) return result;
    } catch {
      // A failed mutation can leave older coverage in storage. Page from the daemon for this app session.
      this.failed = true;
    }
  }
}
