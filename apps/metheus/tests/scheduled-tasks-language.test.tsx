import { expect, jest, spyOn, test } from "bun:test";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Window, type HTMLButtonElement as BrowserButton } from "happy-dom";
import { act, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { ScheduledTasks } from "../src/components/ScheduledTasks.tsx";
import { AgentConversationView } from "../src/components/AgentConversation.tsx";
import { createConversationFeed } from "../src/lib/conversationSession.ts";
import type { ScheduledRunFailure, ScheduledTask, ScheduledTasksList, ScheduleRecurrence } from "../src/lib/agentDaemon.ts";
import { daemonQueries } from "../src/lib/daemonQueries.ts";
import { recordDaemonHealthProtocol } from "../src/lib/daemonProtocol.ts";
import { closeSettings, useAppUi } from "../src/lib/appUiStore.ts";
import { DisplayLanguageProvider, useDisplayLanguage } from "../src/lib/i18n/displayLanguage.tsx";
import { installNativeFixture } from "./helpers/native-daemon.ts";
import { waitForText } from "./helpers/waitForText.ts";

const baseUrl = "https://daemon.example";
const botId = "fixture-bot";

function ChooseJapanese() {
  const { setPreference } = useDisplayLanguage();
  return <button onClick={() => setPreference("ja")}>日本語</button>;
}

const scope = { expectedOrigin: baseUrl, connectionGeneration: "0" };

type SwitchPanel = (id: string, connection: typeof scope) => Promise<void>;

async function withPanel(tasks: ScheduledTask[] | ScheduledTasksList | undefined, run: (browser: Window, switchPanel: SwitchPanel) => Promise<void>, content?: ReactNode, language = "en", protocol = 9) {
  recordDaemonHealthProtocol(scope, protocol);
  const browser = new Window({ url: "http://127.0.0.1:7322" });
  const element = browser.document.createElement("div");
  browser.document.body.append(element);
  const globals = {
    window: browser, document: browser.document, localStorage: browser.localStorage,
    HTMLElement: browser.HTMLElement, Element: browser.Element, Node: browser.Node,
    MutationObserver: browser.MutationObserver, ResizeObserver: browser.ResizeObserver,
    requestAnimationFrame: browser.requestAnimationFrame.bind(browser),
    cancelAnimationFrame: browser.cancelAnimationFrame.bind(browser),
    IS_REACT_ACT_ENVIRONMENT: true,
  };
  const previous = Object.fromEntries(Object.keys(globals).map(key => [key, Reflect.get(globalThis, key)]));
  Object.assign(globalThis, globals);
  const query = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, enabled: tasks !== undefined } } });
  if (tasks) query.setQueryData(daemonQueries.scheduledTasks(scope, botId).queryKey, Array.isArray(tasks) ? { plans: tasks, failures: [] } : tasks);
  const root = createRoot(element as unknown as HTMLElement);
  try {
    const render = async (id: string, connection: typeof scope) => act(async () => root.render(
      <QueryClientProvider client={query}>
        <DisplayLanguageProvider preferredLanguages={[language]}>
          <ChooseJapanese />
          {content ?? <ScheduledTasks scope={connection} botId={id} close={() => {}} />}
        </DisplayLanguageProvider>
      </QueryClientProvider>,
    ));
    await render(botId, scope);
    await run(browser, async (id, connection) => {
      recordDaemonHealthProtocol(connection, protocol);
      query.setQueryData(daemonQueries.scheduledTasks(connection, id).queryKey, { plans: [], failures: [] });
      await render(id, connection);
    });
  } finally {
    await act(async () => root.unmount());
    query.clear();
    Object.assign(globalThis, previous);
    await browser.close();
  }
}

test("the drawer probes without opening an idle Bot Screen and explains older or ordinary daemons", async () => {
  const restore = installNativeFixture({ baseUrl });
  const fetcher = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json({ botComputer: "available", screen: "idle" }))
    .mockResolvedValueOnce(Response.json({ botComputer: "available" }))
    .mockResolvedValueOnce(Response.json({ botComputer: "unsupported" }));
  try {
    for (const [version, reason, disabled] of [
      [10, "Update the Agent Daemon", true],
      [11, "Screen is idle", false],
      [11, "Update the Agent Daemon", true],
      [11, "This Agent Daemon does not provide a Bot Computer", true],
    ] as const) {
      await withPanel([], async browser => {
        const panel = browser.document.querySelector("aside")!;
        await waitForText(() => panel.textContent, reason);
        expect([...panel.querySelectorAll("button")].find(button => button.textContent === "Open screen")?.disabled).toBe(disabled);
        expect(panel.querySelector("img")).toBeNull();
      }, undefined, "en", version);
    }
    expect(fetcher.mock.calls.map(([url]) => url)).toEqual(Array(3).fill(`${baseUrl}/bots/${botId}/capabilities`));
  } finally {
    fetcher.mockRestore();
    restore();
  }
});

test("opening starts a preview on demand and stopping leaves the desktop running", async () => {
  const restore = installNativeFixture({ baseUrl });
  const fetcher = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json({ botComputer: "available", screen: "idle" }))
    .mockResolvedValueOnce(Response.json({ botComputer: "available", screen: "active" }))
    .mockResolvedValueOnce(Response.json({ botComputer: "available", jpeg: "/9j/QQ==" }))
    .mockResolvedValueOnce(Response.json({ botComputer: "available", screen: "active" }));
  try {
    await withPanel([], async browser => {
      const panel = browser.document.querySelector("aside")!;
      const click = async (text: string) => act(async () => [...panel.querySelectorAll("button")].find(button => button.textContent === text)!.click());
      await waitForText(() => panel.textContent, "Screen is idle");
      await click("Open screen");
      await waitForText(() => panel.textContent, "Stop preview");
      expect(panel.querySelector("img")?.getAttribute("src")).toBe("data:image/jpeg;base64,/9j/QQ==");
      await click("Stop preview");
      expect(panel.querySelector("img")).toBeNull();
      expect(panel.textContent).toContain("Screen is active");
      expect(fetcher.mock.calls.filter(([url]) => String(url).includes("/computer/"))
        .map(([url, options]) => [url, options?.method ?? "GET"])).toEqual([
        [`${baseUrl}/bots/${botId}/computer/open`, "POST"],
        [`${baseUrl}/bots/${botId}/computer/thumbnail`, "GET"],
      ]);
    }, undefined, "en", 11);
  } finally {
    fetcher.mockRestore();
    restore();
  }
});

