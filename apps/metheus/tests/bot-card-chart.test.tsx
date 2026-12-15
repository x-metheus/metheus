import { expect, test } from "bun:test";
import { MotionGlobalConfig, processFrame } from "motion/react";
import { act, type ComponentProps } from "react";
import { createRoot } from "react-dom/client";
import { CardRevision, type CommittedValues } from "../src/components/BotCardBoundary.tsx";
import { BotCardChart } from "../src/components/BotCardChart.tsx";
import { TimelineItem } from "../src/components/TimelineItem.tsx";
import { MessageScrollerProvider } from "../src/components/ui/message-scroller.tsx";
import { setMotion } from "../src/lib/appUiStore.ts";
import { DisplayLanguageProvider } from "../src/lib/i18n/displayLanguage.tsx";
import { motionLevels, type MotionLevel } from "../src/lib/motion.ts";
import { MotionProvider } from "../src/lib/MotionProvider.tsx";
import { motionTokens } from "../src/lib/motionTokens.ts";

type Points = ComponentProps<typeof BotCardChart>["points"];
const series: Points = [
  { label: "A", value: 0 }, { label: "B", value: 5 }, { label: "C", value: null },
  { label: "D", value: 10 }, { label: "E", value: 5 },
];

async function withChart(level: MotionLevel, run: (container: HTMLElement,
  render: (points: Points, revision?: number, live?: boolean, mount?: number) => Promise<void>) => Promise<void>) {
  const browser = document.defaultView!;
  const globals = {
    window: browser, IS_REACT_ACT_ENVIRONMENT: true,
    requestAnimationFrame: browser.requestAnimationFrame.bind(browser),
    cancelAnimationFrame: browser.cancelAnimationFrame.bind(browser),
  };
  const saved = Object.fromEntries(Object.keys(globals).map(key => [key, Reflect.get(globalThis, key)]));
  Object.assign(globalThis, globals);
  const container = document.createElement("div");
  document.body.append(container);
  // Exercise the WebView fallback for the enclosing row. Happy DOM rejects
  // Animation.finished on cancellation even if nobody requested that promise.
  const prototype = browser.HTMLElement.prototype;
  const animate = Object.getOwnPropertyDescriptor(prototype, "animate");
  Object.defineProperty(prototype, "animate", { configurable: true, value: undefined });
  const root = createRoot(container);
  const history = new Map<string, CommittedValues>();
  try {
    setMotion(level);
    await run(container, async (points, revision = 1, live = false, mount = 1) => {
      const chart = { label: "Time", period: "Week", unit: "min", points };
      await act(async () => root.render(
        <DisplayLanguageProvider preferredLanguages={["en"]}>
          <MotionProvider>
            <MessageScrollerProvider>
              <TimelineItem messageId="1" live={live}>
                <CardRevision key={`${revision}-${mount}`} id="chart" revision={revision} history={history} values={{ Chart: chart }}>
                  <BotCardChart {...chart} />
                </CardRevision>
              </TimelineItem>
            </MessageScrollerProvider>
          </MotionProvider>
        </DisplayLanguageProvider>,
      ));
    });
  } finally {
    await act(async () => root.unmount());
    setMotion("full");
    if (animate) Object.defineProperty(prototype, "animate", animate);
    else Reflect.deleteProperty(prototype, "animate");
    container.remove();
    Object.assign(globalThis, saved);
  }
}

test.each(motionLevels)("%s keeps the list focusable, centers one point and omits an all-null plot", async level => {
  await withChart(level, async (container, render) => {
    await render([{ label: "Only", value: 1234.5 }]);
    const plot = container.querySelector("svg")!;
    const dot = plot.querySelector("circle")!;
    expect(dot.getAttribute("cx")).toBe("50%");
    expect(dot.getAttribute("cy")).toBe("50%");
    plot.getBoundingClientRect = () => new window.DOMRect(90, 10, 140, 80);
    await act(async () => { plot.dispatchEvent(new window.PointerEvent("pointermove", { bubbles: true, clientX: 91 })); });
    expect(container.querySelector("[data-chart-readout]")?.textContent).toContain("1,234.5 min");
    const list = container.querySelector("dl")!;
    list.focus();
    expect(document.activeElement).toBe(list);
    expect(list.textContent).toContain("1,234.5 min");
    await render(series.map(point => ({ ...point, value: null })), 2);
    expect(container.querySelector("svg, [data-chart-readout]")).toBeNull();
    expect(container.querySelectorAll("dd")).toHaveLength(5);
    expect(container.querySelector("dl")?.tabIndex).toBe(0);
  });
});

