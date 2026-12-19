import { desktopProtocolVersion } from "./daemonIpc.ts";
import { TimelineCache, type CachedTimelineItem, type PositionRange, type TimelineCacheKey, type TimelineCacheStore } from "./timelineCache.ts";

const itemsStore = "items";
const rangesStore = "ranges";
const cachedAtIndex = "cachedAt";

// Timeline positions are decimal i64 strings. Padded keys sort numerically without losing precision.
const positionKey = (position: bigint) => position.toString().padStart(19, "0");

function prefix(key: string[]): IDBKeyRange {
  // An array sorts above any string or number that can follow this prefix.
  return IDBKeyRange.bound(key, [...key, []], false, true);
}

function requestResult<T>(request: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

function readNewest(
  store: IDBObjectStore, bounds: IDBKeyRange, limit: number,
): Promise<CachedTimelineItem[]> {
  const request = store.openCursor(bounds, "prev");
  const records: CachedTimelineItem[] = [];
  return new Promise((resolve, reject) => {
    request.onerror = () => reject(request.error);
    request.onsuccess = () => {
      const cursor = request.result;
      if (!cursor) {
        resolve(records);
        return;
      }
      records.push(cursor.value as CachedTimelineItem);
      if (records.length === limit) resolve(records);
      else cursor.continue();
    };
  });
}

function indexedTimelineCacheStore(): TimelineCacheStore {
  let open: Promise<IDBDatabase> | undefined;

  function database(): Promise<IDBDatabase> {
    open ??= new Promise<IDBDatabase>((resolve, reject) => {
      const request = indexedDB.open("metheus-conversation-timeline", 1);
      let blocked = false;
      request.onblocked = () => {
        blocked = true;
        reject(new Error("The Conversation cache database is blocked."));
      };
      request.onupgradeneeded = () => {
        const db = request.result;
        const items = db.createObjectStore(itemsStore, { keyPath: ["daemon", "bot", "position"] });
        items.createIndex(cachedAtIndex, ["daemon", "bot", "cachedAt"]);
        db.createObjectStore(rangesStore);
      };
      request.onerror = () => reject(request.error);
      request.onsuccess = () => {
        const db = request.result;
        if (blocked) {
          db.close();
          return;
        }
        db.onversionchange = () => { db.close(); open = undefined; };
        resolve(db);
      };
    }).catch((error: unknown) => {
      open = undefined;
      throw error;
    });
    return open;
  }

  async function transaction<T>(mode: IDBTransactionMode, work: (tx: IDBTransaction) => Promise<T>): Promise<T> {
    const db = await database();
    const tx = db.transaction([itemsStore, rangesStore], mode);
    const committed = new Promise<void>((resolve, reject) => {
      tx.oncomplete = () => resolve();
      tx.onabort = () => reject(tx.error ?? new Error("The Conversation cache transaction was aborted."));
    });
    try {
      const [result] = await Promise.all([work(tx), committed]);
      return result;
    } catch (error) {
      try { tx.abort(); } catch { /* The transaction already finished. */ }
      throw error;
    }
  }

  return {
    withBot: ({ daemon, bot }: TimelineCacheKey, mode, run) => {
      if (typeof indexedDB === "undefined") {
        return run({
          ranges: async () => [],
          saveRanges: () => {},
          newestItems: async () => [],
          remember: async () => {},
          deleteItems: () => {},
          newestExpired: async () => undefined,
        });
      }
      return transaction(mode, async tx => {
        const key = [daemon, bot];
        const items = tx.objectStore(itemsStore);
        const ranges = tx.objectStore(rangesStore);
        const bounds = ({ start, end }: PositionRange) => IDBKeyRange.bound([...key, positionKey(start)], [...key, positionKey(end)]);
        return run({
          ranges: async () => await requestResult<PositionRange[] | undefined>(ranges.get(key)) ?? [],
          saveRanges: next => { ranges.put(next, key); },
          newestItems: (range, limit) => readNewest(items, bounds(range), limit),
          remember: async record => {
            const position = positionKey(BigInt(record.item.position));
            // Replace retired links without extending retention on a repeated page read.
            const previous = await requestResult<CachedTimelineItem | undefined>(items.get([...key, position]));
            items.put({ daemon, bot, position, item: record.item, cachedAt: previous?.cachedAt ?? record.cachedAt });
          },
          deleteItems: range => { items.delete(bounds(range)); },
          newestExpired: async cutoff => {
            const expired = IDBKeyRange.bound([...key, -Infinity], [...key, cutoff], false, true);
            const keys = await requestResult(items.index(cachedAtIndex).getAllKeys(expired)) as [string, string, string][];
            let latest: string | undefined;
            for (const [, , position] of keys) {
              if (latest === undefined || latest < position) latest = position;
            }
            if (latest !== undefined) return BigInt(latest);
          },
        });
      });
    },
    daemons: () => typeof indexedDB === "undefined" ? Promise.resolve([]) : transaction("readonly", async tx => {
      const keys = await requestResult(tx.objectStore(rangesStore).getAllKeys()) as [string, string][];
      return [...new Set(keys.map(([daemon]) => daemon))];
    }),
    bots: daemon => typeof indexedDB === "undefined" ? Promise.resolve([]) : transaction("readonly", async tx => {
      const keys = await requestResult(tx.objectStore(rangesStore).getAllKeys(prefix([daemon]))) as [string, string][];
      return keys.map(([, bot]) => bot);
    }),
    remove: (daemon, bot) => typeof indexedDB === "undefined" ? Promise.resolve() : transaction("readwrite", async tx => {
      const bounds = prefix(bot === undefined ? [daemon] : [daemon, bot]);
      tx.objectStore(itemsStore).delete(bounds);
      tx.objectStore(rangesStore).delete(bounds);
    }),
  };
}

export const desktopTimelineCache = new TimelineCache(indexedTimelineCacheStore(), desktopProtocolVersion);