test("watching shows changing read-only frames, scales, reconnects and closes without restarting preview", async () => {
  const restore = installNativeFixture({ baseUrl });
  const active = () => Response.json({ botComputer: "available", screen: "active" });
  let frames!: ReadableStreamDefaultController<Uint8Array>;
  const live = () => new Response(new ReadableStream<Uint8Array>({ start(controller) { frames = controller; } }), {
    headers: { "content-type": "text/event-stream" },
  });
  const send = (jpeg: string) => act(async () => frames.enqueue(new TextEncoder().encode(`event: frame\ndata: ${JSON.stringify({ jpeg })}\n\n`)));
  const fetcher = spyOn(globalThis, "fetch").mockImplementation((async url => String(url).endsWith("/watch") ? live() : active()) as typeof fetch);
  try {
    await withPanel([], async browser => {
      const { document } = browser;
      const click = (label: string) => act(async () => [...document.querySelectorAll("button")].find(button => button.textContent === label)!.click());
      const image = () => document.querySelector('[role="dialog"] img');
      await waitForText(() => document.body.textContent, "Screen is active");
      await click("Watch live");
      await send("/9j/QQ==");
      expect(image()?.getAttribute("src")).toBe("data:image/jpeg;base64,/9j/QQ==");
      expect(document.querySelector('[role="dialog"]')?.textContent).toContain("Read-only");
      expect(document.querySelector('[role="dialog"]')?.textContent).toContain("Taking control pauses all computer work by this Bot.");
      await click("Actual size");
      await send("/9j/Qg==");
      expect(image()?.getAttribute("src")).toBe("data:image/jpeg;base64,/9j/Qg==");
      await click("Fit to window");
      await act(async () => frames.enqueue(new TextEncoder().encode("event: unchanged\ndata: {}\n\n")));
      expect(image()?.getAttribute("src")).toBe("data:image/jpeg;base64,/9j/Qg==");
      await act(async () => frames.close());
      expect(image()).toBeNull();
      await click("Reconnect");
      await send("/9j/Qw==");
      expect(image()?.getAttribute("src")).toBe("data:image/jpeg;base64,/9j/Qw==");
      await act(async () => {
        Object.defineProperty(document, "hidden", { value: true, configurable: true });
        document.dispatchEvent(new browser.Event("visibilitychange"));
      });
      expect(image()).toBeNull();
      expect(fetcher.mock.calls.at(-1)?.[1]?.signal?.aborted).toBe(true);
      await act(async () => {
        Object.defineProperty(document, "hidden", { value: false });
        document.dispatchEvent(new browser.Event("visibilitychange"));
      });
      expect(image()).toBeNull();
      await send("/9j/RA==");
      expect(image()?.getAttribute("src")).toBe("data:image/jpeg;base64,/9j/RA==");
      await click("日本語");
      expect(document.querySelector('[role="dialog"]')?.textContent).toContain("読み取り専用");
      await click("ビューアーを閉じる");
      expect(document.querySelector("img")).toBeNull();
      const streams = fetcher.mock.calls.filter(([url]) => String(url).includes("/computer/"));
      expect(streams.map(([url]) => url)).toEqual(Array(3).fill(`${baseUrl}/bots/${botId}/computer/watch`));
      expect(streams[2]![1]?.signal?.aborted).toBe(true);
    }, undefined, "en", 11);
  } finally {
    fetcher.mockRestore();
    restore();
  }
});

test("drawer handback uses the displayed pause once and never applies a delayed gesture to a later pause", async () => {
  const restore = installNativeFixture({ baseUrl });
  let events!: ReadableStreamDefaultController<Uint8Array>;
  const posts: unknown[] = [];
  const fetcher = spyOn(globalThis, "fetch").mockImplementation((async (url, init) => {
    if (String(url).endsWith("/control")) {
      posts.push(JSON.parse(String(init?.body)));
      return new Response(null, { status: 202 });
    }
    if (String(url).endsWith("/controller")) {
      return new Response(new ReadableStream<Uint8Array>({ start(controller) { events = controller; } }), {
        headers: { "content-type": "text/event-stream" },
      });
    }
    return Response.json({ botComputer: "paused" });
  }) as typeof fetch);
  const connection = crypto.randomUUID();
  const state = (status: string, revision = crypto.randomUUID()) => act(async () => {
    const data = { connection, revision, status, controller: false };
    events.enqueue(new TextEncoder().encode(`event: control\ndata: ${JSON.stringify(data)}\n\n`));
  });
  try {
    await withPanel([], async ({ document }) => {
      const handback = () => [...document.querySelectorAll("button")].find(button => button.textContent === "Hand back");
      expect(handback()?.disabled ?? true).toBe(true);
      await state("stopping");
      expect(handback()?.disabled ?? true).toBe(true);
      const revision = crypto.randomUUID();
      await state("paused", revision);
      await act(async () => { handback()!.click(); handback()?.click(); });
      expect(posts).toEqual([{ connection, revision, action: "handback" }]);
      await state("handing_back");
      await state("running");
      expect(document.body.textContent).toContain("The Bot has control");
      expect(document.body.textContent).not.toContain("waiting for handback");
      expect(document.body.textContent).toContain("check what changed");
      await state("controlled");
      await state("paused");
      expect(posts).toHaveLength(1);
    }, undefined, "en", 11);
  } finally {
    fetcher.mockRestore();
    restore();
  }
});