test.each(motionLevels)("%s draws only on first live arrival and finishes immediately when motion changes", async level => {
  await withChart(level, async (container, render) => {
    const dots = () => container.querySelectorAll("circle").length;
    await render(series, 1, true);
    expect(dots()).toBe(level === "full" ? 1 : 4);
    await act(async () => setMotion("reduced"));
    expect(dots()).toBe(4);
    await act(async () => setMotion("full"));
    expect(dots()).toBe(4);
    await render(series, 1, false, 2);
    expect(dots()).toBe(4);
    await render(series, 2);
    expect(dots()).toBe(4);
    expect(container.querySelectorAll("g line")).toHaveLength(2);
  });
});

test("Full draws through each run, moves shared points and completes crossfades", async () => {
  const manual = MotionGlobalConfig.useManualTiming;
  MotionGlobalConfig.useManualTiming = true;
  try {
    await withChart("full", async (container, render) => {
      const duration = motionTokens.duration.slow * 1000;
      const frame = (t: number) => act(async () => processFrame(t * duration));
      const dots = () => container.querySelectorAll("circle");
      const height = () => parseFloat(dots()[1]!.getAttribute("cy")!);
      await frame(0);
      await render(series, 1, true);
      await frame(0.1);
      expect(dots().length).toBeGreaterThan(1);
      expect(dots().length).toBeLessThan(4);
      expect(container.querySelectorAll("g line")).toHaveLength(1);
      // Hovering the undrawn end shows no readout until the line reaches it.
      const plot = container.querySelector("svg")!;
      plot.getBoundingClientRect = () => new window.DOMRect(0, 0, 100, 80);
      const readout = () => container.querySelector("[data-chart-readout]")?.textContent;
      await act(async () => { plot.dispatchEvent(new window.PointerEvent("pointermove", { bubbles: true, clientX: 100 })); });
      expect(readout()).toBeUndefined();
      await frame(1);
      expect(dots()).toHaveLength(4);
      expect(readout()).toContain("E · 5 min");
      await act(async () => { plot.dispatchEvent(new window.PointerEvent("pointerleave", { bubbles: true })); });
      const revised = series.map(point => point.label === "B" ? { ...point, value: 10 } : point);
      await render(revised, 2);
      await frame(1.2);
      expect(height()).toBeGreaterThan(0);
      expect(height()).toBeLessThan(50);
      expect(container.querySelectorAll("g line")).toHaveLength(2);
      await frame(2);
      expect(height()).toBe(0);
      await render(revised.slice(1), 3);
      await frame(2.2);
      expect(dots()).toHaveLength(7);
      await frame(3);
      expect(dots()).toHaveLength(3);
    });
  } finally {
    if (manual === undefined) delete MotionGlobalConfig.useManualTiming;
    else MotionGlobalConfig.useManualTiming = manual;
  }
});

test.each(motionLevels)("%s moves compatible points only at Full and exposes the new reading immediately", async level => {
  await withChart(level, async (container, render) => {
    const height = () => container.querySelector('circle[cx="25%"]')?.getAttribute("cy");
    await render(series);
    expect(height()).toBe("50%");
    const revised = series.map(point => point.label === "B" ? { ...point, value: 10 } : point);
    await render(revised, 2);
    expect(container.querySelectorAll("dd")[1]?.textContent).toBe("10 min");
    expect(height()).toBe(level === "full" ? "50%" : "0%");
    expect(container.querySelectorAll("g line")).toHaveLength(2);
    expect(container.querySelectorAll("circle")).toHaveLength(4);
    await act(async () => setMotion("reduced"));
    expect(height()).toBe("0%");
    await act(async () => setMotion("full"));
    await render(revised, 2, false, 2);
    expect(height()).toBe("0%");
  });
});

test.each(motionLevels)("%s crossfades reordered labels and changed gaps unless Off, without connecting runs", async level => {
  await withChart(level, async (container, render) => {
    const lines = () => Array.from(container.querySelectorAll("g line"), line =>
      [line.getAttribute("x1"), line.getAttribute("x2")]);
    const original = [["0%", "25%"], ["75%", "100%"]];
    const changed = [["50%", "75%"], ["75%", "100%"]];
    await render(series);
    expect(lines()).toEqual(original);
    const reordered = [series[1]!, series[0]!, ...series.slice(2)];
    await render(reordered, 2);
    expect(lines()).toEqual(level === "off" ? original : [...original, ...original]);
    expect(container.querySelector("dt")?.textContent).toBe("B");
    const movedGap = [...reordered];
    movedGap[1] = { label: "A", value: null };
    movedGap[2] = { label: "C", value: 3 };
    await render(movedGap, 3);
    expect(lines()).toEqual(level === "off" ? changed : [...original, ...changed]);
    if (level !== "off") {
      expect(Array.from(container.querySelectorAll("svg > g[opacity]"), group => group.getAttribute("opacity"))).toEqual(["1", "0"]);
    }
    await act(async () => setMotion("off"));
    expect(lines()).toEqual(changed);
    await act(async () => setMotion("full"));
    expect(lines()).toEqual(changed);
  });
});
