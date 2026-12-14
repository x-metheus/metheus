import { resolveIdentity } from "@metheus/avatar";
import { catalog } from "@metheus/brand-avatars/catalog";
import { flushSync } from "react-dom";
import { createRoot } from "react-dom/client";
import { BotAvatar } from "../../src/components/BotAvatar.tsx";

// Count browser requests (including outstanding ones), without creating a measurement loop.
const request = window.requestAnimationFrame.bind(window);
const cancel = window.cancelAnimationFrame.bind(window);
const pending = new Set<number>();
const callbacks: number[] = [];
const timestamps: number[] = [];
window.requestAnimationFrame = callback => {
  const id = request(time => {
    pending.delete(id);
    const start = performance.now();
    callback(time);
    callbacks.push(performance.now() - start);
    timestamps.push(time);
  });
  pending.add(id);
  return id;
};
window.cancelAnimationFrame = id => {
  pending.delete(id);
  cancel(id);
};

const root = createRoot(document.querySelector("main")!);
const styles = [...catalog.values()];
const rows = Array.from({ length: 120 }, (_, index) =>
  resolveIdentity(styles[index % styles.length]!, { seed: `row-${index}` }));
const snapshots = () => Array.from(document.querySelectorAll("svg"), svg => svg.innerHTML);
let before: string[];

Object.assign(window, {
  mount(count: number, live: number, offscreen: boolean) {
    flushSync(() => root.render(
      <div style={{ height: 640, overflow: "hidden" }}>
        {offscreen && <div style={{ height: 700 }} />}
        {rows.slice(0, count).map((avatar, i) =>
          <div key={avatar.seed} style={{ height: count === 1 ? 32 : 64, display: "flex", alignItems: "center" }}>
            <BotAvatar botId={avatar.seed} avatar={avatar} size={count === 1 ? 32 : 52} interactive
              frame={i < live ? { pose: "replying" } : undefined} />
          </div>)}
      </div>,
    ));
  },
  begin() {
    before = snapshots();
    callbacks.length = timestamps.length = 0;
  },
  finish() {
    const intervals = timestamps.slice(1).map((time, i) => time - timestamps[i]!);
    return JSON.stringify({ hidden: document.hidden, pending: pending.size, callbacks, intervals,
      mounted: before.length, changed: snapshots().filter((svg, i) => svg !== before[i]).length });
  },
});