test("Conversation offers localized help without watching and binds each choice to the originating request", async () => {
  const restore = installNativeFixture({ baseUrl, protocol: { version: 11, minDaemonVersion: 10 } });
  const bot = { id: botId, name: "Reports", duties: null, allowAutonomousTaskCreation: true };
  const reason = "Complete verification in the supplier window.";
  const request = crypto.randomUUID();
  const connection = crypto.randomUUID();
  const revision = crypto.randomUUID();
  const computer: unknown[] = [];
  const fetcher = spyOn(globalThis, "fetch").mockImplementation((async (url, init) => {
    const path = new URL(String(url)).pathname;
    if (path === "/health") return Response.json({ service: "metheus-agent-daemon", protocolVersion: 11, instanceId: "412" });
    if (path === `/bots/${botId}`) return Response.json({ bot, cursor: "1", hasEarlier: false, unsettled: [], work: [], provisional: [], items: [
      { kind: "computer_help", position: "1", settled: false, help: { id: request, reason: { kind: "request", text: reason }, status: "pending" } },
      { kind: "computer_help", position: "2", settled: true, help: { id: "earlier", reason: { kind: "verification" }, status: "cancelled" } },
    ] });
    if (path.endsWith("/events")) return new Response(new ReadableStream(), { headers: { "content-type": "text/event-stream" } });
    if (path.includes("/computer/")) computer.push([path, init?.body ? JSON.parse(String(init.body)) : null]);
    if (path.endsWith("/controller")) return new Response(new ReadableStream({ start(controller) {
      controller.enqueue(new TextEncoder().encode(`event: control\ndata: ${JSON.stringify({ connection, revision, status: "running", controller: false })}\n\n`));
    } }), { headers: { "content-type": "text/event-stream" } });
    return new Response(null, { status: path.endsWith("/control") ? 202 : 204 });
  }) as typeof fetch);
  try {
    for (const [language, takeover, cancel] of [
      ["en", "Take control", "Cancel work"], ["zh-Hans", "接管屏幕", "取消工作"],
      ["zh-Hant", "接管螢幕", "取消工作"], ["ja", "手動操作に切り替える", "作業をキャンセル"],
    ] as const) {
      computer.length = 0;
      await withPanel([], async browser => {
        const { document } = browser;
        await waitForText(() => document.body.textContent, reason);
        expect(document.querySelector('[role="dialog"]')).toBeNull();
        expect(computer).toEqual([]);
        const button = (text: string) => [...document.querySelectorAll("button")].find(b => b.textContent === text)!;
        expect(button(takeover).disabled).toBe(false);
        expect(button(cancel).disabled).toBe(false);
        if (language === "en") {
          expect(document.body.textContent).toContain("Complete the verification in the browser.");
          expect(document.body.textContent).toContain("Taking control pauses all computer work by this Bot.");
          await act(async () => button(takeover).click());
          expect(computer).toEqual([[`/bots/${botId}/computer/controller`, null], [`/bots/${botId}/computer/control`, { action: "assist", connection, revision, request }]]);
          expect(document.querySelector('[role="dialog"]')).not.toBeNull();
          expect(document.querySelector("img")).toBeNull();
        } else {
          await act(async () => button(cancel).click());
          expect(computer).toEqual([[`/bots/${botId}/computer/cancel`, { request }]]);
        }
      }, <AgentConversationView bot={bot} scope={scope} feed={createConversationFeed()} target={undefined}
        onMissing={() => {}} onScheduledTasksChanged={() => {}} />, language, 11);
    }
  } finally {
    fetcher.mockRestore();
    restore();
  }
});

test("takeover waits for a grant and private frame, maps fitted input and closes without handing back", async () => {
  const restore = installNativeFixture({ baseUrl });
  let events!: ReadableStreamDefaultController<Uint8Array>;
  let paused = false;
  const posts: Record<string, unknown>[] = [];
  const fetcher = spyOn(globalThis, "fetch").mockImplementation((async (url, init) => {
    if (String(url).endsWith("/control")) {
      const body = JSON.parse(String(init?.body));
      posts.push(body);
      return new Response(null, { status: ["takeover", "reopen", "handback"].includes(body.action) ? 202 : 204 });
    }
    if (String(url).endsWith("/watch") || String(url).endsWith("/controller")) {
      return new Response(new ReadableStream<Uint8Array>({ start(controller) { events = controller; } }), {
        headers: { "content-type": "text/event-stream" },
      });
    }
    return Response.json(paused ? { botComputer: "paused" } : { botComputer: "available", screen: "active" });
  }) as typeof fetch);
  const send = (name: string, data: unknown) => act(async () => events.enqueue(new TextEncoder().encode(`event: ${name}\ndata: ${JSON.stringify(data)}\n\n`)));
  const connection = crypto.randomUUID();
  const revision = crypto.randomUUID();
  const state = (status: string, controller: boolean) => send("control", { connection, revision, status, controller });
  try {
    await withPanel([], async browser => {
      const { document } = browser;
      const click = (label: string) => act(async () => [...document.querySelectorAll("button")].find(button => button.textContent === label)!.click());
      await click("Watch live");
      await send("frame", { jpeg: "/9j/QQ==" });
      await click("Take control");
      await state("running", false);
      await state("stopping", true);
      expect(document.body.textContent).toContain("Stopping");
      expect(document.querySelector("img")).toBeNull();
      expect(document.querySelector("textarea")).toBeNull();
      expect(posts).toEqual([{ connection, revision, action: "takeover" }]);
      await state("controlled", true);
      expect(document.querySelector("textarea")).toBeNull();
      await send("frame", { jpeg: "/9j/Qg==" });
      const image = document.querySelector("img")!;
      expect(image.getAttribute("src")).toEndWith("/9j/Qg==");
      image.getBoundingClientRect = () => new browser.DOMRect(10, 20, 640, 600);
      await act(async () => { image.dispatchEvent(new browser.PointerEvent("pointerdown", { bubbles: true, clientX: 330, clientY: 220, button: 0 })); });
      expect(posts.at(-1)).toEqual({ connection, revision, action: "event", event: { kind: "button", pressed: true, button: 1, x: 640, y: 200 } });
      const keyboard = document.querySelector("textarea")!;
      // Happy DOM does not emulate WebKit's conversion of typed spaces to
      // non-breaking spaces in a nowrap textarea. Guard the override as well.
      expect(keyboard.classList.contains("whitespace-pre-wrap")).toBe(true);
      for (const text of [" ", "  ", "\u00a0"]) {
        await act(async () => {
          keyboard.value = text;
          keyboard.dispatchEvent(new browser.InputEvent("input", { bubbles: true, data: text }));
        });
        expect(posts.at(-1)).toEqual({ connection, revision, action: "input", text });
      }
      await act(async () => {
        keyboard.value = "中文English";
        keyboard.dispatchEvent(new browser.InputEvent("input", { bubbles: true, data: keyboard.value }));
      });
      expect(posts.at(-1)).toEqual({ connection, revision, action: "input", text: "中文English" });
      await act(async () => {
        keyboard.value = "输入法";
        keyboard.dispatchEvent(new browser.InputEvent("input", { bubbles: true, isComposing: true }));
      });
      expect(posts.at(-1)?.text).toBe("中文English");
      await act(async () => {
        keyboard.dispatchEvent(Object.assign(new browser.CompositionEvent("compositionend", { bubbles: true }), { data: "输入法" }));
      });
      expect(posts.at(-1)?.text).toBe("输入法");
      await act(async () => {
        image.dispatchEvent(Object.assign(new browser.MouseEvent("wheel", { clientX: 330, clientY: 220 }), { deltaX: 0, deltaY: -120 }));
      });
      expect(posts.at(-1)?.event).toEqual({ kind: "wheel", x: 640, y: 200, dx: 0, dy: -1 });
      paused = true;
      await click("Close viewer");
      expect(document.querySelector("img")).toBeNull();
      expect(document.body.textContent).toContain("Re-enter");
      expect(posts.some(p => p.action === "handback")).toBe(false);
      expect(fetcher.mock.calls.find(([url]) => String(url).endsWith("/controller"))?.[1]?.signal?.aborted).toBe(true);
      await click("Re-enter");
      const count = posts.length;
      await state("stopping", false);
      expect(posts).toHaveLength(count);
      await state("paused", false);
      expect(posts.at(-1)?.action).toBe("takeover");
      await state("failed_to_stop", false);
      expect(document.body.textContent).toContain("could not confirm");
      expect(document.querySelector("textarea")).toBeNull();
      await click("Re-enter");
      await send("control", { connection, revision, status: "failed_to_stop", controller: false, reason: "screen_lost" });
      expect(document.body.textContent).toContain("desktop was lost");
      await click("Restart screen");
      expect(posts.at(-1)?.action).toBe("reopen");
      const queued = { connection, revision, status: "stopping", controller: true, reason: "screen_limit" };
      const waiting = posts.length;
      const signal = fetcher.mock.calls.filter(([url]) => String(url).endsWith("/controller")).at(-1)?.[1]?.signal;
      jest.useFakeTimers();
      try {
        await send("control", queued);
        await act(async () => { jest.advanceTimersByTime(12_000); });
        expect(document.body.textContent).toContain("screen limit");
        expect(signal?.aborted).toBe(false);
      } finally {
        jest.useRealTimers();
      }
      await click("Cancel wait");
      expect(signal?.aborted).toBe(true);
      expect(posts).toHaveLength(waiting);
      await click("Re-enter");
      await send("control", { connection, revision, status: "failed_to_stop", controller: false, reason: "screen_lost" });
      await click("Restart screen");
      const requested = posts.length;
      await send("control", queued);
      await send("frame", { jpeg: "/9j/RA==" });
      expect(document.querySelector("img")).toBeNull();
      expect(document.querySelector("textarea")).toBeNull();
      await state("controlled", true);
      expect(posts).toHaveLength(requested);
      await send("frame", { jpeg: "/9j/Qw==" });
      await click("Hand back");
      expect(posts.at(-1)?.action).toBe("handback");
      await send("frame", { jpeg: "/9j/RA==" });
      expect(document.querySelector("img")).toBeNull();
      await state("running", false);
      expect(document.body.textContent).toContain("The Bot has control");
    }, undefined, "en", 11);
  } finally {
    fetcher.mockRestore();
    restore();
  }
});

test.each(["bot", "connection"])("a %s change ends a queued-then-active viewer and clears the last frame", async change => {
  const restore = installNativeFixture({ baseUrl });
  const frame = new TextEncoder().encode('event: frame\ndata: {"jpeg":"/9j/QQ=="}\n\n');
  const fetcher = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json({ botComputer: "available", screen: "idle" }))
    .mockResolvedValueOnce(Response.json({ botComputer: "temporarily_unavailable" }))
    .mockResolvedValueOnce(Response.json({ botComputer: "available", screen: "queued" }))
    .mockResolvedValueOnce(Response.json({ botComputer: "available", screen: "active" }))
    .mockResolvedValueOnce(new Response(new ReadableStream({ start(controller) { controller.enqueue(frame); } }), {
      headers: { "content-type": "text/event-stream" },
    }))
    .mockResolvedValueOnce(Response.json({ botComputer: "unsupported" }));
  try {
    jest.useFakeTimers();
    await withPanel([], async (browser, switchPanel) => {
      const { document } = browser;
      await act(async () => [...document.querySelectorAll("button")].find(button => button.textContent === "Watch live")!.click());
      expect(document.body.textContent).toContain("screen limit");
      expect(document.querySelector("img")).toBeNull();
      await act(async () => { jest.advanceTimersByTime(2000); });
      expect(document.querySelector("img")?.getAttribute("src")).toEndWith("/9j/QQ==");
      const signal = fetcher.mock.calls.at(-1)?.[1]?.signal;
      expect(fetcher.mock.calls.filter(([, init]) => init?.method === "POST")).toHaveLength(1);
      const next = change === "bot" ? scope : { ...scope, connectionGeneration: "1" };
      const reset = installNativeFixture({ baseUrl, bootstrap: { connectionGeneration: next.connectionGeneration } });
      try {
        await switchPanel(change === "bot" ? "other" : botId, next);
        expect(signal?.aborted).toBe(true);
        expect(document.querySelector("img")).toBeNull();
        expect(document.querySelector('[role="dialog"]')).toBeNull();
      } finally { reset(); }
    }, undefined, "en", 11);
  } finally {
    jest.useRealTimers();
    fetcher.mockRestore();
    restore();
  }
});

test("preview samples changing frames only while visible, without opening for background activity", async () => {
  const restore = installNativeFixture({ baseUrl });
  const active = () => Response.json({ botComputer: "available", screen: "active" });
  const fetcher = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json({ botComputer: "available", screen: "idle" }))
    .mockResolvedValueOnce(active()).mockResolvedValueOnce(active())
    .mockResolvedValueOnce(Response.json({ botComputer: "available", jpeg: "/9j/QQ==" }))
    .mockResolvedValueOnce(Response.json({ botComputer: "available", jpeg: "/9j/Qg==" }))
    .mockResolvedValueOnce(active());
  try {
    jest.useFakeTimers();
    await withPanel([], async browser => {
      const panel = browser.document.querySelector("aside")!;
      const advance = (ms: number) => act(async () => { jest.advanceTimersByTime(ms); });
      await advance(5000);
      expect(panel.textContent).toContain("Screen is active");
      expect(fetcher.mock.calls.every(([url]) => String(url).endsWith("/capabilities"))).toBe(true);
      await act(async () => [...panel.querySelectorAll("button")].find(button => button.textContent === "Open screen")!.click());
      await advance(1000);
      expect(panel.querySelector("img")?.getAttribute("src")).toEndWith("/9j/QQ==");
      await advance(1000);
      expect(panel.querySelector("img")?.getAttribute("src")).toEndWith("/9j/Qg==");
      await act(async () => {
        Object.defineProperty(browser.document, "hidden", { value: true });
        browser.document.dispatchEvent(new browser.Event("visibilitychange"));
      });
      expect(panel.querySelector("img")).toBeNull();
      await advance(20_000);
      expect(fetcher.mock.calls).toHaveLength(5);
    }, undefined, "en", 11);
  } finally {
    jest.useRealTimers();
    fetcher.mockRestore();
    restore();
  }
});

test.each(["bot", "connection"])("a %s change clears the preview and rejects an in-flight frame", async change => {
  const restore = installNativeFixture({ baseUrl });
  const active = () => Response.json({ botComputer: "available", screen: "active" });
  const late = Promise.withResolvers<Response>();
  const fetcher = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(active()).mockResolvedValueOnce(active())
    .mockResolvedValueOnce(Response.json({ botComputer: "available", jpeg: "/9j/QQ==" }))
    .mockReturnValueOnce(late.promise)
    .mockResolvedValueOnce(Response.json({ botComputer: "unsupported" }));
  try {
    jest.useFakeTimers();
    await withPanel([], async (browser, switchPanel) => {
      const panel = browser.document.querySelector("aside")!;
      await act(async () => [...panel.querySelectorAll("button")].find(button => button.textContent === "Open screen")!.click());
      expect(panel.querySelector("img")?.getAttribute("src")).toEndWith("/9j/QQ==");
      await act(async () => { jest.advanceTimersByTime(2000); });
      const signal = fetcher.mock.calls.at(-1)?.[1]?.signal;
      expect(signal?.aborted).toBe(false);
      const next = change === "bot" ? scope : { ...scope, connectionGeneration: "1" };
      const reset = installNativeFixture({ baseUrl, bootstrap: { connectionGeneration: next.connectionGeneration } });
      try {
        await switchPanel(change === "bot" ? "other" : botId, next);
        expect(signal?.aborted).toBe(true);
        expect(panel.querySelector("img") === null).toBe(true);
        await act(async () => late.resolve(Response.json({ botComputer: "available", jpeg: "/9j/Qg==" })));
        expect(panel.querySelector("img") === null).toBe(true);
        expect(panel.textContent).toContain("does not provide a Bot Computer");
      } finally { reset(); }
    }, undefined, "en", 11);
  } finally {
    jest.useRealTimers();
    fetcher.mockRestore();
    restore();
  }
});

test.each(["revoked", "paused", "invalid", "undecodable"])("the drawer drops a previously displayed frame when the next response is %s", async result => {
  const restore = installNativeFixture({ baseUrl });
  const active = () => Response.json({ botComputer: "available", screen: "active" });
  const fetcher = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(active()).mockResolvedValueOnce(active())
    .mockResolvedValueOnce(Response.json({ botComputer: "available", jpeg: "/9j/QQ==" }))
    .mockResolvedValueOnce(result === "revoked" ? new Response(null, { status: 401 }) : Response.json({
      botComputer: result === "paused" ? "paused" : "available", jpeg: result === "invalid" ? "invalid" : "/9j/Qg==",
    })).mockResolvedValueOnce(new Response(new ReadableStream(), { headers: { "content-type": "text/event-stream" } }));
  try {
    jest.useFakeTimers();
    await withPanel([], async browser => {
      const panel = browser.document.querySelector("aside")!;
      await act(async () => [...panel.querySelectorAll("button")].find(button => button.textContent === "Open screen")!.click());
      expect(panel.querySelector("img")?.getAttribute("src")).toEndWith("/9j/QQ==");
      await act(async () => { jest.advanceTimersByTime(2000); });
      if (result === "undecodable") await act(async () => { panel.querySelector("img")!.dispatchEvent(new browser.Event("error")); });
      expect(panel.querySelector("img") === null).toBe(true);
      expect(panel.textContent).toContain(result === "paused" ? "paused during takeover" : "temporarily unavailable");
      await act(async () => { jest.advanceTimersByTime(10_000); });
      expect(fetcher.mock.calls.filter(([url]) => !String(url).endsWith("/controller"))).toHaveLength(4);
    }, undefined, "en", 11);
  } finally {
    jest.useRealTimers();
    fetcher.mockRestore();
    restore();
  }
});

test.each([
  ["en", "Open screen", "Cancel request"],
  ["zh-Hans", "打开屏幕", "取消排队"],
  ["zh-Hant", "開啟螢幕", "取消排隊"],
  ["ja", "画面を開く", "待機をキャンセル"],
])("%s lets the requester withdraw only its queued screen open", async (language, open, cancel) => {
  const restore = installNativeFixture({ baseUrl });
  const queue = { request: crypto.randomUUID(), revision: crypto.randomUUID() };
  const queued = { botComputer: "available", screen: "queued" };
  const fetcher = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json({ botComputer: "available", screen: "idle" }))
    .mockResolvedValueOnce(Response.json({ ...queued, queue }))
    .mockResolvedValueOnce(new Response(null, { status: 204 }))
    .mockResolvedValueOnce(Response.json(queued));
  try {
    await withPanel([], async browser => {
      const panel = browser.document.querySelector("aside")!;
      const button = (text: string) => [...panel.querySelectorAll("button")].find(button => button.textContent === text);
      await act(async () => button(open)!.click());
      expect(button(cancel)).toBeDefined();
      await act(async () => button(cancel)!.click());
      const [url, options] = fetcher.mock.calls[2]!;
      expect(String(url)).toBe(`${baseUrl}/bots/${botId}/computer/cancel`);
      expect(JSON.parse(String(options?.body))).toEqual(queue);
      expect(button(cancel)).toBeUndefined();
    }, undefined, language, 11);
  } finally {
    fetcher.mockRestore();
    restore();
  }
});

test.each(["switch", "lost", "viewer"])("reconcile a queued open without replaying it (%s)", async outcome => {
  const restore = installNativeFixture({ baseUrl });
  const queue = { request: crypto.randomUUID(), revision: crypto.randomUUID() };
  const queued = { botComputer: "available", screen: "queued", queue };
  const idle = { botComputer: "available", screen: "idle" };
  const reply = Promise.withResolvers<Response>();
  const fetcher = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json(idle))
    .mockReturnValueOnce(reply.promise);
  if (outcome === "switch") fetcher.mockResolvedValueOnce(Response.json(idle));
  fetcher.mockResolvedValueOnce(Response.json(queued))
    .mockResolvedValueOnce(new Response(null, { status: 204 }))
    .mockResolvedValueOnce(Response.json(idle));
  try {
    await withPanel([], async (browser, switchPanel) => {
      const panel = browser.document.querySelector("aside")!;
      const button = (label: string) => [...browser.document.querySelectorAll("button")].find(b => b.textContent === label);
      await act(async () => button(outcome === "viewer" ? "Watch live" : "Open screen")!.click());
      if (outcome === "switch") {
        await switchPanel("other-bot", scope);
        await act(async () => reply.resolve(Response.json(queued)));
        expect(button("Cancel request")).toBeUndefined();
        await switchPanel(botId, scope);
      } else if (outcome === "viewer") {
        await act(async () => reply.reject(new Error("connection lost")));
      } else {
        jest.useFakeTimers();
        try {
          await act(async () => reply.reject(new Error("connection lost")));
          await act(async () => { jest.advanceTimersByTime(5000); });
        } finally { jest.useRealTimers(); }
      }
      const view = outcome === "viewer" ? browser.document.querySelector('[role="dialog"]') : panel;
      expect(view?.textContent).toContain("Waiting for a screen");
      expect(button("Cancel request")).toBeDefined();
      await act(async () => button("Cancel request")!.click());
      const calls = fetcher.mock.calls.filter(([url]) => String(url).includes("/computer/"));
      expect(calls.map(([url]) => String(url))).toEqual([`${baseUrl}/bots/${botId}/computer/open`, `${baseUrl}/bots/${botId}/computer/cancel`]);
      expect(JSON.parse(String(calls[1]![1]?.body))).toEqual(queue);
    }, undefined, "en", 11);
  } finally {
    fetcher.mockRestore();
    restore();
  }
});

test("an open ticket survives a Bot switch and stays with its requesting connection", async () => {
  const restore = installNativeFixture({ baseUrl });
  const queue = { request: crypto.randomUUID(), revision: crypto.randomUUID() };
  const queued = { botComputer: "available", screen: "queued" };
  const fetcher = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json({ botComputer: "available", screen: "idle" }))
    .mockResolvedValueOnce(Response.json({ ...queued, queue }))
    .mockResolvedValueOnce(Response.json(queued))
    .mockResolvedValueOnce(Response.json(queued))
    .mockResolvedValueOnce(Response.json({ botComputer: "temporarily_unavailable" }))
    .mockResolvedValueOnce(Response.json(queued))
    .mockResolvedValueOnce(new Response(null, { status: 204 }))
    .mockResolvedValueOnce(Response.json(queued));
  try {
    await withPanel([], async (browser, switchPanel) => {
      const panel = browser.document.querySelector("aside")!;
      const cancel = () => [...panel.querySelectorAll("button")].find(b => b.textContent === "Cancel request");
      const open = [...panel.querySelectorAll("button")].find(b => b.textContent === "Open screen")!;
      await act(async () => open.click());
      expect(cancel()).toBeDefined();
      await switchPanel("other-bot", scope);
      expect(cancel()).toBeUndefined();
      const next = { ...scope, connectionGeneration: "1" };
      const reset = installNativeFixture({ baseUrl, bootstrap: { connectionGeneration: next.connectionGeneration } });
      try {
        await switchPanel(botId, next);
        expect(panel.textContent).toContain("Waiting for a screen");
        expect(cancel()).toBeUndefined();
      } finally { reset(); }
      await switchPanel(botId, scope);
      expect(panel.textContent).toContain("temporarily unavailable");
      await act(async () => [...panel.querySelectorAll("button")].find(b => b.textContent === "Check again")!.click());
      expect(cancel()).toBeDefined();
      await act(async () => cancel()!.click());
      const [url, options] = fetcher.mock.calls[6]!;
      expect(String(url)).toBe(`${baseUrl}/bots/${botId}/computer/cancel`);
      expect(JSON.parse(String(options?.body))).toEqual(queue);
      expect(cancel()).toBeUndefined();
    }, undefined, "en", 11);
  } finally {
    fetcher.mockRestore();
    restore();
  }
});

test("failed and paused screens allow a fresh check, never an automatic retry of open", async () => {
  const restore = installNativeFixture({ baseUrl });
  const fetcher = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json({ botComputer: "available", screen: "lost" }))
    .mockRejectedValueOnce(new Error("private diagnostic"))
    .mockResolvedValueOnce(Response.json({ botComputer: "paused" }))
    .mockResolvedValueOnce(new Response(new ReadableStream(), { headers: { "content-type": "text/event-stream" } }))
    .mockResolvedValueOnce(Response.json({ botComputer: "available", screen: "queued" }))
    .mockResolvedValueOnce(Response.json({ botComputer: "available", screen: "active" }));
  try {
    await withPanel([], async browser => {
      const panel = browser.document.querySelector("aside")!;
      const button = (text: string) => [...panel.querySelectorAll("button")].find(button => button.textContent === text)!;
      expect(panel.textContent).toContain("desktop stopped");
      await act(async () => button("Open screen").click());
      for (const message of ["temporarily unavailable", "paused during takeover", "Waiting for a screen"]) {
        expect(panel.textContent).toContain(message);
        expect(panel.textContent).not.toContain("private diagnostic");
        expect(button("Open screen").disabled).toBe(true);
        await act(async () => button("Check again").click());
      }
      expect(button("Open screen").disabled).toBe(false);
      expect(fetcher.mock.calls.filter(([url]) => String(url).includes("/computer/")).map(([url]) => String(url).split("/").at(-1))).toEqual(["open", "controller"]);
    }, undefined, "en", 11);
  } finally {
    fetcher.mockRestore();
    restore();
  }
});

test("the open Scheduled Tasks panel updates its text and accessible names when Display Language changes", async () => {
  await withPanel([], async browser => {
    const panel = browser.document.querySelector("aside")!;
    expect(panel.querySelector("#scheduled-tasks-title")?.textContent).toBe("Scheduled Tasks");
    expect(panel.querySelector("h2")?.textContent).toBe("Bot Screen");
    expect(panel.textContent).toContain("No scheduled tasks.");

    await act(async () => browser.document.querySelector("button")!.click());
    expect(panel.querySelector("#scheduled-tasks-title")?.textContent).toBe("スケジュールタスク");
    expect(panel.querySelector("h2")?.textContent).toBe("Bot の画面");
    expect(panel.querySelector("button")?.getAttribute("aria-label")).toBe("サイドパネルを閉じる");
    expect(panel.textContent).toContain("スケジュールタスクはありません。");
  });
});

test("the pending panel exposes a localized loading status", async () => {
  await withPanel(undefined, async browser => {
    await act(async () => browser.document.querySelector("button")!.click());

    expect(browser.document.querySelector("aside [role=status]")?.textContent).toContain("スケジュールタスクを読み込み中…");
    expect(Boolean(browser.document.querySelector('aside [aria-label="Loading"]:not([aria-hidden="true"])'))).toBe(false);
  });
});

const task: ScheduledTask = {
  id: "fixture-task", name: "Review reports", instructions: "Read the reports", nextOccurrence: null,
  enabled: true, running: false, recurrence: null, permissionMode: "normal", reportingMode: "every_action",
};

test("a missing webhook renders a localized problem with an action to reload Scheduled Tasks", async () => {
  const restoreNative = installNativeFixture({
    protocol: { version: 9, minDaemonVersion: 9 },
    baseUrl: baseUrl,
  });
  const diagnostic = "Scheduled Task webhook not found";
  const fetcher = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json({ code: "webhook_not_found", message: diagnostic }, { status: 404 }))
    .mockResolvedValueOnce(Response.json({ plans: [], failures: [] }));
  try {
    await withPanel([{ ...task, trigger: { kind: "webhook" } }], async browser => {
      await act(async () => browser.document.querySelector("button")!.click());
      await act(async () => browser.document.querySelector<BrowserButton>(`button[aria-controls="webhook-${task.id}"]`)!.click());
      const panel = browser.document.querySelector("aside")!;
      expect(panel.textContent).toContain("このスケジュールタスクの Webhook は利用できなくなりました。");
      expect(panel.textContent).not.toContain(diagnostic);
      const reload = [...panel.querySelectorAll("button")].find(button => button.textContent === "再読み込み")!;
      await act(async () => reload.click());
      await waitForText(() => panel.textContent, "スケジュールタスクはありません。");
      expect(fetcher.mock.calls.map(([input]) => input)).toEqual([
        `${baseUrl}/bots/${botId}/scheduled-tasks/${task.id}/webhook`,
        `${baseUrl}/bots/${botId}/scheduled-tasks`,
      ]);
    });
  } finally {
    fetcher.mockRestore();
    restoreNative();
  }
});

const terminalFailure = {
  task: "removed-plan", run: "old-run", taskName: "Review reports", failedAt: Date.UTC(2026, 3, 1),
  problem: { code: "tool_vault_credential_missing", message: "Private operator diagnostic" },
  deletedOneTimePlan: true, settingsShortcut: "credentials",
} satisfies ScheduledRunFailure;

test.each([
  ["en", "Failed Runs", "Open Credential Vault settings", "Dismiss the failure for Review reports"],
  ["zh-Hans", "失败的运行", "打开凭据库设置", "清除「Review reports」的失败记录"],
  ["zh-Hant", "失敗的執行", "開啟憑證庫設定", "清除「Review reports」的失敗記錄"],
  ["ja", "失敗した実行", "認証情報保管庫の設定を開く", "「Review reports」の失敗記録を消す"],
])("retained failure actions follow the %s Display Language", async (language, title, shortcut, dismiss) => {
  await withPanel({ plans: [], failures: [terminalFailure] }, async browser => {
    const panel = browser.document.querySelector("aside")!;
    expect(panel.querySelector("h3")?.textContent).toBe(title);
    expect(panel.querySelector("h4")?.textContent).toBe(terminalFailure.taskName);
    expect(panel.querySelector("time")?.getAttribute("datetime")).toBe("2026-04-01T00:00:00.000Z");
    expect(panel.textContent).not.toContain(terminalFailure.problem.message);
    expect([...panel.querySelectorAll("button")].map(button => button.textContent)).toContain(shortcut);
    expect(panel.querySelector(`button[aria-label="${dismiss}"]`)).not.toBeNull();
  }, undefined, language);
});

test.each([
  ["en", "Scheduled Task", "Dismiss the failure for Scheduled Task"],
  ["zh-Hans", "定时任务", "清除「定时任务」的失败记录"],
  ["zh-Hant", "排程任務", "清除「排程任務」的失敗記錄"],
  ["ja", "スケジュールタスク", "「スケジュールタスク」の失敗記録を消す"],
])("unnamed legacy tasks follow the %s Display Language", async (language, name, dismiss) => {
  await withPanel({ plans: [], failures: [{ ...terminalFailure, taskName: null }] }, async browser => {
    const panel = browser.document.querySelector("aside")!;
    expect(panel.querySelector("h4")?.textContent).toBe(name);
    expect(panel.querySelector(`button[aria-label="${dismiss}"]`)).not.toBeNull();
  }, undefined, language);
});

test("only failures with a recorded timestamp render a date, including the Unix epoch", async () => {
  const failures = [
    { ...terminalFailure, run: "unknown-time", failedAt: null },
    { ...terminalFailure, run: "epoch-time", failedAt: 0 },
  ];
  await withPanel({ plans: [], failures }, async browser => {
    const [unknown, epoch] = browser.document.querySelectorAll("aside li");
    expect(unknown?.querySelector("time")).toBeNull();
    expect(epoch?.querySelector("time")?.getAttribute("datetime")).toBe("1970-01-01T00:00:00.000Z");
  });
});

test("a retained failure opens the Credential Vault and dismisses only the selected Run", async () => {
  function SettingsSection() {
    const section = useAppUi(state => state.settings.open ? state.settings.section : undefined);
    return <output>{section}</output>;
  }
  const newer = { ...terminalFailure, run: "newer-run", failedAt: terminalFailure.failedAt + 1000 };
  const restoreNative = installNativeFixture({ baseUrl });
  const fetcher = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(new Response(null, { status: 204 }))
    .mockResolvedValueOnce(Response.json({ plans: [], failures: [newer] }));
  try {
    await withPanel({ plans: [], failures: [terminalFailure] }, async browser => {
      const old = browser.document.querySelector("aside li")!;
      expect(old.textContent).toContain("The one-time plan was removed.");
      expect(old.textContent).toContain("A required Vault Credential or field is missing.");
      const shortcut = old.querySelector<BrowserButton>("button")!;
      await act(async () => shortcut.click());
      expect(browser.document.querySelector("output")?.textContent).toBe("credential-vault");
      await act(async () => closeSettings());
      const dismiss = old.querySelector<BrowserButton>("button[aria-label]")!;
      await act(async () => dismiss.click());
      await waitForText(() => browser.document.querySelector("aside li time")?.getAttribute("datetime") ?? "", "2026-04-01T00:00:01.000Z");
      expect(browser.document.querySelectorAll("aside li")).toHaveLength(1);
      expect(fetcher.mock.calls.map(([input, options]) => [input, options?.method ?? "GET"])).toEqual([
        [`${baseUrl}/bots/${botId}/scheduled-tasks/failures/old-run`, "DELETE"],
        [`${baseUrl}/bots/${botId}/scheduled-tasks`, "GET"],
      ]);
    }, <><ScheduledTasks scope={scope} botId={botId} close={() => {}} /><SettingsSection /></>);
  } finally {
    fetcher.mockRestore();
    restoreNative();
  }
});

const recurrenceExamples: { rule: ScheduleRecurrence; english: string; japanese: string }[] = [
  { rule: { kind: "daily", time: "14:05" }, english: "Daily at 2:05 PM", japanese: "毎日 14:05" },
  { rule: { kind: "weekdays", days: [7, 1], time: "14:05" }, english: "Mon and Sun at 2:05 PM", japanese: "月、日 14:05" },
  { rule: { kind: "monthly", day: 3, time: "14:05:09" }, english: "Day 3 of the month at 2:05:09 PM", japanese: "毎月 3 日 14:05:09" },
  { rule: { kind: "interval", seconds: 3600 }, english: "Every 1 hour", japanese: "1 時間ごと" },
  { rule: { kind: "interval", seconds: 120 }, english: "Every 2 minutes", japanese: "2 分ごと" },
  { rule: { kind: "interval", seconds: 45 }, english: "Every 45 seconds", japanese: "45 秒ごと" },
];

test.each(recurrenceExamples)("recurrence $english follows the Display Language", async ({ rule, english, japanese }) => {
  await withPanel([{ ...task, recurrence: rule, enabled: true }], async browser => {
    const row = browser.document.querySelector("aside li")!;
    expect(row.textContent.replace(/\s+/g, " ")).toContain(english);

    await act(async () => browser.document.querySelector("button")!.click());
    expect(row.textContent).toContain(japanese);
    expect(row.querySelector("h3")?.textContent).toBe("Review reports");
  });
});

const occurrence = "2025-01-15T02:30:00.000Z";

test.each([
  { timeZone: "America/New_York", expected: "2025/01/14 21:30:00" },
  { timeZone: "Etc/Unrecognized", expected: "2025/01/15 2:30:00 UTC" },
])("the next occurrence for $timeZone uses the Display Language", async ({ timeZone, expected }) => {
  await withPanel([{ ...task, nextOccurrence: Date.parse(occurrence) / 1000, timeZone }], async browser => {
    const time = browser.document.querySelector("time")!;
    await act(async () => browser.document.querySelector("button")!.click());

    expect(time.textContent).toContain(expected);
    expect(time.textContent).toContain(timeZone);
    expect(time.getAttribute("datetime")).toBe(occurrence);
  });
});
