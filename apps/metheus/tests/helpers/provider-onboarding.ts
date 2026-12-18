import assert from "node:assert/strict";
import type { Channel } from "@tauri-apps/api/core";
import { emit } from "@tauri-apps/api/event";
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { Window, type HTMLButtonElement, type HTMLInputElement, type HTMLTextAreaElement } from "happy-dom";
import { act } from "react";
import type { AgentBot, AgentSettings, BotUpdate, ConversationSnapshot, ProviderConfiguration } from "../../src/lib/agentDaemon.ts";
import type { CredentialRequest } from "../../src/lib/credentialRequests.ts";
import type { BootstrapState, CancellationHandle, ConnectionScope, DaemonHealthObservation, JsonRequest, JsonResponse, StreamFrame } from "../../src/lib/generated/bindings.ts";
import { checkDigits, checkFocusGuards, checkHints, checkNavigation, checkSwipes, sidebarShortcut } from "./sidebar-navigation.ts";
import { avatarColors, metheusAvatar } from "./bot-avatar.ts";
import { deferredResponse } from "./deferred-response.ts";
import { scrollGeometry } from "./scroll-geometry.ts";
import { fixtureDaemonInstanceId, nativeDefaults } from "./native-defaults.ts";

const emptySettings: AgentSettings = { active: null, storedCredentials: { openai: false, anthropic: false }, writable: true };
const savedSettings: AgentSettings = {
  ...emptySettings, active: { provider: "openai", model: "fixture-model", source: "saved" },
  storedCredentials: { openai: true, anthropic: false },
};
const remoteUrl = "https://daemon.example";
const localUrl = "http://127.0.0.1:8765";
const otherBot = { id: "other", name: "Other Bot", duties: null, allowAutonomousTaskCreation: false } satisfies AgentBot;
const notifiedBot = { ...otherBot, id: "notified", name: "Notification Bot" } satisfies AgentBot;

async function run({ scenario, storage = [], searchOrder = [] }: {
  scenario: string; storage?: [string, string][]; searchOrder?: ("apps" | "links" | "messages")[];
}) {
  const browser = new Window({ url: "http://127.0.0.1:7322" });
  // Use Motion's JS fallback. Happy DOM rejects animations cancelled on dialog dismissal.
  Reflect.deleteProperty(browser.Element.prototype, "animate");
  const root = browser.document.createElement("div");
  root.id = "root";
  browser.document.body.append(root);
  for (const [key, value] of storage) browser.localStorage.setItem(key, value);
  Object.assign(globalThis, {
    window: browser, document: browser.document, Document: browser.Document, localStorage: browser.localStorage,
    HTMLElement: browser.HTMLElement, SVGElement: browser.SVGElement, Element: browser.Element, Node: browser.Node, NodeFilter: browser.NodeFilter,
    requestAnimationFrame: browser.requestAnimationFrame.bind(browser),
    cancelAnimationFrame: browser.cancelAnimationFrame.bind(browser),
    DOMRect: browser.DOMRect, ResizeObserver: browser.ResizeObserver, MutationObserver: browser.MutationObserver,
    IntersectionObserver: browser.IntersectionObserver, matchMedia: browser.matchMedia.bind(browser),
    getComputedStyle: browser.getComputedStyle.bind(browser),
    IS_REACT_ACT_ENVIRONMENT: true,
  });
  const paired = scenario !== "save";
  const loginAutostartRetry = scenario === "login-autostart-retry";
  const local = scenario === "local-custom";
  const sidebar = scenario.startsWith("bot-sidebar-");
  const oldSidebarPeer = scenario.startsWith("bot-sidebar-old-peer");
  const protocolVersion = sidebar ? (oldSidebarPeer ? 16 : 20)
    : scenario === "bot-old-peer" ? 13 : 14;
  const customize = scenario === "bot-avatar-parts";
  let current: BootstrapState = {
    appVersion: "0.1.0",
    paired, baseUrl: paired ? (local ? localUrl : remoteUrl) : null, connectionGeneration: "0", revokedOrigin: null,
    localDaemon: { baseUrl: localUrl, mode: "manual", managed: false, paired: local },
    preferredLanguages: [customize ? "zh-Hant" : "en"], macos: scenario.startsWith("bot-sidebar-macos"),
    protocol: oldSidebarPeer ? { version: 19, minDaemonVersion: 15 }
      : sidebar ? { version: 20, minDaemonVersion: 20 } : { version: 14, minDaemonVersion: 13 },
    problem: loginAutostartRetry ? { code: "shell_local_login_autostart_failed", message: "Native login error" } : null,
  };
  const providerRemoval = scenario.startsWith("provider-removal-");
  const avatars = scenario === "bot-previews" || scenario === "bot-avatars" || scenario === "bot-avatar-sync" || scenario === "bot-avatar-races";
  if (avatars) browser.happyDOM.settings.device.prefersReducedMotion = "reduce";
  let settings = scenario === "auto-skip" ? { ...savedSettings, active: { ...savedSettings.active!, source: "environment" as const } }
    : providerRemoval || loginAutostartRetry || scenario.startsWith("bot-") ? savedSettings : { ...emptySettings, writable: scenario !== "read-only" };
  if (scenario === "bot-sidebar-no-provider") settings = emptySettings;
  const spaces: { id: string; name: string }[] = [];
  let spaceRequests = 0;
  const delayedSearch = scenario.startsWith("bot-sidebar-search-pending-");
  const searchSpaces = deferredResponse();
  const searchApps = deferredResponse();
  const searchLinks = deferredResponse();
  const searchMessages = deferredResponse();
  const nextPage = deferredResponse();
  const oldRequests: string[] = [];
  const cancelled = new Set<string>();
  let historyRequests = 0;
  let holdSpaces: Promise<void> | undefined;
  let holdEdit: Promise<void> | undefined;
  let failNextEdit = false;
  let failLists = false;
  const initialSettings = Promise.withResolvers<void>();
  let settingsReads = 0;
  let settingsFailed = scenario === "retry" || scenario === "error-disconnect";
  const saved: unknown[] = [];
  const writeResponse = Promise.withResolvers<void>();
  const creations: Pick<AgentBot, "name" | "avatar" | "space">[] = [];
  const discoveries: unknown[] = [];
  const edits: BotUpdate[] = [];
  const drawerScenario = ["bot-avatar-edit", "bot-avatar-drawer", "bot-settings", "bot-delete-notification"].includes(scenario);
  const bots: AgentBot[] = customize ? [{ ...otherBot, id: "sample" }]
    : scenario === "skip" || avatars || drawerScenario || sidebar ? [otherBot, notifiedBot]
    : providerRemoval || scenario === "provider-refetch-error" ? [otherBot] : [];
  if (scenario.endsWith("-navigation")) {
    spaces.push({ id: "work", name: "Work" }, { id: "empty", name: "Empty" });
    bots[1] = { ...notifiedBot, pinned: true };
    bots.push(...Array.from({ length: 9 }, (_, i) => ({ ...otherBot, id: `work-${i}`, name: `Work ${i}`, space: "work" })));
  }
  if (scenario === "bot-sidebar-spaces-restart") {
    spaces.push({ id: "space-0", name: "Work" });
    bots.push({ ...otherBot, id: "created", name: "First Bot", space: "space-0" });
  }
  const request = {
    id: "capture", bot: notifiedBot.id, status: "pending", kind: "custom", persistence: "vault",
    label: "Reports token", reason: "For reports", allowedHosts: [], fields: [],
  } satisfies CredentialRequest;
  const streams = new Map<string, Channel<StreamFrame>>();
  const disconnectSync = Promise.withResolvers<JsonResponse>();
  const snapshot = Promise.withResolvers<void>();
  let holdSnapshot = scenario === "bot-avatar-races";
  let readingSnapshot = false;
  const initialList = Promise.withResolvers<void>();
  let holdList = ["bot-avatar-sync", "bot-sidebar-pending", "bot-sidebar-space-notification-pending", "bot-sidebar-space-notification-replaced"].includes(scenario) ? initialList.promise : undefined;
  let pollSettings: (() => void) | undefined;
  const { notifyManager, timeoutManager } = await import("@tanstack/react-query");
  if (scenario === "provider-removal-poll") {
    timeoutManager.setTimeoutProvider({
      setTimeout, clearTimeout, clearInterval,
      setInterval(callback, delay) {
        if (delay === 30_000) pollSettings = callback;
        return setInterval(callback, delay);
      },
    });
  }
  let loginRetries = 0;
  mockWindows("main");
  mockIPC(async (command, payload) => {
    const args = payload as Record<string, unknown>;
    switch (command) {
      case "bootstrap": return current;
      case "pair_remote_connection":
        current = { ...current, paired: true, baseUrl: String(args.baseUrl), connectionGeneration: "1" };
        return current;
      case "retry_disable_local_login_startup":
        assert.ok(loginAutostartRetry);
        loginRetries++;
        if (loginRetries === 1) throw { code: "shell_local_login_autostart_failed", message: "Registry still unavailable" };
        current = { ...current, problem: null };
        await emit("connection-changed", current);
        return current;
      case "clear_connection":
        assert.equal(args.reason, "disconnect");
        assert.deepEqual(args.scope, { expectedOrigin: current.baseUrl, connectionGeneration: current.connectionGeneration });
        current = { ...current, paired: false, baseUrl: null, connectionGeneration: "1" };
        return current;
      case "ensure_local_daemon": return { attached: true, managed: false, protocolVersion };
      case "probe_daemon_protocol": return {
        connectionGeneration: current.connectionGeneration, protocolVersion, instanceId: fixtureDaemonInstanceId,
      } satisfies DaemonHealthObservation;
      case "cancel_daemon_request":
        cancelled.add((args.handle as CancellationHandle).cancellationId);
        return null;
      case "daemon_json_request": {
        const { path, method, body } = args.request as JsonRequest;
        const { connectionGeneration } = args.scope as ConnectionScope;
        const reply = (body: unknown): JsonResponse => ({ connectionGeneration, status: 200, outcome: { kind: "json", body: body as JsonResponseBody } });
        if (path === "/settings" && method === "PUT") {
          saved.push(JSON.parse(body!));
          if (scenario === "provider-double-submit") await writeResponse.promise;
          settings = savedSettings;
          return reply(settings);
        }
        if (path === "/settings") {
          settingsReads++;
          if (scenario === "loading-disconnect" || (settingsFailed && settingsReads === 1)) await initialSettings.promise;
          if (settingsFailed) return { connectionGeneration, status: 503, outcome: { kind: "problem", problem: {
            code: "shell_daemon_unreachable", message: "Offline fixture",
          } } } satisfies JsonResponse;
          return reply(settings);
        }
        if (path === "/settings/providers/models") {
          discoveries.push(JSON.parse(body!));
          return reply({ models: ["discovered-model"] });
        }
        if (path === "/settings/providers" && method === "GET") return reply({ configurations: [], currentId: null });
        if (path === "/settings/providers" && method === "POST") {
          const configured = JSON.parse(body!) as Pick<ProviderConfiguration, "name" | "model" | "baseUrl" | "authentication">;
          saved.push(configured);
          settings = { ...emptySettings, active: { provider: "custom", source: "saved", model: configured.model, name: configured.name } };
          return reply({ currentId: "custom-1", configurations: [{ ...configured, id: "custom-1", revision: 1, hasApiKey: false }] });
        }
        if (path.endsWith("/messages") && !settings.active) return { connectionGeneration, status: 409,
          outcome: { kind: "problem", problem: { code: "provider_unconfigured", message: "Provider removed" } } };
        if (failLists && method === "GET" && (path === "/bots" || path === "/spaces")) {
          return { connectionGeneration, status: 503, outcome: { kind: "problem", problem: {
            code: "shell_daemon_unreachable", message: "Offline fixture",
          } } } satisfies JsonResponse;
        }
        if (path === "/settings/mcp" || path === "/settings/mcp/docs") {
          if (delayedSearch) await searchApps.request();
          const docs = { id: "docs", name: "Team Docs", description: "Budget reports", endpoint: "https://docs.example/mcp",
            account: null, authentication: "none", permission: "requires_approval", status: "connected", hasCredential: false, connectionCount: 1, tools: [] };
          return reply(path === "/settings/mcp" ? [docs] : docs);
        }
        if (path === "/conversations/search") {
          assert.equal(method, "POST");
          const { query, before, kind } = JSON.parse(body!);
          if (query === "draft") {
            oldRequests.push(String(args.cancellationId));
            await (kind === "links" ? searchLinks : searchMessages).request();
            return reply({ items: [{ bot: "other", messageId: 17, snippet: `Old draft ${kind}` }], nextBefore: null });
          }
          if (query !== "budget") return reply({ items: [], nextBefore: null });
          if (kind === "links") {
            if (delayedSearch) await searchLinks.request();
            return reply({ items: [{ bot: "work-1", messageId: 42, snippet: "https://example.org/budget" }], nextBefore: null });
          }
          historyRequests++;
          if (before === null) {
            if (delayedSearch) await searchMessages.request();
            return reply({ items: [{ bot: "other", messageId: 88, snippet: "May budget" }], nextBefore: "9007199254740993" });
          }
          assert.equal(before, "9007199254740993");
          await nextPage.request();
          return reply({ items: [{ bot: "work-1", messageId: 42, snippet: "April budget" }], nextBefore: null });
        }
        if (path === "/spaces") {
          spaceRequests++;
          if (method === "GET") {
            const list = [...spaces];
            if (delayedSearch) await searchSpaces.request();
            if (holdSpaces) await holdSpaces;
            return reply(list);
          }
          assert.equal(method, "POST");
          const space = { id: `space-${spaces.length}`, name: JSON.parse(body!).name };
          spaces.push(space);
          return reply(space);
        }
        if (path.startsWith("/spaces/")) {
          const index = spaces.findIndex(space => path === `/spaces/${space.id}`);
          assert.ok(index >= 0);
          if (method === "DELETE") {
            const [removed] = spaces.splice(index, 1);
            bots.forEach((bot, i) => {
              if (bot.space !== removed!.id) return;
              const home = { ...bot };
              delete home.space;
              bots[i] = home;
            });
            return reply(null);
          }
          assert.equal(method, "PATCH");
          const name = JSON.parse(body!).name;
          if (!name) return { connectionGeneration, status: 400, outcome: { kind: "problem", problem: {
            code: "request_invalid", field: "name", message: "Space name required",
          } } };
          spaces[index] = { ...spaces[index]!, name };
          return reply(spaces[index]);
        }
        if (path === "/bots" && method === "POST") {
          assert.ok(settings.active);
          const input = JSON.parse(body!);
          creations.push(input);
          if (scenario === "bot-double-submit") await writeResponse.promise;
          if (scenario === "bot-avatar-retry" && creations.length === 1) return { connectionGeneration, status: 503,
            outcome: { kind: "problem", problem: { code: "shell_daemon_unreachable", message: "Offline fixture" } } } satisfies JsonResponse;
          const created = { ...otherBot, id: "created", ...input };
          bots.push(created);
          return reply(created);
        }
        if (path === "/bots") {
          // The daemon lists pins first and retains each Bot's hidden position on unpin.
          const list = [...bots].sort((a, b) => Number(!!b.pinned) - Number(!!a.pinned));
          if (holdList) {
            const waiting = holdList;
            holdList = undefined;
            await waiting;
          }
          return reply(list);
        }
        if (path.endsWith("/credential-requests") || path.endsWith("/credential-requests?status=pending")) return reply([]);
        if (path.endsWith("/scheduled-tasks")) return reply({ plans: [], failures: [] });
        if (path.endsWith("/library")) return reply({ bot_id: path.split("/")[2], library_revision: 0,
          local_now: "2026-04-01T09:00:00Z", items: [], next_cursor: null });
        if (path.endsWith("/capabilities")) return reply({ botComputer: "unsupported" });
        const bot = bots.find(({ id }) => path === `/bots/${id}`);
        if (bot && method === "DELETE") {
          if (scenario === "bot-delete-notification") await writeResponse.promise;
          bots.splice(bots.indexOf(bot), 1);
          return reply(null);
        }
        if (bot && method === "PATCH") {
          const patch: BotUpdate = JSON.parse(body!);
          edits.push(patch);
          if (failNextEdit) {
            failNextEdit = false;
            await writeResponse.promise;
            return { connectionGeneration, status: 503,
              outcome: { kind: "problem", problem: { code: "shell_daemon_unreachable", message: "Offline fixture" } } } satisfies JsonResponse;
          }
          if (holdEdit) await holdEdit;
          const { pin, space, ...profile } = patch;
          const changed = { ...bot, ...profile };
          if (space?.kind === "space") changed.space = space.id;
          if (space?.kind === "home") delete changed.space;
          if (pin?.kind === "pin") changed.pinned = true;
          if (pin?.kind === "unpin") delete changed.pinned;
          bots[bots.indexOf(bot)] = changed;
          return reply(changed);
        }
        if (bot && holdSnapshot) {
          readingSnapshot = true;
          holdSnapshot = false;
          await snapshot.promise;
        }
        if (bot) return reply({
          bot, cursor: "0", hasEarlier: false, items: scenario.startsWith("bot-sidebar-search-") && bot.id === "work-1" ? [
            { kind: "message", position: "8", settled: true, message: { id: 42, role: "user", text: "April budget" } },
          ] : (avatars || scenario.endsWith("-digits")) && bot.id === request.bot ? [
            { kind: "credential_request", position: "1", settled: false, credentialRequest: request },
          ] : [], unsettled: [], work: [], provisional: [],
          activityStatus: null, nativeDesktopConsentPending: false,
        } satisfies ConversationSnapshot);
        throw new Error(`Unexpected daemon request ${method} ${path}`);
      }
      case "stream_daemon_events": {
        const { connectionGeneration } = args.handle as CancellationHandle;
        assert.equal(connectionGeneration, current.connectionGeneration);
        const { path } = args.request as { path: string };
        const first = !streams.has(path);
        streams.set(path, args.frames as Channel<StreamFrame>);
        (args.frames as Channel<StreamFrame>).onmessage({ connectionGeneration, sequence: 0, payload: { kind: "connected" } });
        if (scenario === "bot-avatar-sync" && path === "/conversations/events" && first) return disconnectSync.promise;
        return new Promise<JsonResponse>(() => {});
      }
      default: return nativeDefaults(command);
    }
  }, { shouldMockEvents: true });

  const { startApp } = await import("../../src/app.tsx");
  await act(async () => startApp());

  async function until<T>(find: () => T | null | undefined, description: string): Promise<T> {
    for (let attempt = 0; attempt < 200; attempt++) {
      const result = find();
      if (result) return result;
      await act(async () => Bun.sleep(10));
    }
    throw new Error(`Missing ${description}. Visible text: ${browser.document.body.textContent}`);
  }
  const element = (selector: string) => until(() => browser.document.querySelector(selector), selector);
  async function click(label: string, container: Awaited<ReturnType<typeof element>> = browser.document.body) {
    const button = await until(() => [...container.querySelectorAll<HTMLButtonElement>("button")]
      .find(button => (button.getAttribute("aria-label") ?? button.textContent?.trim()) === label), label);
    await act(async () => button.click());
  }
  async function fill(selector: string, value: string) {
    const input = await element(selector) as HTMLInputElement | HTMLTextAreaElement;
    const prototype = input instanceof browser.HTMLInputElement ? browser.HTMLInputElement.prototype : browser.HTMLTextAreaElement.prototype;
    await act(async () => {
      Object.getOwnPropertyDescriptor(prototype, "value")!.set!.call(input, value);
      input.dispatchEvent(new browser.Event("input", { bubbles: true }));
    });
  }

  const { document } = browser;
  async function flushQueries() {
    await act(async () => { await new Promise<void>(resolve => notifyManager.schedule(resolve)); });
  }
  async function finishSearch(response: typeof searchApps) {
    await act(async () => response.resolve());
    // Let React render queued query notifications before checking that a result stayed hidden.
    await flushQueries();
  }
  const resultFor = (text: string) => until(() => [...window.document.querySelectorAll<HTMLElement>('[role="dialog"] button')]
    .find(button => button.textContent?.includes(text)), text);
  const addButton = 'button[aria-label="Add"]';
  const providerTitle = "Set up a Provider Configuration";
  const step = () => root.querySelector("#onboarding-title")?.textContent;
  const text = () => root.textContent ?? "";
  const assertInline = () => assert.equal(document.querySelector('[role="dialog"], [role="alertdialog"]'), null);
  const confirmDisconnect = async () => {
    await click("Disconnect");
    await click("Disconnect", await element('[role="alertdialog"]') as typeof document.body);
    await until(() => step() === "Connect to an Agent Daemon", "Step 1 after disconnect");
  };

  async function openDrawer() {
    if (!document.querySelector("#scheduled-tasks")) {
      const trigger = await element("h1 button") as HTMLButtonElement;
      await act(async () => trigger.click());
    }
    return element("#scheduled-tasks");
  }

  async function botMenu(name: string, gesture: "mouse" | "ContextMenu" | "F10" = "mouse") {
    return contextMenu(await element(`nav button[aria-label="${name}"]`) as HTMLButtonElement, gesture);
  }

  async function contextMenu(button: HTMLButtonElement, gesture: "mouse" | "ContextMenu" | "F10" = "mouse") {
    await act(async () => {
      if (gesture === "mouse") button.dispatchEvent(new browser.MouseEvent("contextmenu", { bubbles: true, cancelable: true, button: 2 }));
      else {
        button.focus();
        button.dispatchEvent(new browser.KeyboardEvent("keydown", { bubbles: true, cancelable: true, key: gesture, shiftKey: gesture === "F10" }));
      }
    });
    return element('[role="menu"]');
  }

  async function dismissBotMenu(menu: Awaited<ReturnType<typeof botMenu>>) {
    await act(async () => menu.dispatchEvent(new browser.KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true })));
    await until(() => !menu.isConnected, "closed menu");
  }

  async function addMenu() {
    await click("Add");
    return element('[role="menu"]');
  }

  async function checkNewBotGuard(disabled: boolean) {
    const menu = await addMenu();
    const item = menu.querySelector('[role="menuitem"]');
    assert.equal(item?.textContent.trim(), "New Bot");
    assert.equal(item?.getAttribute("aria-disabled") === "true", disabled);
    await dismissBotMenu(menu);
  }

  async function chooseMenuItem(menu: Awaited<ReturnType<typeof botMenu>>, label: string) {
    const item = [...menu.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(item => item.textContent.trim() === label);
    assert.ok(item, `Missing ${label} in ${menu.textContent}`);
    await act(async () => item.click());
    await until(() => !menu.isConnected, "closed menu");
  }

  async function chooseBotAction(name: string, label: string) {
    await chooseMenuItem(await botMenu(name), label);
  }

  function savedStorage() {
    return Array.from({ length: browser.localStorage.length }, (_, index) => {
      const key = browser.localStorage.key(index)!;
      return [key, browser.localStorage.getItem(key)!] as [string, string];
    });
  }

  function notifyBot(bot: string, destination = "conversation") {
    return act(async () => emit("device-notification-opened", {
      scope: { expectedOrigin: current.baseUrl, connectionGeneration: "0" }, bot, requestId: null, destination,
    }));
  }

  async function workspaceEvents() {
    const sync = await until(() => streams.get("/conversations/events"), "workspace sync");
    let sequence = 0;
    return (event: string, data: unknown) => act(async () => sync.onmessage({
      connectionGeneration: "0", sequence: ++sequence, payload: { kind: "event", id: null, event, data: JSON.stringify(data) },
    }));
  }

  const shortcut = sidebarShortcut(browser, current.macos);

  async function pointer(target: Awaited<ReturnType<typeof element>>, type: string, clientY: number, options = {}) {
    await act(async () => {
      target.dispatchEvent(new browser.PointerEvent(type, { bubbles: true, cancelable: true, pointerType: "mouse",
        pointerId: 1, isPrimary: true, button: 0, clientX: 30, clientY, ...options }));
    });
  }

  async function collapseSidebar() {
    for (const panel of root.querySelectorAll("[data-panel]")) Object.defineProperty(panel, "offsetWidth", { value: 512 });
    await toggleSidebar();
  }

  async function toggleSidebar() {
    const divider = await element('[role="separator"][aria-label="Sidebar"]');
    await act(async () => divider.dispatchEvent(new browser.KeyboardEvent("keydown", { key: "b", ctrlKey: true, bubbles: true })));
  }

  async function editAvatar() {
    await openDrawer();
    await click(customize ? "編輯頭像" : "Edit avatar");
    assertInline();
    return element("#avatar-editor");
  }
  async function renameBot() {
    const button = await element("#scheduled-tasks h1 button");
    const dialog = button.closest('[role="dialog"]');
    await act(async () => button.dispatchEvent(new browser.MouseEvent("dblclick", { bubbles: true, detail: 2 })));
    if (!dialog) assertInline();
    return element("#drawer-bot-name");
  }
  async function nameKey(key: string, isComposing = false) {
    const input = await element(sidebar ? 'nav input, [role="dialog"] input' : "#drawer-bot-name");
    await act(async () => input.dispatchEvent(new browser.KeyboardEvent("keydown", { key, isComposing, bubbles: true, cancelable: true })));
  }
  async function choose(selector: string, label: string) {
    const trigger = await element(selector) as HTMLButtonElement;
    await act(async () => trigger.click());
    const item = await until(() => [...document.querySelectorAll<HTMLButtonElement>('[role="option"]')]
      .find(option => option.textContent === label), label);
    await act(async () => item.click());
  }

  async function checkCreatedBot() {
    const selected = await element('nav [aria-current="page"][aria-label="First Bot"]');
    assert.equal(selected.textContent, "First Bot");
    assert.deepEqual(avatarColors(selected, 52), avatarColors(await element('h1[title="First Bot"]'), 32));
  }

  async function submitTwice(input: string) {
    const form = (await element(input)).closest("form");
    assert.ok(form);
    await act(async () => {
      for (let attempt = 0; attempt < 2; attempt++) {
        form.dispatchEvent(new browser.Event("submit", { bubbles: true, cancelable: true }));
      }
    });
    await until(() => form.querySelector('button[type="submit"][disabled]'), "pending submit button");
  }

  switch (scenario) {
    case "provider-double-submit": {
      await fill("#builtin-model", "fixture-model");
      await fill("#builtin-key", "fixture-key");
      await submitTwice("#builtin-model");
      assert.equal(saved.length, 1, "number of PUT /settings requests");
      await act(async () => writeResponse.resolve());
      await checkNewBotGuard(false);
      break;
    }
    case "bot-avatar-races": {
      const trigger = await element('h1[title="Other Bot"]');
      await until(() => readingSnapshot, "initial Conversation snapshot");
      const sync = await until(() => streams.get("/conversations/events"), "workspace sync");
      const frame = (sequence: number, event: string, data: unknown) => act(async () => sync.onmessage({
        connectionGeneration: "0", sequence, payload: { kind: "event", id: null, event, data: JSON.stringify(data) },
      }));
      await frame(1, "caught_up", null);
      bots[0] = { ...otherBot, avatar: metheusAvatar };
      await frame(2, "bot_profile_changed", otherBot.id);
      const brand = () => avatarColors(trigger, 32).includes(metheusAvatar.colors.flame);
      await until(brand, "selected profile refresh");
      await act(async () => snapshot.resolve());
      const conversation = await until(() => streams.get("/bots/other/events"), "selected Conversation");
      assert.ok(brand(), "an older Conversation snapshot must not replace the refreshed avatar");

      const delayRefresh = async (sequence: number) => {
        const list = Promise.withResolvers<void>();
        holdList = list.promise;
        await frame(sequence, "bot_profile_changed", notifiedBot.id);
        await until(() => !holdList, "pending list refresh");
        return () => act(async () => list.resolve());
      };
      bots[1] = { ...notifiedBot, avatar: metheusAvatar };
      const release = await delayRefresh(3);
      bots[0] = { ...otherBot, avatar: {
        style: "pixelbot", seed: "draft", palette: "mint", personality: "playful",
        colors: { panel: "#152f38", light: "#86efac", rim: "#11634c", accent: "#5edcce" },
        variants: { eyes: "block", mouth: "grin", cheeks: "dots" },
      } };
      await act(async () => conversation.onmessage({ connectionGeneration: "0", sequence: 1, payload: {
        kind: "event", id: "1", event: "bot", data: JSON.stringify(bots[0]),
      } }));
      await until(() => !brand(), "selected Bot event");
      await release();
      const other = await element('nav button[aria-label="Notification Bot"]');
      await until(() => avatarColors(other, 52).includes(metheusAvatar.colors.flame), "unselected edit survives the race");
      assert.ok(!brand(), "an older Bot list must not replace a live edit");

      // The selected stream can still be replaying A after the workspace has already shown B.
      const stale = { ...otherBot, avatar: metheusAvatar, name: "Earlier name", duties: "Earlier duties" };
      const confirmation = Promise.withResolvers<void>();
      holdList = confirmation.promise;
      await act(async () => conversation.onmessage({ connectionGeneration: "0", sequence: 2, payload: {
        kind: "event", id: "2", event: "bot", data: JSON.stringify(stale),
      } }));
      assert.ok(!brand() && !text().includes("Earlier"), "a delayed profile must not displace the confirmed list");
      await until(() => !holdList, "check the current list after disagreement");
      await act(async () => confirmation.resolve());
      assert.deepEqual(avatarColors(root.querySelector('nav [aria-current="page"]')!, 52), avatarColors(trigger, 32));
      assert.equal(streams.get("/bots/other/events"), conversation);

      const releaseOldDaemon = await delayRefresh(4);
      bots.splice(0, 2, { ...otherBot, name: "New daemon", avatar: metheusAvatar });
      current = { ...current, baseUrl: "https://another.example", connectionGeneration: "1" };
      await act(async () => emit("connection-changed", current));
      const replacement = await element('h1[title="New daemon"]');
      await releaseOldDaemon();
      await frame(5, "bot_profile_changed", otherBot.id);
      assert.ok(avatarColors(replacement, 32).includes(metheusAvatar.colors.flame));
      assert.equal(root.querySelector('nav [aria-current="page"]')?.textContent, "New daemon");
      assert.equal(root.querySelector('nav button[aria-label="Notification Bot"]'), null);
      break;
    }
    case "bot-avatar-sync": {
      await until(() => !holdList, "initial list read");
      const first = await until(() => streams.get("/conversations/events"), "workspace sync");
      const caughtUp = { connectionGeneration: "0", sequence: 1, payload: {
        kind: "event", id: null, event: "caught_up", data: "null",
      } } satisfies StreamFrame;
      // This edit predates the subscription, but the initial list request is still in flight.
      const renamed = { ...notifiedBot, name: "Reports Bot" };
      bots[1] = renamed;
      await act(async () => first.onmessage(caughtUp));
      await act(async () => initialList.resolve());
      const other = await element('nav button[aria-label="Reports Bot"]');
      const conversation = await until(() => streams.get("/bots/other/events"), "selected Conversation");
      assert.ok(!avatarColors(other, 52).includes(metheusAvatar.colors.flame));
      await act(async () => disconnectSync.resolve({ connectionGeneration: "0", status: 200, outcome: { kind: "json", body: null } }));
      bots[1] = { ...renamed, avatar: metheusAvatar };
      const next = await until(() => {
        const current = streams.get("/conversations/events");
        return current !== first ? current : undefined;
      }, "reconnected workspace sync");
      await act(async () => next.onmessage(caughtUp));
      await until(() => avatarColors(other, 52).includes(metheusAvatar.colors.flame), "missed avatar edit");
      assert.equal(streams.get("/bots/other/events"), conversation);
      assert.equal(streams.has("/bots/notified/events"), false);
      break;
    }
    case "bot-sidebar-search-replaced-navigation": {
      const input = '[role="dialog"] input[type="search"]';
      await click("Global search");
      await fill(input, "draft");
      await act(async () => { await Promise.all([searchLinks.started, searchMessages.started]); });
      await fill(input, "budget");
      const dialog = await element('[role="dialog"]');
      await until(() => dialog.textContent.includes("May budget"), "replacement results");
      assert.equal(new Set(oldRequests).size, 2);
      for (const id of oldRequests) assert.ok(cancelled.has(id), "the replaced request must be cancelled");
      await finishSearch(searchMessages);
      await finishSearch(searchLinks);
      assert.ok(!dialog.textContent.includes("Old draft"));
      assert.ok(dialog.textContent.includes("https://example.org/budget"));
      assert.ok(dialog.textContent.includes("May budget"));
      break;
    }
    case "bot-sidebar-search-pending-navigation": {
      await click("Global search");
      await fill('[role="dialog"] input[type="search"]', "budget");
      const dialog = await element('[role="dialog"]');
      const headings = () => [...dialog.querySelectorAll("h3")].map(heading => heading.textContent);
      await act(async () => { await Promise.all([searchSpaces.started, searchApps.started, searchMessages.started, searchLinks.started]); });
      const responses = { apps: searchApps, links: searchLinks, messages: searchMessages };
      const completed = new Set<string>();
      for (const name of searchOrder) {
        await finishSearch(responses[name]);
        completed.add(name);
        const visible = !completed.has("apps") ? 0 : !completed.has("links") ? 1 : completed.size;
        if (visible >= 1) await resultFor("Team Docs");
        if (visible >= 2) await resultFor("https://example.org/budget");
        if (visible === 3) await resultFor("May budget");
        assert.deepEqual(headings(), ["Connectors", "Links", "Message history"].slice(0, visible));
        assert.equal(dialog.textContent.includes("May budget"), visible === 3);
      }
      const messagesFirst = searchOrder[0] === "messages";
      await until(() => dialog.textContent.includes("May budget"), "ordered results");
      assert.deepEqual(headings(), ["Connectors", "Links", "Message history"]);
      if (messagesFirst) {
        await fill('[role="dialog"] input[type="search"]', "Work 1");
        await click("Work 1", dialog);
      } else {
        const link = await resultFor("https://example.org/budget");
        await act(async () => link.click());
      }
      await element('h1[title="Work 1"]');
      if (!messagesFirst) {
        const message = await element('[data-message-id="42"]');
        await until(() => document.activeElement === message, "focus before Spaces arrive");
      }
      await finishSearch(searchSpaces);
      await element('[aria-label="Work"][aria-pressed="true"]');
      await element('nav [aria-label="Work 1"][aria-current="page"]');
      break;
    }
    case "bot-sidebar-search-navigation": {
      const search = 'button[aria-label="Global search"]';
      const input = '[role="dialog"] input[type="search"]';
      await element('[aria-label="Work"][aria-pressed="false"]');
      const headerAdd = await element(`[data-sidebar="header"] ${search} + ${addButton}`);
      const headerSearch = await element(`[data-sidebar="header"] ${search}`);
      assert.equal(headerSearch.className, headerAdd.className);
      assert.ok(!headerAdd.classList.contains("border-border"), "sidebar chrome actions must use unified ghost styling");
      assert.equal(headerSearch.getAttribute("title"), null);
      assert.equal(headerAdd.getAttribute("title"), null);
      assert.ok(!root.querySelector('[data-sidebar="header"]')?.textContent?.includes("Metheus"));
      await click("Global search");
      await fill(input, "oThEr");
      await click("Other Bot", await element('[role="dialog"]'));
      await element('h1[title="Other Bot"]');
      await collapseSidebar();
      assert.equal(root.querySelector('[data-sidebar="header"] svg'), null);
      const footer = await element('[data-sidebar="footer"]');
      const footerActions = [...footer.querySelectorAll("button")].slice(-3);
      assert.deepEqual(footerActions.map(button => button.getAttribute("aria-label")),
        ["Global search", "Add", "Settings"]);
      assert.equal(footerActions[0]?.className, footerActions[1]?.className);
      assert.equal(footerActions[0]?.getAttribute("title"), null);
      assert.equal(footerActions[1]?.getAttribute("title"), null);
      await click("Global search");
      assert.equal((await element(input) as HTMLInputElement).value, "");
      await fill(input, "  budget ");
      await resultFor("https://example.org/budget");
      const latest = await resultFor("May budget");
      const results = latest.parentElement!;
      assert.deepEqual([...results.querySelectorAll("h3")].map(heading => heading.textContent), ["Connectors", "Links", "Message history"]);
      assert.equal(results.querySelector('[role="tab"]'), null);
      assert.ok(!results.textContent.includes("April budget"));
      const scrollTo = scrollGeometry(results, { scrollHeight: 1200, clientHeight: 400 });
      await scrollTo(0);
      await scrollTo(400);
      assert.equal(historyRequests, 1, "scrolling at the top or middle must not load another page");
      await scrollTo(780);
      await nextPage.started;
      await scrollTo(800);
      await scrollTo(800);
      assert.equal(historyRequests, 2, "repeated scrolling must share the pending page");
      assert.ok(!results.textContent.includes("April budget"));
      await finishSearch(nextPage);
      const result = await resultFor("April budget");
      await scrollTo(800);
      assert.equal(historyRequests, 2);
      assert.ok(results.textContent.includes("May budget"));
      await act(async () => result.click());
      await element('h1[title="Work 1"]');
      await element('[aria-label="Work"][aria-pressed="true"]');
      const message = await element('[data-message-id="42"]');
      await until(() => document.activeElement === message, "focus on the matched message");
      assertInline();
      await click("Global search");
      await fill(input, "budget");
      const connector = await resultFor("Team Docs");
      await act(async () => connector.click());
      await until(() => document.querySelector("#mcp-page-title")?.textContent === "Team Docs", "Connector details");
      await flushQueries();
      break;
    }
    case "bot-sidebar-swipe-navigation": {
      await element('[aria-label="Work"][aria-pressed="false"]');
      await checkSwipes(browser, collapseSidebar);
      break;
    }
    case "bot-sidebar-macos-hints-navigation":
    case "bot-sidebar-ctrl-hints-navigation": {
      await element('h1[title="Notification Bot"]');
      const send = await workspaceEvents();
      await send("caught_up", null);
      await send("conversation_previews", bots.slice(0, 2).map(({ id }) => ({
        bot: id, role: "assistant", position: "1", status: "approval", text: "Daily report",
      })));
      await element('nav [data-bot-status="approval"]');
      await checkHints(browser, shortcut, current.macos, collapseSidebar);
      break;
    }
    case "bot-sidebar-macos-navigation":
    case "bot-sidebar-ctrl-navigation": {
      await element('h1[title="Notification Bot"]');
      await element('[aria-label="Work"][aria-pressed="false"]');
      await checkNavigation(browser, shortcut);
      await chooseBotAction(otherBot.name, "Rename Bot");
      await fill("nav input", "Reports");
      if (current.macos) await shortcut("ArrowRight", { altKey: true });
      else {
        const list = await element('[data-sidebar="content"]');
        await act(async () => list.dispatchEvent(new browser.WheelEvent("wheel", { deltaX: 120, bubbles: true, cancelable: true })));
      }
      await element('[aria-label="Work"][aria-pressed="true"]');
      assert.ok(!document.querySelector('nav input, [role="dialog"]'));
      await click("Home");
      await element('nav button[aria-label="Other Bot"]');
      await chooseBotAction(otherBot.name, "Rename Bot");
      await fill("nav input", "Discard on dot click");
      await click("Work");
      await element('[aria-label="Work"][aria-pressed="true"]');
      assert.ok(!document.querySelector('nav input, [role="dialog"]'));
      await click("Home");
      await chooseBotAction(otherBot.name, "Rename Bot");
      await fill("nav input", "Discard on collapse");
      await collapseSidebar();
      assert.ok(!document.querySelector('nav input, [role="dialog"]'));
      await element('nav button[aria-label="Other Bot"]');
      await toggleSidebar();
      await element('nav button[aria-label="Other Bot"]');
      assert.ok(!document.querySelector('nav input, [role="dialog"]'), "expanding does not resume a cancelled rename");
      assert.deepEqual(edits, []);
      break;
    }
    case "bot-sidebar-rename-collapse": {
      failNextEdit = true;
      await chooseBotAction(otherBot.name, "Rename Bot");
      await fill("nav input", "Reports");
      const field = await element("nav input") as HTMLInputElement;
      await act(async () => {
        field.dispatchEvent(new browser.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
        field.blur();
      });
      await until(() => edits.length === 1, "pending sidebar save");
      await collapseSidebar();
      assert.equal(root.querySelector("nav input"), null);
      assert.ok(!document.querySelector('[role="dialog"]'), "a pending save needs no dialog");
      await act(async () => writeResponse.resolve());
      await until(() => root.textContent.includes("Could not reach the Agent Daemon."), "failed save on collapse");
      assert.ok(!document.querySelector('nav input, [role="dialog"]'), "a failed save never opens a rename dialog");
      await toggleSidebar();
      assert.equal((await element("nav input") as HTMLInputElement).value, "Reports");
      await nameKey("Enter");
      await element('nav button[aria-label="Reports"]');
      assert.deepEqual(edits, [{ name: "Reports" }, { name: "Reports" }]);
      break;
    }
    case "bot-sidebar-rename-remote": {
      const send = await workspaceEvents();
      spaces.push({ id: "work", name: "Work" });
      await send("caught_up", null);
      await chooseBotAction(notifiedBot.name, "Rename Bot");
      await fill("nav input", "Reports");
      const input = await element("nav input");
      bots[1] = { ...notifiedBot, space: "work" };
      await send("bot_list_changed", null);
      await until(() => !input.isConnected, "remote move ends inline editing");
      assert.ok(!document.querySelector('[role="dialog"]'));
      await shortcut("ArrowRight", { altKey: true });
      await element('button[aria-label="Work"][aria-pressed="true"]');
      await chooseBotAction(notifiedBot.name, "Rename Bot");
      const editor = await element("nav input");
      bots.pop();
      await send("bot_list_changed", null);
      await until(() => !editor.isConnected, "remote deletion ends the rename");
      assert.ok(!document.querySelector('[role="dialog"]'));
      assert.deepEqual(edits, []);
      break;
    }
    case "bot-sidebar-rename-resize": {
      holdEdit = writeResponse.promise;
      await chooseBotAction(notifiedBot.name, "Rename Bot");
      await fill("nav input", "Reports");
      await nameKey("Enter");
      await until(() => edits.length === 1, "pending sidebar save");
      await act(async () => browser.happyDOM.setViewport({ width: 600, height: 800 }));
      await until(() => !root.querySelector("nav"), "closed mobile sidebar");
      await act(async () => writeResponse.resolve());
      await element('h1[title="Other Bot"]');
      await act(async () => browser.happyDOM.setViewport({ width: 1200, height: 800 }));
      await element('nav button[aria-label="Reports"]');
      assert.deepEqual(edits, [{ name: "Reports" }]);
      break;
    }
    case "bot-sidebar-guards": {
      await element('h1[title="Other Bot"]');
      await checkFocusGuards(browser, shortcut);
      const menu = await addMenu();
      assert.equal(await shortcut("Digit2"), false);
      await chooseMenuItem(menu, "New Space…");
      await element('[role="dialog"] input');
      assert.equal(await shortcut("Digit2"), false);
      assert.ok(root.querySelector('h1[title="Other Bot"]'));
      break;
    }
    case "bot-sidebar-details-exclusive": {
      holdEdit = writeResponse.promise;
      await openDrawer();
      const input = await renameBot() as HTMLInputElement;
      await fill("#drawer-bot-name", "First name");
      await act(async () => input.blur());
      await until(() => edits.length === 1, "pending details rename");
      const menu = await botMenu(otherBot.name);
      const rename = [...menu.querySelectorAll('[role="menuitem"]')].find(item => item.textContent.trim() === "Rename Bot");
      assert.equal(rename?.getAttribute("aria-disabled"), "true");
      await dismissBotMenu(menu);
      await act(async () => writeResponse.resolve());
      await element('nav [aria-current="page"][aria-label="First name"]');
      await chooseBotAction("First name", "Rename Bot");
      await fill("nav input", "Second name");
      const second = Promise.withResolvers<void>();
      holdEdit = second.promise;
      await nameKey("Enter");
      await until(() => edits.length === 2, "pending navigation rename");
      assert.ok((await element("#scheduled-tasks h1 button") as HTMLButtonElement).disabled);
      await click("Close drawer");
      await act(async () => second.resolve());
      await element('nav [aria-current="page"][aria-label="Second name"]');
      assert.deepEqual(edits, [{ name: "First name" }, { name: "Second name" }]);
      break;
    }
    case "bot-sidebar-details-setting-failure": {
      failNextEdit = true;
      const drawer = await openDrawer();
      await click("Settings", drawer as typeof document.body);
      const toggle = await element("#bot-autonomous-tasks") as HTMLButtonElement;
      await act(async () => toggle.click());
      await until(() => edits.length === 1, "pending task allowance");
      await notifyBot(otherBot.id, "scheduled_tasks");
      await element("#scheduled-tasks-title");
      await act(async () => writeResponse.resolve());
      await until(() => drawer.textContent.includes("Could not reach the Agent Daemon."), "visible settings failure");
      await click("Try again", drawer as typeof document.body);
      await until(() => edits.length === 2 && !drawer.textContent.includes("Could not reach the Agent Daemon."), "retried settings save");
      assert.ok(drawer.querySelector("#scheduled-tasks-title"));
      assert.deepEqual(edits, [{ allowAutonomousTaskCreation: true }, { allowAutonomousTaskCreation: true }]);
      break;
    }
    case "bot-sidebar-details-switch": {
      failNextEdit = true;
      await openDrawer();
      const input = await renameBot() as HTMLInputElement;
      await fill("#drawer-bot-name", "Recovered name");
      await act(async () => input.blur());
      await until(() => edits.length === 1, "pending details save");
      await click("Notification Bot");
      await element('h1[title="Notification Bot"]');
      await act(async () => writeResponse.resolve());
      await until(() => text().includes("Could not reach the Agent Daemon."), "failed save reported after switching");
      assert.ok(!document.querySelector("#drawer-bot-name"));
      await click("Other Bot");
      const details = await openDrawer();
      assert.equal((await element("#drawer-bot-name") as HTMLInputElement).value, "Recovered name");
      await click("Try again", details as typeof document.body);
      await element('nav [aria-current="page"][aria-label="Recovered name"]');
      assert.deepEqual(edits, [{ name: "Recovered name" }, { name: "Recovered name" }]);
      assert.equal(bots[1]?.name, "Notification Bot");
      assert.ok(!text().includes("Could not reach the Agent Daemon."));
      break;
    }
    case "bot-sidebar-details-notification": {
      holdEdit = writeResponse.promise;
      const details = await openDrawer();
      await click("Settings", details as typeof document.body);
      const input = await renameBot() as HTMLInputElement;
      await fill("#drawer-bot-name", "Renamed");
      await act(async () => input.blur());
      await until(() => edits.length === 1, "pending save before notification");
      await click("Close drawer");
      await notifyBot(otherBot.id, "scheduled_tasks");
      await element("#scheduled-tasks-title");
      await act(async () => writeResponse.resolve());
      await element('nav [aria-current="page"][aria-label="Renamed"]');
      assert.ok(document.querySelector("#scheduled-tasks-title"));
      break;
    }
    case "bot-sidebar-details-removed": {
      const send = await workspaceEvents();
      await send("caught_up", null);
      const details = await openDrawer();
      await click("Settings", details as typeof document.body);
      await element("#bot-autonomous-tasks");
      bots.shift();
      await send("bot_list_changed", null);
      await element('nav [aria-current="page"][aria-label="Notification Bot"]');
      assert.ok(!document.querySelector("#scheduled-tasks"));
      await element('h1[title="Notification Bot"] button');
      break;
    }
    case "bot-sidebar-ctrl-details-navigation":
    case "bot-sidebar-macos-details-navigation": {
      const details = await openDrawer();
      await click("Library", details as typeof document.body);
      const library = details.querySelector<HTMLButtonElement>('[role="tab"][aria-selected="true"]')!;
      await act(async () => library.focus());
      assert.equal(library.textContent, "Library");
      assert.equal(await shortcut("ArrowRight", { altKey: true }), true);
      await element('button[aria-label="Work"][aria-pressed="true"]');
      assert.ok(details.isConnected);
      break;
    }
    case "bot-sidebar-details-modal": {
      const details = await openDrawer();
      const composer = await element('textarea[aria-label="Message"]') as HTMLTextAreaElement;
      await act(async () => composer.focus());
      assert.ok(document.activeElement === composer);
      await act(async () => browser.happyDOM.setViewport({ width: 900, height: 800 }));
      const sheet = details.closest('[role="dialog"]');
      assert.ok(sheet && sheet.contains(document.activeElement), "keyboard focus stays in the modal sheet");
      await act(async () => browser.happyDOM.setViewport({ width: 1220, height: 800 }));
      await act(async () => composer.focus());
      assert.ok(document.activeElement === composer);
      break;
    }
    case "bot-sidebar-details-resize":
    case "bot-sidebar-details-escape": {
      await element('h1[title="Other Bot"]');
      await act(async () => browser.happyDOM.setViewport({ width: 900, height: 800 }));
      const details = await openDrawer();
      const input = await renameBot() as HTMLInputElement;
      await fill("#drawer-bot-name", "Uncommitted");
      if (scenario === "bot-sidebar-details-resize") {
        for (const width of [1220, 600, 1220, 900]) {
          await act(async () => browser.happyDOM.setViewport({ width, height: 800 }));
          assert.deepEqual(edits, []);
          assert.ok(document.activeElement === input);
          assert.equal(input.value, "Uncommitted");
          assert.equal(!!details.closest('[role="dialog"]'), width < 1024);
        }
      }
      await nameKey("Escape");
      assert.ok(!input.isConnected);
      assert.ok(details.isConnected);
      assert.ok(details.closest('[role="dialog"]'));
      assert.deepEqual(edits, []);
      break;
    }
    case "bot-sidebar-narrow": {
      await element('h1[title="Other Bot"]');
      await act(async () => browser.happyDOM.setViewport({ width: 900, height: 800 }));
      await element('nav [aria-current="page"]');
      const tabletDetails = await openDrawer();
      assert.equal(tabletDetails.closest('[role="dialog"]')?.getAttribute("data-side"), "right");
      await click("Close drawer");
      await until(() => !tabletDetails.isConnected, "closed tablet details");
      assert.ok(document.activeElement === document.querySelector('h1[title="Other Bot"] button'), "close returns focus to Bot");
      await act(async () => browser.happyDOM.setViewport({ width: 600, height: 800 }));
      const trigger = await element('[data-sidebar="trigger"]') as HTMLButtonElement;
      assert.equal(await shortcut("Digit2"), true);
      await element('h1[title="Notification Bot"]');
      await act(async () => trigger.click());
      const sheet = await element('[role="dialog"] nav');
      assert.equal(await shortcut("Digit1"), true);
      await element('h1[title="Other Bot"]');
      await until(() => !sheet.isConnected, "closed sidebar sheet");
      const details = await openDrawer();
      const dialog = details.closest('[role="dialog"]');
      assert.equal(dialog?.getAttribute("data-side"), "right");
      assert.ok(!dialog?.querySelector("nav"));
      await act(async () => details.dispatchEvent(new browser.KeyboardEvent("keydown", { key: "Escape", bubbles: true })));
      await until(() => !details.isConnected, "closed details sheet");
      assert.ok(document.activeElement === document.querySelector('h1[title="Other Bot"] button'), "Escape returns focus to Bot");
      break;
    }
    case "bot-sidebar-macos-digits":
    case "bot-sidebar-ctrl-digits":
    case "bot-sidebar-old-peer-digits": {
      await element('h1[title="Other Bot"]');
      const send = await workspaceEvents();
      await send("caught_up", null);
      await send("credential_request", request);
      await element('nav [data-bot-status="credential"]');
      await checkDigits(browser, shortcut, current.macos);
      await until(() => document.activeElement?.id === "credential-request-capture", "focused credential request");
      if (protocolVersion === 16) assert.equal(spaceRequests, 0);
      break;
    }
    case "bot-sidebar-no-provider": {
      await click("Skip for now");
      await element('h1[title="Other Bot"]');
      assert.ok(!root.querySelector('[aria-label="Home"]'));
      const menu = await addMenu();
      const first = menu.querySelector('[role="menuitem"]');
      assert.equal(first?.textContent.trim(), "New Bot");
      assert.equal(first?.getAttribute("aria-disabled"), "true");
      await chooseMenuItem(menu, "New Space…");
      await fill('[role="dialog"] input', "  Work  ");
      await click("Create Space");
      await element('button[aria-label="Work"][aria-pressed="true"]');
      assert.deepEqual(spaces, [{ id: "space-0", name: "Work" }]);
      assert.ok(root.querySelector('h1[title="Other Bot"]'));
      const empty = await element('nav button[disabled]');
      assert.equal(empty.textContent.trim(), "New Bot");
      assert.equal(creations.length, 0);
      break;
    }
    case "bot-sidebar-pending": {
      await until(() => !holdList, "initial list read");
      const send = await workspaceEvents();
      // The catch-up refresh also started before the new Bot existed.
      holdList = initialList.promise;
      await send("caught_up", null);
      await until(() => !holdList, "catch-up list read");
      bots.push({ ...otherBot, id: "new", name: "New Bot from another desktop" });
      await send("bot_list_changed", null);
      const fresh = await element('nav button[aria-label="New Bot from another desktop"]');
      await act(async () => initialList.resolve());
      assert.ok(fresh.isConnected);
      break;
    }
    case "bot-sidebar-space-delete": {
      await element('h1[title="Other Bot"]');
      const send = await workspaceEvents();
      spaces.push({ id: "work", name: "Work" });
      bots.unshift({ ...otherBot, name: "Pinned", id: "pin", pinned: true });
      bots.push({ ...otherBot, name: "Writer", id: "writer", space: "work" });
      await send("caught_up", null);
      await click("Work");
      await element('nav button[aria-label="Writer"]');
      assert.ok(root.querySelector('h1[title="Other Bot"]'));
      const drawer = await openDrawer();
      await click("Settings", drawer as typeof document.body);
      await click("Delete Bot");
      await click("Delete Bot permanently");
      for (const name of ["Pinned", "Writer"]) {
        await element(`nav [aria-current="page"][aria-label="${name}"]`);
        await chooseBotAction(name, "Delete");
        await click("Delete Bot permanently");
      }
      await element('h1[title="Notification Bot"]');
      assert.ok(!root.querySelector('nav [data-bot-id]'));
      await click("Home");
      await chooseBotAction(notifiedBot.name, "Delete");
      await click("Delete Bot permanently");
      await element('main [data-slot="empty-title"]');
      assert.equal(bots.length, 0);
      break;
    }
    case "bot-sidebar-old-peer-task-notification": {
      await element('h1[title="Other Bot"]');
      holdList = initialList.promise;
      bots.push({ ...otherBot, id: "late", name: "Late Bot" });
      await notifyBot("late", "scheduled_tasks");
      await until(() => !holdList, "notification refetch without Spaces");
      await act(async () => initialList.resolve());
      await element('nav [aria-label="Late Bot"][aria-current="page"]');
      await element('#scheduled-tasks h1[title="Late Bot"]');
      break;
    }
    case "bot-sidebar-space-notification": {
      await element('h1[title="Other Bot"]');
      const send = await workspaceEvents();
      spaces.push({ id: "work", name: "Work" });
      bots[1] = { ...notifiedBot, space: "work" };
      bots.unshift({ ...otherBot, id: "pinned", name: "Pinned", space: "work", pinned: true });
      await send("caught_up", null);
      const work = await element('button[aria-label="Work"]');
      await notifyBot(notifiedBot.id, "scheduled_tasks");
      await element('#scheduled-tasks h1[title="Notification Bot"]');
      assert.equal(work.getAttribute("aria-pressed"), "true");
      await click("Home");
      await send("bot_list_changed", null);
      await notifyBot("pinned");
      await element('h1[title="Pinned"]');
      assert.equal(work.getAttribute("aria-pressed"), "false");
      assert.ok(!root.querySelector("#scheduled-tasks"));
      await notifyBot(notifiedBot.id);
      await element('nav [aria-label="Notification Bot"][aria-current="page"]');
      await notifyBot(otherBot.id);
      await element('nav [aria-label="Other Bot"][aria-current="page"]');

      holdList = initialList.promise;
      spaces.push({ id: "art", name: "Art" });
      bots.push({ ...otherBot, id: "late", name: "Artist", space: "art" });
      await notifyBot("late");
      await until(() => !holdList, "notification refetch");
      assert.ok(root.querySelector('button[aria-label="Home"][aria-pressed="true"]'));
      await act(async () => initialList.resolve());
      await element('nav [aria-label="Artist"][aria-current="page"]');
      await click("Work");
      bots[2] = { ...notifiedBot, space: "work", name: "Refreshed" };
      await send("bot_list_changed", null);
      await element('nav [aria-label="Refreshed"]');
      assert.equal(work.getAttribute("aria-pressed"), "true");
      assert.ok(root.querySelector('h1[title="Artist"]'));
      bots[2] = { ...notifiedBot, space: "art" };
      await notifyBot(notifiedBot.id);
      await element('button[aria-label="Art"][aria-pressed="true"]');
      await element('nav [aria-label="Notification Bot"][aria-current="page"]');
      break;
    }
    case "bot-sidebar-space-notification-pending":
    case "bot-sidebar-space-notification-replaced": {
      await until(() => !holdList, "initial list read");
      spaces.push({ id: "work", name: "Work" });
      bots.push({ ...otherBot, id: "new", name: "Writer", space: "work" });
      const replaced = scenario.endsWith("-replaced");
      if (replaced) holdList = initialList.promise;
      await notifyBot("new");
      if (replaced) {
        await until(() => !holdList, "notification list read");
        const send = await workspaceEvents();
        await send("caught_up", null);
      }
      const row = await element('nav [aria-label="Writer"][aria-current="page"]');
      await act(async () => initialList.resolve());
      assert.ok(row.isConnected);
      break;
    }
    case "bot-sidebar-space-notification-cancel": {
      await element('h1[title="Other Bot"]');
      const send = await workspaceEvents();
      spaces.push({ id: "work", name: "Work" }, { id: "art", name: "Art" });
      await send("caught_up", null);
      const art = await element('button[aria-label="Art"]');
      for (const action of ["switch", "select", "missing"]) {
        const target = { ...otherBot, id: action, name: "Artist", space: "art" };
        const refreshed = `Updated ${action}`;
        const waiting = Promise.withResolvers<void>();
        holdList = waiting.promise;
        if (action !== "missing") bots.push(target);
        bots.push({ ...otherBot, id: refreshed, name: refreshed, ...(action === "switch" && { space: "work" }) });
        await notifyBot(action);
        await until(() => !holdList, "notification refetch");
        if (action === "switch") await click("Work");
        if (action === "select") await click("Notification Bot");
        await act(async () => waiting.resolve());
        await element(`nav [aria-label="${refreshed}"]`);
        if (action === "switch") await click("Home");
        if (action === "missing") {
          bots.push(target, { ...otherBot, id: "later", name: "Next refresh" });
          await send("bot_list_changed", null);
          await element('nav [aria-label="Next refresh"]');
        }
        assert.equal(art.getAttribute("aria-pressed"), "false");
        assert.ok(root.querySelector(`h1[title="${action === "switch" ? otherBot.name : notifiedBot.name}"]`));
      }
      break;
    }
    case "bot-sidebar-space-menu": {
      const send = await workspaceEvents();
      spaces.push({ id: "work", name: "Work" });
      await send("caught_up", null);
      const work = await element('button[aria-label="Work"]') as HTMLButtonElement;
      const home = await element('button[aria-label="Home"]') as HTMLButtonElement;
      const labels = (menu: Awaited<ReturnType<typeof contextMenu>>) =>
        [...menu.querySelectorAll('[role="menuitem"]')].map(item => item.textContent.trim());
      const menu = await contextMenu(work, "F10");
      assert.deepEqual(labels(menu), ["New Space…", "Rename…", "Delete"]);
      assert.equal(home.getAttribute("aria-pressed"), "true");
      await dismissBotMenu(menu);
      await until(() => document.activeElement === work, "focus after Escape");
      await chooseMenuItem(await contextMenu(work), "Rename…");
      const input = await element('[role="dialog"] input') as HTMLInputElement;
      assert.equal(input.value, "Work");
      await fill('[role="dialog"] input', "   ");
      await click("Save changes");
      await element('[role="dialog"] input[aria-invalid="true"]');
      await fill('[role="dialog"] input', "  Projects ");
      await click("Save changes");
      await until(() => work.getAttribute("aria-label") === "Projects" && document.activeElement === work, "renamed dot and focus");
      await chooseMenuItem(await contextMenu(work), "Rename…");
      spaces[0] = { id: "work", name: "Elsewhere" };
      await send("bot_list_changed", null);
      await until(() => work.getAttribute("aria-label") === "Elsewhere", "name from the other desktop");
      await click("Save changes");
      await until(() => !document.querySelector('[role="dialog"]'), "closed untouched rename");
      assert.equal(spaces[0].name, "Elsewhere");
      const homeMenu = await contextMenu(home, "ContextMenu");
      assert.deepEqual(labels(homeMenu), ["New Space…"]);
      await chooseMenuItem(homeMenu, "New Space…");
      await fill('[role="dialog"] input', "Art");
      await click("Create Space");
      await element('button[aria-label="Art"][aria-pressed="true"]');
      assert.ok(root.querySelector('h1[title="Other Bot"]'));
      break;
    }
    case "bot-sidebar-space-remove": {
      await element('h1[title="Other Bot"]');
      await collapseSidebar();
      const send = await workspaceEvents();
      spaces.push({ id: "work", name: "Work" }, { id: "art", name: "Art" });
      bots.splice(1, 1);
      bots.unshift({ ...notifiedBot, pinned: true, space: "work" });
      await send("caught_up", null);
      await click("Work");
      const work = await element('button[aria-label="Work"]') as HTMLButtonElement;
      const art = await element('button[aria-label="Art"]') as HTMLButtonElement;
      await chooseMenuItem(await contextMenu(work), "Delete");
      const confirmation = await element('[role="alertdialog"]');
      assert.ok(confirmation.textContent.includes("Home"));
      await click("Cancel");
      await until(() => document.activeElement === work, "focus on the retained dot");
      assert.equal(spaces.length, 2);
      bots.push({ ...otherBot, id: "writer", name: "Writer", space: "work" });
      await send("bot_list_changed", null);
      await element('nav button[aria-label="Writer"]');
      await chooseMenuItem(await contextMenu(work), "Delete");
      failLists = true;
      await click("Delete Space");
      await element('[aria-label="Home"][aria-pressed="true"]');
      await until(() => document.activeElement === art, "focus on the adjacent dot");
      assert.equal(document.querySelector('[role="alertdialog"]'), null);
      await element('nav button[aria-label="Writer"]');
      failLists = false;
      assert.ok(root.querySelector('nav [aria-label="Pinned Bots"] [aria-label="Notification Bot"]'));
      await chooseMenuItem(await contextMenu(art), "Delete");
      await until(() => !art.isConnected && document.activeElement === root.querySelector('[data-sidebar="footer"] button[aria-label="Settings"]'), "focus on Settings after deleting last Space");
      assert.equal(spaces.length, 0);
      assert.ok(root.querySelector('h1[title="Other Bot"]'));
      break;
    }
    case "bot-sidebar-space-marks": {
      await element('h1[title="Other Bot"]');
      const send = await workspaceEvents();
      spaces.push({ id: "work", name: "Work" });
      bots[1] = { ...notifiedBot, space: "work" };
      bots.push({ ...otherBot, id: "writer", space: "work" });
      bots.unshift({ ...otherBot, id: "pin", pinned: true });
      await send("caught_up", null);
      const dot = await element('button[aria-label="Work"]');
      const mark = () => dot.querySelector("[data-space-status]")?.getAttribute("data-space-status");
      const preview = (position: string, status: string | null) => send("conversation_previews", [
        { bot: notifiedBot.id, role: "user", position, status, text: "Report" },
        { bot: "writer", role: "assistant", position, status: "working", text: "Draft" },
        { bot: "pin", role: "assistant", position, status: "approval", text: "Approve" },
      ]);
      await preview("1", "working");
      assert.equal(mark(), undefined);
      await preview("2", null);
      assert.equal(mark(), "unread");
      assert.ok(!root.querySelector('[aria-label="Home"] [data-space-status]'));
      for (const status of ["approval", "input", "failed"]) {
        await preview("2", status);
        assert.equal(mark(), "attention");
        await preview("2", null);
        assert.equal(mark(), "unread");
      }
      await send("credential_request", request);
      assert.equal(mark(), "attention");
      break;
    }
    case "bot-sidebar-space-sync": {
      const send = await workspaceEvents();
      await send("caught_up", null);
      const row = await element('nav button[aria-label="Notification Bot"]');
      const pending = Promise.withResolvers<void>();
      holdSpaces = pending.promise;
      spaces.push({ id: "work", name: "Work" });
      bots[1] = { ...notifiedBot, space: "work" };
      await send("bot_list_changed", null);
      await until(() => !row.isConnected, "Bot leaves Home before the Space list arrives");
      const reads = spaceRequests;
      bots[0] = { ...otherBot, name: "Edited" };
      await send("bot_profile_changed", otherBot.id);
      await element('nav button[aria-label="Edited"]');
      assert.equal(spaceRequests, reads, "a profile edit must not restart a pending Space list");
      holdSpaces = undefined;
      await act(async () => pending.resolve());
      await click("Work");
      await element('nav button[aria-label="Notification Bot"]');
      holdList = initialList.promise;
      spaces.push({ id: "art", name: "Art" });
      bots[1] = { ...notifiedBot, space: "art" };
      await send("bot_list_changed", null);
      await click("Art");
      assert.ok(!root.querySelector('nav button[aria-label="Notification Bot"]'));
      await act(async () => initialList.resolve());
      await element('nav button[aria-label="Notification Bot"]');

      const delayedBots = Promise.withResolvers<void>();
      holdList = delayedBots.promise;
      spaces.pop();
      bots[1] = notifiedBot;
      await send("bot_list_changed", null);
      await element('button[aria-label="Home"][aria-pressed="true"]');
      await act(async () => delayedBots.resolve());
      await element('nav button[aria-label="Notification Bot"]');

      spaces[0] = { id: "work", name: "Projects" };
      bots[1] = { ...notifiedBot, space: "work" };
      await send("bot_list_changed", null);
      await click("Projects");
      const projectsBot = await element('nav button[aria-label="Notification Bot"]');
      const delayedSpaces = Promise.withResolvers<void>();
      holdSpaces = delayedSpaces.promise;
      spaces.splice(0, 1, { id: "archive", name: "Archive" });
      bots[1] = notifiedBot;
      await send("bot_list_changed", null);
      await until(() => !projectsBot.isConnected, "Bot moves before the Space disappears");
      await act(async () => delayedSpaces.resolve());
      await element('button[aria-label="Home"][aria-pressed="true"]');
      await element('nav button[aria-label="Notification Bot"]');
      break;
    }
    case "bot-sidebar-spaces": {
      await element('h1[title="Other Bot"]');
      await collapseSidebar();
      await chooseMenuItem(await addMenu(), "New Space…");
      await fill('[role="dialog"] input', "Work");
      await click("Create Space");
      await element('[data-sidebar="footer"] [aria-label="Work"][aria-pressed="true"]');
      assert.ok(root.querySelector('[data-sidebar="footer"] button[aria-label="Settings"]'));
      assert.ok(!root.querySelector("nav [data-bot-id]"));
      await chooseMenuItem(await addMenu(), "New Bot");
      await fill("#bot-name", "First Bot");
      await click("Create Bot");
      await element('nav button[aria-current="page"][aria-label="First Bot"]');
      assert.equal(creations[0]?.space, "space-0");
      await click("Home");
      await element('nav button[aria-label="Other Bot"]');
      assert.ok(root.querySelector('h1[title="First Bot"]'));
      await click("Work");
      return savedStorage();
    }
    case "bot-sidebar-spaces-restart": {
      await element('[aria-label="Work"][aria-pressed="true"]');
      await element('nav [aria-current="page"][aria-label="First Bot"]');
      const send = await workspaceEvents();
      await send("caught_up", null);
      spaces.splice(0, 1, { id: "other-space", name: "Archive" });
      delete bots[2]!.space;
      await send("bot_list_changed", null);
      await element('[aria-label="Home"][aria-pressed="true"]');
      await element('nav [aria-current="page"][aria-label="First Bot"]');
      assert.ok(root.querySelector('button[aria-label="Archive"]'));
      break;
    }
    case "bot-sidebar-move": {
      async function moveMenu(checked: string) {
        const menu = await botMenu(notifiedBot.name);
        const move = [...menu.querySelectorAll<HTMLButtonElement>('[role="menuitem"]')].find(item => item.textContent.trim() === "Move to");
        assert.ok(move);
        await act(async () => move.click());
        const active = await element('[role="menuitemradio"][aria-checked="true"]');
        assert.equal(active.textContent.trim(), checked);
        const sub = active.closest('[role="menu"]')!;
        assert.deepEqual([...sub.querySelectorAll('[role="menuitemradio"]')].map(item => item.textContent.trim()), ["Home", ...spaces.map(space => space.name)]);
        return sub;
      }
      const drawer = await openDrawer();
      await chooseBotAction(notifiedBot.name, "Pin");
      const pinned = await element('nav [aria-label="Pinned Bots"] button');
      await chooseMenuItem(await moveMenu("Home"), "New Space…");
      await fill('[role="dialog"] input', "Work");
      await click("Create Space");
      await element('button[aria-label="Home"][aria-pressed="true"]');
      await until(() => bots[1]?.space === "space-0", "moved pin");
      assert.ok(pinned.isConnected);
      const menu = await moveMenu("Work");
      await act(async () => menu.querySelector<HTMLButtonElement>('[role="menuitemradio"]')!.click());
      await until(() => !menu.isConnected, "closed Move to menu");
      await until(() => !bots[1]?.space, "moved home");
      assert.ok(pinned.isConnected);
      await chooseBotAction(notifiedBot.name, "Unpin");
      await until(() => !pinned.isConnected, "unpin");
      const again = await moveMenu("Home");
      await act(async () => again.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]')[1]!.click());
      await until(() => !root.querySelector('nav button[aria-label="Notification Bot"]'), "row removed from Home");
      assert.ok(drawer.isConnected);
      assert.ok(root.querySelector('button[aria-label="Home"][aria-pressed="true"]'));
      await click("Work");
      await element('nav button[aria-label="Notification Bot"]');
      assert.deepEqual(edits, [{ pin: { kind: "pin" } }, { space: { kind: "space", id: "space-0" } },
        { space: { kind: "home" } }, { pin: { kind: "unpin" } }, { space: { kind: "space", id: "space-0" } }]);
      assert.ok(root.querySelector('h1[title="Other Bot"]'));
      assert.equal(streams.has("/bots/notified/events"), false);
      break;
    }
    case "bot-sidebar-drop": {
      failNextEdit = true;
      bots.unshift({ ...otherBot, id: "inserted", name: "Inserted" });
      const send = await workspaceEvents();
      await send("caught_up", null);
      const order = () => [...root.querySelectorAll("nav [data-bot-id]")].map(item => item.getAttribute("data-bot-id"));
      const row = await element('nav button[aria-label="Notification Bot"]');
      const first = await element('nav button[aria-label="Other Bot"]');
      // Keep the pointer over the first visible row as the list changes.
      browser.document.elementFromPoint = () => root.querySelector("nav [data-bot-id]");
      const inserted = await element('nav button[aria-label="Inserted"]');
      first.getBoundingClientRect = inserted.getBoundingClientRect = () => new browser.DOMRect(0, 0, 200, 64);
      await pointer(row, "pointerdown", 100);
      await pointer(row, "pointermove", 10);
      await until(() => root.textContent.includes("Drop to pin"), "pin target");
      const pinTarget = root.querySelector('[data-bot-drop="pins"]');
      assert.equal(pinTarget?.getAttribute("data-drop-state"), "idle");
      assert.ok(row.isConnected, "the drag preview leaves the source in its list");
      assert.ok(row.closest(".opacity-50"), "the drag source is dimmed");
      assert.ok(browser.document.body.hasPointerCapture(1));
      const slotBefore = (button: typeof inserted) => button.parentElement?.previousElementSibling?.matches("[data-bot-drop-indicator]");
      assert.ok(slotBefore(inserted));
      // A no-op drop over the dragged Bot's own position leaves no open slot.
      row.getBoundingClientRect = () => new browser.DOMRect(0, 128, 200, 64);
      await pointer(row, "pointermove", 150);
      assert.equal(root.querySelector("[data-bot-drop-indicator]"), null);
      browser.document.elementFromPoint = () => pinTarget;
      await pointer(row, "pointermove", 4);
      assert.equal(pinTarget?.getAttribute("data-drop-state"), "active");
      assert.equal(root.querySelector("[data-bot-drop-indicator]"), null);
      browser.document.elementFromPoint = () => root.querySelector("nav [data-bot-id]");
      await pointer(row, "pointermove", 10);
      assert.equal(pinTarget?.getAttribute("data-drop-state"), "idle");
      assert.ok(slotBefore(inserted));
      bots.shift();
      await send("bot_list_changed", null);
      await until(() => !inserted.isConnected, "removed row under stationary pointer");
      assert.ok(slotBefore(first), "the slot follows the current first row");
      await pointer(row, "pointerup", 10);
      await until(() => order()[0] === "notified", "pending placement");
      assert.deepEqual(edits, [{ space: { kind: "home", before: "other" } }]);
      assert.deepEqual(order(), ["notified", "other"]);
      bots.unshift({ ...otherBot, id: "added", name: "Added" });
      await send("bot_list_changed", null);
      await element('nav button[aria-label="Added"]');
      assert.deepEqual(order(), ["added", "notified", "other"]);
      bots.splice(1, 1, { ...otherBot, id: "replacement", name: "Replacement" });
      await act(async () => writeResponse.resolve());
      await until(() => root.textContent.includes("Could not reach the Agent Daemon."), "placement error");
      await element('nav button[aria-label="Replacement"]');
      assert.deepEqual(order(), ["added", "replacement", "notified"]);
      spaces.push({ id: "work", name: "Work" });
      await send("bot_list_changed", null);
      await element('button[aria-label="Work"]');
      await click("Try again");
      await until(() => edits.length === 2 && !root.textContent.includes("Could not reach the Agent Daemon."), "retried placement");
      (document.activeElement as HTMLButtonElement).blur();
      await click("Work");
      assert.equal(document.activeElement, document.body);
      assert.equal(streams.has("/bots/notified/events"), false);
      break;
    }
    case "bot-sidebar-dot": {
      await element('h1[title="Other Bot"]');
      const send = await workspaceEvents();
      spaces.push({ id: "work", name: "Work" });
      bots[1] = { ...notifiedBot, pinned: true };
      await send("caught_up", null);
      const dot = await element('button[aria-label="Work"]');
      const tile = await element('nav [aria-label="Pinned Bots"] button');
      browser.document.elementFromPoint = () => dot;
      await pointer(tile, "pointerdown", 10);
      await pointer(tile, "pointermove", 100);
      await until(() => browser.document.body.textContent.includes("Work"), "Space name while hovering");
      const home = 'button[aria-label="Home"][aria-pressed="true"]';
      assert.ok(root.querySelector(home));
      await pointer(tile, "pointerup", 100);
      await until(() => !tile.isConnected && edits.length > 0, "pin moved to Work");
      assert.deepEqual(edits, [{ pin: { kind: "unpin" }, space: { kind: "space", id: "work" } }]);
      assert.ok(root.querySelector(home));
      assert.equal(streams.has("/bots/notified/events"), false);
      // The last Bot leaves Work on screen before the daemon confirms the move.
      await click("Work");
      const last = await element('nav button[aria-label="Notification Bot"]');
      browser.document.elementFromPoint = () => root.querySelector('button[aria-label="Home"]');
      const moving = Promise.withResolvers<void>();
      holdEdit = moving.promise;
      await pointer(last, "pointerdown", 10);
      await pointer(last, "pointermove", 100);
      await pointer(last, "pointerup", 100);
      await until(() => !last.isConnected && edits.length === 2, "pending move to Home");
      await chooseMenuItem(await contextMenu(dot as HTMLButtonElement), "Delete");
      await element('[role="alertdialog"]');
      assert.equal(spaces.length, 1);
      await act(async () => moving.resolve());
      break;
    }
    case "bot-sidebar-cancel": {
      const send = await workspaceEvents();
      await send("caught_up", null);
      await collapseSidebar();
      const row = await element('nav button[aria-label="Notification Bot"]');
      browser.document.elementFromPoint = () => row;
      for (const options of [{ button: 2 }, { ctrlKey: true }, { pointerType: "touch" }, { isPrimary: false }]) {
        await pointer(row, "pointerdown", 100, options);
        await pointer(row, "pointermove", 10, options);
        assert.ok(!browser.document.body.hasPointerCapture(1));
        await pointer(row, "pointerup", 10, options);
      }
      await pointer(row, "pointerdown", 100);
      await pointer(row, "pointermove", 98);
      assert.ok(!browser.document.body.hasPointerCapture(1));
      await pointer(row, "pointermove", 10);
      await until(() => root.textContent.includes("Drop to pin"), "collapsed pin target");
      bots[1] = { ...notifiedBot, name: "Renamed" };
      await send("bot_profile_changed", notifiedBot.id);
      await element('nav button[aria-label="Renamed"]');
      assert.ok(root.textContent.includes("Drop to pin"));
      bots.pop();
      await send("bot_list_changed", null);
      await until(() => !row.isConnected && !root.textContent.includes("Drop to pin"), "cancel after deletion");
      await pointer(browser.document.body, "pointerup", 10);
      assert.deepEqual(edits, []);
      break;
    }
    case "bot-sidebar-pins": {
      const drawer = await openDrawer();
      const send = await workspaceEvents();
      await send("caught_up", null);
      await send("conversation_previews", [{
        bot: notifiedBot.id, role: "assistant", position: "1", status: "approval", text: "Daily **report**",
      }]);
      const area = 'nav [aria-label="Pinned Bots"]';
      const target = 'button[aria-label="Notification Bot"]';
      const row = await element(`nav ${target}`);
      const colors = avatarColors(row, 52);
      assert.equal(root.querySelector(area), null);
      await chooseBotAction(notifiedBot.name, "Pin");
      const pinned = await element(`${area} ${target}`);
      await until(() => document.activeElement === pinned, "focus on the new pin");
      assert.equal(root.querySelectorAll(`nav ${target}`).length, 1);
      assert.equal(pinned.textContent, notifiedBot.name);
      assert.ok(pinned.querySelector('[data-bot-status="approval"]'));
      assert.deepEqual(avatarColors(pinned, 60), colors);
      async function previewOf(button: typeof pinned) {
        await act(async () => button.dispatchEvent(new browser.MouseEvent("mouseenter")));
        return element('[data-slot="tooltip-content"]:not([hidden])');
      }
      const preview = await previewOf(pinned);
      assert.ok(preview.textContent.includes(`${notifiedBot.name} · Approval required`));
      assert.equal(pinned.hasAttribute("title"), false);
      assert.deepEqual(avatarColors(preview, 16), colors);
      assert.equal(preview.querySelector("strong")?.textContent, "report");
      await send("conversation_previews", [{
        bot: notifiedBot.id, role: "assistant", position: "2", status: "approval", text: "Updated report",
      }]);
      assert.ok(preview.textContent.includes("Updated report"));
      await act(async () => pinned.dispatchEvent(new browser.MouseEvent("mouseleave")));
      await until(() => !preview.isConnected, "dismissed pin preview");
      const menu = await botMenu(notifiedBot.name, "ContextMenu");
      const items = [...menu.querySelectorAll('[role="menuitem"]')];
      assert.deepEqual(items.map(item => item.textContent.trim()), ["Unpin", "Move to", "Mark as read", "Delete"]);
      assert.ok(items.every(item => item.querySelector("svg")));
      await dismissBotMenu(menu);
      await collapseSidebar();
      const collapsed = await element(`${area} ${target}`);
      assert.deepEqual(avatarColors(collapsed, 48), colors);
      assert.ok(collapsed.querySelector('[data-bot-status="approval"]'));
      assert.ok(root.querySelector('nav [data-sidebar="separator"]'));
      assert.ok((await previewOf(collapsed)).textContent.includes("Updated report"));
      await chooseBotAction(notifiedBot.name, "Unpin");
      await until(() => !root.querySelector(area), "no pins left");
      await until(() => document.activeElement === root.querySelector(`nav ${target}`), "focus on the restored row");
      assert.equal(root.querySelector('nav [data-sidebar="separator"]'), null);
      assert.deepEqual([...root.querySelectorAll("nav [data-bot-id]")].map(item => item.getAttribute("data-bot-id")), [otherBot.id, notifiedBot.id]);
      assert.deepEqual(edits, [{ pin: { kind: "pin" } }, { pin: { kind: "unpin" } }]);
      // Another desktop pinned both Bots in a different order.
      bots.splice(0, 2, { ...notifiedBot, pinned: true }, { ...otherBot, pinned: true });
      await send("bot_profile_changed", notifiedBot.id);
      await until(() => root.querySelectorAll(`${area} button`).length === 2, "pins from the other desktop");
      assert.deepEqual([...root.querySelectorAll("nav [data-bot-id]")].map(item => item.getAttribute("data-bot-id")), [notifiedBot.id, otherBot.id]);
      assert.ok(root.querySelector('nav [data-bot-drop="rows"] button[aria-label="New Bot"]'));
      assert.ok(drawer.isConnected);
      assert.ok(root.querySelector('nav [aria-current="page"][aria-label="Other Bot"]'));
      assert.equal(streams.has("/bots/notified/events"), false);
      break;
    }
    case "bot-sidebar-menu": {
      const drawer = await openDrawer();
      const button = await element('nav button[aria-label="Notification Bot"]');
      for (const gesture of ["mouse", "ContextMenu", "F10"] as const) {
        const menu = await botMenu(notifiedBot.name, gesture);
        const last = [...menu.querySelectorAll('[role="menuitem"]')].at(-1)!;
        assert.equal(last.textContent.trim(), "Delete");
        assert.equal(last.getAttribute("data-variant"), "destructive");
        assert.ok(last.querySelector("svg"));
        await dismissBotMenu(menu);
        await until(() => document.activeElement === button, "focus back on the Bot");
        assert.ok(drawer.isConnected);
        assert.equal(button.hasAttribute("aria-current"), false);
        assert.equal(streams.has("/bots/notified/events"), false);
      }
      const menu = await botMenu(notifiedBot.name);
      const sync = await until(() => streams.get("/conversations/events"), "workspace sync");
      bots.pop();
      await act(async () => sync.onmessage({ connectionGeneration: "0", sequence: 1,
        payload: { kind: "event", id: null, event: "caught_up", data: "null" } }));
      await until(() => !menu.isConnected, "closed menu after removal");
      assert.equal(document.activeElement?.getAttribute("aria-label"), otherBot.name);
      break;
    }
    case "bot-sidebar-delete": {
      const drawer = await openDrawer();
      const button = await element('nav button[aria-label="Notification Bot"]');
      const active = await element('nav [aria-current="page"]');
      await chooseBotAction(notifiedBot.name, "Delete");
      const dialog = await element('[role="alertdialog"]');
      assert.ok(dialog.textContent.includes(notifiedBot.name));
      assert.ok(dialog.textContent.includes("Facts and preferences shared by your Bots are kept."));
      await until(() => document.activeElement?.textContent.trim() === "Cancel", "safe initial focus in deletion confirmation");
      await click("Cancel");
      await until(() => document.activeElement === button, "focus after cancel");
      assert.equal(bots.length, 2);
      await chooseBotAction(notifiedBot.name, "Delete");
      await click("Delete Bot permanently");
      await until(() => !button.isConnected && document.activeElement === active, "focus on the remaining Bot");
      assert.deepEqual(bots, [otherBot]);
      assert.ok(drawer.isConnected);
      assert.equal(active.getAttribute("aria-current"), "page");
      assert.equal(streams.has("/bots/notified/events"), false);

      await chooseBotAction(otherBot.name, "Delete");
      const send = await workspaceEvents();
      bots.push({ ...otherBot, id: "new", name: "New neighbor" });
      await send("caught_up", null);
      const neighbor = await element('nav button[aria-label="New neighbor"]');
      await click("Delete Bot permanently");
      await until(() => document.activeElement === neighbor, "focus on the neighbor added during confirmation");
      break;
    }
    case "bot-sidebar-old-peer": {
      await click("Global search");
      const upgrade = await element('[role="dialog"]');
      assert.ok(upgrade.textContent.includes("Update the Agent Daemon"));
      assert.equal(upgrade.querySelector("input"), null);
      await click("Close", upgrade);
      failNextEdit = true;
      const drawer = await openDrawer();
      const row = await element('nav button[aria-label="Notification Bot"]');
      await pointer(row, "pointerdown", 100);
      await pointer(row, "pointermove", 10);
      assert.ok(!browser.document.body.hasPointerCapture(1));
      await pointer(row, "pointerup", 10);
      const menu = await botMenu(notifiedBot.name);
      const pin = menu.querySelector<HTMLButtonElement>('[role="menuitem"]')!;
      assert.equal(pin.textContent.trim(), "Pin");
      assert.equal(pin.getAttribute("aria-disabled"), "true");
      const move = menu.querySelectorAll('[role="menuitem"]')[1]!;
      assert.equal(move.textContent.trim(), "Move to");
      assert.equal(move.getAttribute("aria-disabled"), "true");
      assert.ok(menu.textContent.includes("Update the Agent Daemon"));
      await act(async () => pin.click());
      assert.deepEqual(edits, []);
      await dismissBotMenu(menu);
      await chooseBotAction(notifiedBot.name, "Rename Bot");
      const name = "nav input";
      const input = await element(name) as HTMLInputElement;
      assert.equal(input.value, notifiedBot.name);
      assert.ok(document.activeElement === input, "focus on the new editor");
      await fill(name, "Discard me");
      await nameKey("Enter", true);
      await nameKey("Escape");
      assert.ok(!input.isConnected && drawer.isConnected);
      assert.equal(document.activeElement?.getAttribute("aria-label"), notifiedBot.name);
      await chooseBotAction(notifiedBot.name, "Rename Bot");
      await fill(name, "  ");
      await nameKey("Enter");
      const editing = await element('nav input[aria-invalid="true"]') as HTMLInputElement;
      assert.equal(edits.length, 0);
      await fill(name, " Reports ");
      const composer = await element('textarea[aria-label="Message"]') as HTMLTextAreaElement;
      await act(async () => composer.focus());
      await element('nav button[aria-label="Notification Bot"]');
      assert.ok(document.activeElement === composer, "cancel keeps focus on the clicked control");
      assert.ok(!editing.isConnected);
      assert.deepEqual(edits, []);
      await chooseBotAction(notifiedBot.name, "Rename Bot");
      await fill(name, " Reports ");
      await nameKey("Enter");
      await until(() => edits.length === 1, "save on Enter");
      await act(async () => writeResponse.resolve());
      await until(() => document.querySelector("nav")?.textContent.includes("Could not reach the Agent Daemon."), "failed sidebar rename");
      await fill(name, " Revised ");
      await nameKey("Enter");
      await element('nav button[aria-label="Revised"]');
      assert.deepEqual(edits, [{ name: "Reports" }, { name: "Revised" }]);
      assert.equal(streams.has("/bots/notified/events"), false);
      await chooseBotAction("Revised", "Rename Bot");
      await fill(name, "  ");
      await nameKey("Enter");
      await element('nav input[aria-invalid="true"]');
      await chooseBotAction(otherBot.name, "Rename Bot");
      assert.equal((await element(name) as HTMLInputElement).value, otherBot.name);
      assert.ok(!root.querySelector('nav input[aria-invalid="true"]'), "each rename owns its errors");
      await nameKey("Escape");
      assert.ok(document.querySelector('nav [aria-current="page"][aria-label="Other Bot"]'));
      const add = await addMenu();
      const space = add.querySelectorAll('[role="menuitem"]')[1]!;
      assert.equal(space.textContent.trim(), "New Space…");
      assert.equal(space.getAttribute("aria-disabled"), "true");
      assert.ok(add.textContent.includes("Update the Agent Daemon"));
      await chooseMenuItem(add, "New Bot");
      await fill("#bot-name", "First Bot");
      await click("Create Bot");
      await checkCreatedBot();
      assert.ok(!Object.hasOwn(creations[0]!, "space"));
      assert.equal(spaceRequests, 0);
      break;
    }
    case "bot-sidebar-collapsed-menu": {
      await element('nav button[aria-label="Notification Bot"]');
      await collapseSidebar();
      for (const gesture of ["mouse", "ContextMenu", "F10"] as const) {
        const menu = await botMenu(notifiedBot.name, gesture);
        const items = [...menu.querySelectorAll('[role="menuitem"]')];
        assert.deepEqual(items.map(item => item.textContent.trim()), ["Pin", "Move to", "Mark as unread", "Delete"]);
        assert.equal(menu.querySelectorAll('[role="separator"]').length, 1);
        await dismissBotMenu(menu);
      }
      await toggleSidebar();
      await chooseBotAction(notifiedBot.name, "Rename Bot");
      const input = await element("nav input") as HTMLInputElement;
      assert.equal(input.value, notifiedBot.name);
      assert.ok(document.activeElement === input);
      await nameKey("Escape");
      assert.deepEqual(edits, []);
      assert.equal(streams.has("/bots/notified/events"), false);
      break;
    }
    case "bot-sidebar-unread":
    case "bot-sidebar-restart": {
      const button = await element('nav button[aria-label="Notification Bot"]');
      const send = await workspaceEvents();
      await send("caught_up", null);
      const preview = (role: string, position: string) => send("conversation_previews", [{
        bot: notifiedBot.id, role, position, status: null, text: "Daily report",
      }]);
      if (scenario === "bot-sidebar-unread") {
        for (const state of ["absent", "user"]) {
          if (state === "user") await preview("user", "9007199254740992");
          const menu = await botMenu(notifiedBot.name);
          const items = [...menu.querySelectorAll('[role="menuitem"]')];
          assert.deepEqual(items.map(item => item.textContent.trim()), ["Pin", "Move to", "Mark as unread", "Rename Bot", "Delete"]);
          assert.ok(items.every(item => item.querySelector("svg")));
          assert.equal(items[2]!.getAttribute("aria-disabled"), "true");
          await dismissBotMenu(menu);
        }
        await preview("assistant", "9007199254740993");
        await chooseBotAction(notifiedBot.name, "Mark as read");
        assert.ok(!button.querySelector("[data-bot-status]"));
        await chooseBotAction(notifiedBot.name, "Mark as unread");
      } else {
        await preview("assistant", "9007199254740993");
      }
      assert.ok(button.querySelector('[data-bot-status="unread"]'));
      assert.equal(streams.has("/bots/notified/events"), false);
      return savedStorage();
    }
    case "bot-sidebar-open": {
      const button = await element('nav [aria-current="page"][aria-label="Other Bot"]');
      const send = await workspaceEvents();
      await send("caught_up", null);
      const preview = (position: string, status: string | null = null) => send("conversation_previews", [{
        bot: otherBot.id, role: "assistant", position, status, text: "Daily report",
      }]);
      const unread = () => !!button.querySelector('[data-bot-status="unread"]');
      const visibility = (hidden: boolean) => act(async () => {
        Object.defineProperty(document, "hidden", { configurable: true, value: hidden });
        document.dispatchEvent(new browser.Event("visibilitychange"));
      });
      await preview("1");
      await chooseBotAction(otherBot.name, "Mark as unread");
      assert.ok(unread());
      await preview("1", "working");
      assert.ok(unread());
      await chooseBotAction(notifiedBot.name, "Delete");
      await click("Cancel");
      await visibility(true);
      await visibility(false);
      assert.ok(unread());
      await chooseBotAction(otherBot.name, "Mark as read");
      assert.ok(!unread());
      await chooseBotAction(otherBot.name, "Mark as unread");
      await click(notifiedBot.name);
      assert.ok(unread());
      await click(otherBot.name);
      assert.ok(!unread());
      await chooseBotAction(otherBot.name, "Mark as unread");
      await visibility(true);
      await preview("2");
      assert.ok(unread());
      await visibility(false);
      assert.ok(!unread());
      await chooseBotAction(otherBot.name, "Mark as unread");
      await preview("3");
      assert.ok(!unread());
      await chooseBotAction(notifiedBot.name, "Rename Bot");
      await preview("4");
      assert.ok(!unread(), "an inline editor leaves the open conversation visible");
      await nameKey("Escape");
      break;
    }
    case "bot-sidebar-attention": {
      const button = await element('nav button[aria-label="Notification Bot"]');
      const send = await workspaceEvents();
      await send("caught_up", null);
      let position = 0;
      const preview = (status: string | null) => send("conversation_previews", [{
        bot: notifiedBot.id, role: "assistant", position: String(++position), status, text: "Daily report",
      }]);
      await preview(null);
      for (const status of ["approval", "input", "failed", "credential"]) {
        if (status === "credential") await send("credential_request", request);
        await preview(status === "credential" ? null : status);
        await chooseBotAction(button.getAttribute("aria-label")!, "Mark as read");
        assert.ok(button.querySelector(`[data-bot-status="${status}"]`));
        const menu = await botMenu(button.getAttribute("aria-label")!);
        assert.ok(menu.textContent.includes("Mark as unread"));
        await dismissBotMenu(menu);
      }
      break;
    }
    case "bot-previews": {
      const other = await element('nav button[aria-label="Notification Bot"]');
      const send = await workspaceEvents();
      const update = (position: string, status: string | null, incoming = true) => send("conversation_previews", [{
        bot: notifiedBot.id, text: "Daily **report**\n  is ready", position, status, role: incoming ? "assistant" : "user",
      }]);
      const indicator = () => other.querySelector("[data-bot-status]")?.getAttribute("data-bot-status");
      // A compatible older daemon supplies cards through the active Conversation only.
      const active = await element('nav [aria-current="page"]');
      const conversation = await until(() => streams.get("/bots/other/events"), "selected Conversation");
      await act(async () => conversation.onmessage({ connectionGeneration: "0", sequence: 1, payload: {
        kind: "event", id: "1", event: "item", data: JSON.stringify({
          kind: "message", position: "1", settled: false, message: { id: 1, role: "assistant", text: "", cards: [{
            id: "draft-card", kind: "question", blocking: true,
            question: { id: "draft", prompt: "Which draft is ready?", kind: "text", required: true },
          }] },
        }),
      } }));
      assert.ok(active.textContent.includes("Which draft is ready?"));
      await send("caught_up", null);
      await update("9007199254740992", null);
      assert.ok(other.textContent.includes("Daily report is ready"));
      assert.equal(other.querySelector("strong")?.textContent, "report");
      assert.equal(indicator(), undefined);
      await update("9007199254740993", "working");
      assert.equal(indicator(), "unread");
      for (const status of ["approval", "input", "failed"]) {
        await update("9007199254740993", status);
        assert.equal(indicator(), status);
      }
      await update("9007199254740993", null);
      assert.equal(indicator(), "unread");
      await collapseSidebar();
      assert.ok(other.querySelector('[data-bot-status="unread"]')?.classList.contains("absolute"));
      assert.equal(streams.has("/bots/notified/events"), false);
      await click(notifiedBot.name);
      await element('nav [aria-current="page"][aria-label="Notification Bot"]');
      assert.equal(indicator(), undefined);
      await update("9007199254740993", "approval");
      assert.equal(indicator(), "approval");
      await update("9007199254740993", null);
      assert.equal(indicator(), undefined);
      await click(otherBot.name);
      await update("9007199254740994", "working", false);
      assert.equal(indicator(), "working");
      break;
    }
    case "bot-avatars": {
      const selected = await element('nav [aria-current="page"][aria-label="Other Bot"]');
      const other = await element('nav button[aria-label="Notification Bot"]:not([aria-current])');
      const colors = avatarColors(selected, 52);
      const otherColors = avatarColors(other, 52);
      const conversation = await until(() => streams.get("/bots/other/events"), "selected Conversation");
      const moving = "[data-part][transform]";
      const face = selected.querySelector("svg")!;
      assert.ok(selected.querySelector(moving));
      assert.equal(other.querySelector(moving), null);
      assert.notEqual(face.innerHTML, other.querySelector("svg")!.innerHTML);
      bots[0] = { ...otherBot, name: "Renamed Bot" };
      await act(async () => conversation.onmessage({ connectionGeneration: "0", sequence: 1, payload: {
        kind: "event", id: "1", event: "bot", data: JSON.stringify(bots[0]),
      } }));
      const trigger = await element('h1[title="Renamed Bot"]');
      assert.deepEqual(avatarColors(trigger, 32), colors);
      const renamed = await element('nav [aria-current="page"][aria-label="Renamed Bot"]');
      assert.equal(renamed.querySelector("svg"), face);
      const stillPose = (surface: typeof trigger) => [...surface.querySelectorAll(moving)].map(part => part.getAttribute("transform"));
      const idle = stillPose(trigger);
      assert.deepEqual(stillPose(renamed), idle);
      await act(async () => conversation.onmessage({ connectionGeneration: "0", sequence: 2, payload: {
        kind: "event", id: "2", event: "item", data: JSON.stringify({
          kind: "message", position: "1", settled: false, message: { id: 1, role: "user", text: "Check totals" },
          work: { messageId: 1, status: "running" },
        }),
      } }));
      const marker = await element('[role="status"] [data-slot="marker-icon"]');
      assert.equal(marker.querySelector(moving), null);
      assert.ok(text().includes("Working…"));
      const working = stillPose(trigger);
      assert.notDeepEqual(working, idle);
      assert.deepEqual(stillPose(renamed), working);
      await act(async () => conversation.onmessage({ connectionGeneration: "0", sequence: 3, payload: {
        kind: "event", id: null, event: "native_desktop_consent", data: JSON.stringify(true),
      } }));
      const attention = stillPose(trigger);
      assert.notDeepEqual(attention, working);
      assert.deepEqual(stillPose(renamed), attention);
      assert.ok(!text().includes("Working…"));

      const sync = await until(() => streams.get("/conversations/events"), "workspace sync");
      await act(async () => sync.onmessage({ connectionGeneration: "0", sequence: 1, payload: {
        kind: "event", id: null, event: "caught_up", data: "",
      } }));
      const composer = 'textarea[aria-label="Message"]';
      await fill(composer, "Keep this draft");
      // Another desktop edits the unselected Bot. The daemon now lists it first by name.
      bots.splice(0, 2, { ...notifiedBot, avatar: metheusAvatar }, bots[0]!);
      for (const sequence of [2, 3]) {
        await act(async () => sync.onmessage({ connectionGeneration: "0", sequence, payload: {
          kind: "event", id: null, event: "bot_profile_changed", data: JSON.stringify(notifiedBot.id),
        } }));
      }
      await until(() => avatarColors(other, 52).includes(metheusAvatar.colors.flame), "updated sidebar avatar");
      assert.notDeepEqual(avatarColors(other, 52), otherColors);
      assert.equal(renamed.getAttribute("aria-current"), "page");
      assert.deepEqual(stillPose(trigger), attention);
      assert.equal(streams.get("/bots/other/events"), conversation);
      assert.equal((await element(composer) as HTMLTextAreaElement).value, "Keep this draft");
      assert.ok(await element('h1 button:not([disabled])'));
      await act(async () => sync.onmessage({ connectionGeneration: "0", sequence: 4, payload: {
        kind: "event", id: null, event: "credential_request", data: JSON.stringify(request),
      } }));
      const label = "Notification Bot · Credential requested";
      const alert = await element(`nav button[aria-label="${label}"]`);
      assert.ok(alert.querySelector('[data-bot-status="credential"] svg'));
      assert.ok(avatarColors(alert, 52).includes(metheusAvatar.colors.flame));
      assert.equal(streams.has("/bots/notified/events"), false);
      await click(label);
      await element('nav [aria-current="page"][aria-label="Notification Bot · Credential requested"]');
      assert.ok(avatarColors(trigger, 32).includes(metheusAvatar.colors.flame));
      await until(() => browser.document.activeElement?.id === "credential-request-capture", "focused credential request");
      assert.equal(renamed.querySelector(moving), null);
      assert.ok(trigger.querySelector(moving));
      break;
    }
    case "bot-avatar-parts": {
      const editor = await editAvatar();
      assert.ok(editor.textContent.includes("配色"));
      assert.ok(editor.textContent.includes("動作風格"));
      assert.ok(!editor.textContent.includes("眼睛"));
      await choose("#drawer-avatar-palette", "冰藍");
      const colors = avatarColors(editor, 96);
      await choose("#drawer-avatar-personality", "活潑");
      assert.deepEqual(avatarColors(editor, 96), colors);
      await click("自訂細節");
      assert.ok(editor.textContent.includes("眼睛"));
      const eyes = await element("#drawer-avatar-eyes") as HTMLButtonElement;
      await act(async () => {
        eyes.focus();
        eyes.dispatchEvent(new browser.KeyboardEvent("keydown", { key: "ArrowDown", bubbles: true }));
      });
      await element('[role="listbox"]');
      const blocks = await until(() => [...document.querySelectorAll<HTMLButtonElement>('[role="option"]')]
        .find(item => item.textContent === "方塊"), "square eyes");
      await act(async () => blocks.click());
      // Stripes conflict with the seeded grin. Keep the explicit eyes and let the resolver pick a compatible mouth.
      await choose("#drawer-avatar-cheeks", "條紋");
      await choose("#drawer-avatar-style", "Metheus");
      assert.ok(!editor.querySelector("#drawer-avatar-palette, #drawer-avatar-eyes"));
      assert.ok(!editor.textContent.includes("自訂細節"));
      assert.ok(editor.textContent.includes("活潑"));
      await choose("#drawer-avatar-style", "貓咪");
      assert.ok(editor.querySelector('[role="img"][aria-label="貓咪 頭像預覽"]'));
      await choose("#drawer-avatar-style", "像素 Bot");
      await click("儲存變更");
      await until(() => !document.querySelector("#avatar-editor"), "successful customization");
      assert.deepEqual(edits, [{ avatar: {
        style: "pixelbot", seed: "sample", palette: "ice", personality: "playful",
        colors: { panel: "#162c50", light: "#a7ecff", rim: "#25568c", accent: "#71b5ff" },
        variants: { eyes: "block", mouth: "smile", cheeks: "bars" },
      } }]);
      await editAvatar();
      await click("自訂細節");
      await choose("#drawer-avatar-mouth", "咧嘴笑");
      // A new mouth can displace incompatible cheek stripes, never the previously saved eyes.
      assert.equal((await element("#drawer-avatar-eyes")).textContent, "方塊");
      break;
    }
    case "bot-avatar-drawer": {
      failNextEdit = true;
      const selected = await element('nav [aria-current="page"][aria-label="Other Bot"]');
      const original = avatarColors(selected, 52);
      const drawer = await openDrawer();
      await click("Edit avatar");
      assertInline();
      const editor = await element("#avatar-editor");
      assert.deepEqual(avatarColors(editor, 96), original);
      await choose("#drawer-avatar-style", "Metheus");
      const preview = avatarColors(editor, 96);
      assert.notDeepEqual(preview, original);
      assert.deepEqual(avatarColors(drawer, 80), preview);
      assert.deepEqual(avatarColors(selected, 52), original);
      await click("Cancel");
      assert.ok(!drawer.querySelector("#avatar-editor"));
      assert.deepEqual(avatarColors(drawer, 80), original);
      assert.deepEqual(edits, []);
      await click("Edit avatar");
      await choose("#drawer-avatar-style", "Metheus");
      await click("Save changes");
      await element('#drawer-avatar-style[disabled]');
      assert.ok(drawer.querySelector('button[aria-label="Edit avatar"][disabled]'));
      await act(async () => writeResponse.resolve());
      await until(() => drawer.textContent.includes("Could not reach the Agent Daemon."), "failed avatar update");
      assert.deepEqual(avatarColors(drawer, 80), preview);
      assert.deepEqual(avatarColors(selected, 52), original);
      assert.deepEqual(edits, [{ avatar: { ...metheusAvatar, seed: otherBot.id } }]);
      await click("Try again");
      await until(() => !drawer.querySelector("#avatar-editor"), "successful avatar update");
      assert.deepEqual(edits[1], edits[0]);
      assert.deepEqual(avatarColors(drawer, 80), preview);
      assert.deepEqual(avatarColors(selected, 52), preview);
      await click("Edit avatar");
      await choose("#drawer-avatar-style", "Pixelbot");
      await click("Close drawer");
      assert.deepEqual(avatarColors(await element('h1[title="Other Bot"]'), 32), preview);
      assert.ok(!(await openDrawer()).querySelector("#avatar-editor"));
      await click("Edit avatar");
      await click("Notification Bot");
      await element('h1[title="Notification Bot"]');
      assert.ok(!document.querySelector("#scheduled-tasks"));
      await openDrawer();
      assert.ok(!document.querySelector("#avatar-editor"));
      break;
    }
    case "bot-avatar-edit": {
      failNextEdit = true;
      const selected = await element('nav [aria-current="page"][aria-label="Other Bot"]');
      const drawer = await openDrawer();
      const original = avatarColors(drawer, 80);
      const editor = await editAvatar();
      await click("Customize details");
      await choose("#drawer-avatar-cheeks", "Stripes");
      const mouth = await element("#drawer-avatar-mouth") as HTMLButtonElement;
      await act(async () => mouth.click());
      const grin = await until(() => [...document.querySelectorAll('[role="option"]')]
        .find(item => item.textContent === "Grin"), "conflicting mouth");
      assert.equal(grin.getAttribute("aria-disabled"), "true");
      await act(async () => mouth.click());
      assert.deepEqual(avatarColors(editor, 96), original);
      await click("Cancel");
      await renameBot();
      await fill("#drawer-bot-name", "Discard me");
      await nameKey("Enter", true);
      await nameKey("Escape");
      assert.ok(drawer.querySelector('h1[title="Other Bot"]'));
      assert.equal(edits.length, 0);
      const input = await renameBot();
      assert.equal(document.activeElement, input);
      await fill("#drawer-bot-name", "   ");
      await nameKey("Enter");
      await element('#drawer-bot-name[aria-invalid="true"]');
      assert.equal(edits.length, 0);
      await fill("#drawer-bot-name", "  Renamed Bot  ");
      // A second client saves a different appearance during the rename.
      bots[0] = { ...otherBot, avatar: metheusAvatar };
      const conversation = await until(() => streams.get("/bots/other/events"), "selected Conversation");
      await act(async () => conversation.onmessage({ connectionGeneration: "0", sequence: 1, payload: {
        kind: "event", id: "1", event: "bot", data: JSON.stringify(bots[0]),
      } }));
      await until(() => avatarColors(drawer, 80).includes(metheusAvatar.colors.flame), "live avatar update");
      await act(async () => { (input as HTMLInputElement).blur(); document.body.click(); });
      await until(() => edits.length === 1, "pending rename");
      await act(async () => writeResponse.resolve());
      await until(() => document.querySelector("#scheduled-tasks")?.textContent.includes("Could not reach the Agent Daemon."), "failed rename");
      assert.equal(selected.getAttribute("aria-label"), "Other Bot");
      await click("Try again");
      await element('nav [aria-current="page"][aria-label="Renamed Bot"]');
      assert.deepEqual(edits, [{ name: "Renamed Bot" }, { name: "Renamed Bot" }]);
      assert.ok(avatarColors(drawer, 80).includes(metheusAvatar.colors.flame));
      const untouched = await renameBot() as HTMLInputElement;
      bots[0] = { ...otherBot, name: "Remote name", avatar: metheusAvatar };
      await act(async () => conversation.onmessage({ connectionGeneration: "0", sequence: 2, payload: {
        kind: "event", id: "2", event: "bot", data: JSON.stringify(bots[0]),
      } }));
      await element('nav [aria-current="page"][aria-label="Remote name"]');
      await act(async () => untouched.blur());
      await element('#scheduled-tasks h1[title="Remote name"]');
      assert.equal(edits.length, 2);
      const changed = await renameBot() as HTMLInputElement;
      await fill("#drawer-bot-name", "Saved on blur");
      await act(async () => { changed.blur(); document.body.click(); });
      await element('nav [aria-current="page"][aria-label="Saved on blur"]');
      assert.ok(drawer.isConnected);
      assert.ok(drawer.querySelector('h1[title="Saved on blur"]'));
      assert.deepEqual(edits[2], { name: "Saved on blur" });
      const saving = Promise.withResolvers<void>();
      holdEdit = saving.promise;
      const pending = await renameBot() as HTMLInputElement;
      await fill("#drawer-bot-name", "Saved on close");
      await act(async () => pending.blur());
      await click("Close drawer");
      assert.ok(drawer.isConnected);
      await act(async () => saving.resolve());
      await until(() => !drawer.isConnected, "dismissal after save");
      await element('nav [aria-current="page"][aria-label="Saved on close"]');
      break;
    }
    case "bot-delete-notification": {
      const drawer = await openDrawer();
      await click("Settings", drawer as typeof document.body);
      await click("Delete Bot");
      await click("Delete Bot permanently");
      await act(async () => emit("device-notification-opened", {
        scope: { expectedOrigin: current.baseUrl, connectionGeneration: "0" },
        bot: notifiedBot.id, requestId: null, destination: "scheduled_tasks",
      }));
      await element('#scheduled-tasks h1[title="Notification Bot"]');
      await act(async () => writeResponse.resolve());
      await until(() => !document.querySelector('[role="alertdialog"]'), "deletion finished");
      assert.deepEqual(bots, [notifiedBot]);
      assert.ok(document.querySelector('#scheduled-tasks h1[title="Notification Bot"]'));
      break;
    }
    case "bot-settings": {
      const drawer = await openDrawer();
      const tabs = [...drawer.querySelectorAll<HTMLButtonElement>('[role="tab"]')];
      assert.deepEqual(tabs.map(tab => tab.textContent), ["Overview", "Library", "Settings"]);
      function checkOverview() {
        assert.equal(tabs[0]!.getAttribute("aria-selected"), "true");
        assert.ok(drawer.querySelector("#scheduled-tasks-title"));
        assert.equal(drawer.querySelector("#bot-autonomous-tasks"), null);
        assert.ok(!drawer.textContent.includes("Delete Bot"));
      }
      checkOverview();
      await act(async () => tabs[1]!.click());
      await until(() => drawer.textContent.includes("This Bot’s Library is empty."), "empty Library");
      assert.equal(tabs[1]!.getAttribute("aria-selected"), "true");
      assert.ok(drawer.querySelector('input[aria-label="Search Library"]'));
      await act(async () => tabs[2]!.click());
      assert.equal(drawer.querySelector("#scheduled-tasks-title"), null);
      const settings = drawer.querySelector('[role="tabpanel"]')!;
      assert.ok(settings.querySelector("#bot-autonomous-tasks"));
      assert.equal(settings.lastElementChild?.textContent.trim(), "Delete Bot");
      await act(async () => tabs[0]!.click());
      checkOverview();
      await act(async () => tabs[2]!.click());
      const toggle = await element("#bot-autonomous-tasks") as HTMLButtonElement;
      assert.equal(toggle.getAttribute("aria-checked"), "false");
      await act(async () => toggle.click());
      await until(() => toggle.getAttribute("aria-checked") === "true", "saved task allowance");
      assert.deepEqual(edits, [{ allowAutonomousTaskCreation: true }]);
      await click("Delete Bot");
      await element('[role="alertdialog"]');
      await click("Cancel");
      assert.equal(bots.length, 2);
      assert.ok(document.querySelector("#bot-autonomous-tasks"));
      await click("Delete Bot");
      await click("Delete Bot permanently");
      await until(() => !document.querySelector("#scheduled-tasks"), "closed deleted Bot drawer");
      assert.deepEqual(bots, [notifiedBot]);
      break;
    }
    case "bot-avatar-retry": {
      async function selectBrand() {
        await choose("#avatar-style", "Metheus");
        await element('[aria-label="Metheus avatar preview"]');
      }
      await click("New Bot");
      await selectBrand();
      await click("Roll again");
      assert.ok(!document.querySelector('[aria-label="Metheus avatar preview"]'));
      await selectBrand();
      await click("Cancel");
      assert.equal(creations.length, 0);
      await click("New Bot");
      await element("#avatar-style");
      assert.ok(!document.querySelector('[aria-label="Metheus avatar preview"]'));
      await selectBrand();
      const dialog = await element('[role="dialog"]');
      const preview = avatarColors(dialog, 96);
      await fill("#bot-name", "First Bot");
      await click("Create Bot");
      await until(() => dialog.textContent.includes("Could not reach the Agent Daemon."), "failed Bot creation");
      assert.deepEqual(avatarColors(dialog, 96), preview);
      assert.ok(creations[0]?.avatar?.seed);
      assert.deepEqual(creations[0].avatar, { ...metheusAvatar, seed: creations[0].avatar.seed });
      await click("Create Bot");
      await checkCreatedBot();
      assert.deepEqual(creations[1], creations[0]);
      assert.deepEqual(avatarColors(await element('h1[title="First Bot"]'), 32), preview);
      break;
    }
    case "bot-old-peer": {
      await click("New Bot");
      await fill("#bot-name", "First Bot");
      const dialog = await element('[role="dialog"]');
      assert.ok(!dialog.querySelector("#avatar-style, [data-part]"));
      assert.match(dialog.textContent, /Update the Agent Daemon/);
      await click("Create Bot");
      await checkCreatedBot();
      assert.deepEqual(creations, [{ name: "First Bot" }]);
      const drawer = await openDrawer();
      await click("Edit avatar");
      assert.match(drawer.textContent, /Update the Agent Daemon/);
      assert.ok(drawer.querySelector('#avatar-editor button[aria-haspopup="dialog"]'));
      assert.ok(!drawer.querySelector("#drawer-avatar-style"));
      assert.ok(!drawer.textContent.includes("Save changes"));
      await click("Cancel");
      assert.deepEqual(edits, []);
      const input = await renameBot() as HTMLInputElement;
      await fill("#drawer-bot-name", "Name only");
      await act(async () => input.blur());
      await element('nav [aria-current="page"][aria-label="Name only"]');
      assert.deepEqual(edits, [{ name: "Name only" }]);
      break;
    }
    case "bot-double-submit": {
      await chooseMenuItem(await addMenu(), "New Bot");
      const dialog = await element('[role="dialog"]');
      const preview = avatarColors(dialog, 96);
      await fill("#bot-name", "First Bot");
      await submitTwice("#bot-name");
      assert.equal(creations.length, 1, "number of POST /bots requests");
      assert.deepEqual(avatarColors(dialog, 96), preview);
      const draft = creations[0]?.avatar;
      assert.ok(draft?.seed);
      assert.notEqual(draft.seed, "created");
      assert.deepEqual(Object.keys(draft).sort(), ["colors", "palette", "personality", "seed", "style", "variants"]);
      assert.ok(dialog.querySelector('#avatar-style[disabled]'));
      await act(async () => writeResponse.resolve());
      await checkCreatedBot();
      assert.deepEqual(avatarColors(await element('h1[title="First Bot"]'), 32), preview);
      break;
    }
    case "save": {
      await click("Remote");
      await fill("#daemon-address", remoteUrl);
      await fill("#pairing-code", "fixture-code");
      await click("Pair Agent Daemon");
      await element("#builtin-model");
      assert.equal(step(), providerTitle);
      assertInline();
      await fill("#builtin-model", "fixture-model");
      await fill("#builtin-key", "fixture-key");
      await click("Save daemon Settings");
      await chooseMenuItem(await addMenu(), "New Bot");
      await fill("#bot-name", "First Bot");
      await click("Create Bot");
      await checkCreatedBot();
      assert.equal(step(), undefined);
      assert.deepEqual(saved, [{ provider: "openai", model: "fixture-model", apiKey: "fixture-key" }]);
      break;
    }
    case "retry":
    case "error-disconnect":
    case "loading-disconnect": {
      await until(() => text().includes("Loading daemon Settings…"), "settings loading state");
      assert.equal(step(), providerTitle);
      assert.match(text(), /Step 2 of 2/);
      assert.equal(root.querySelector("form, nav"), null);
      if (scenario === "loading-disconnect") {
        await confirmDisconnect();
        break;
      }
      await act(async () => initialSettings.resolve());
      await until(() => text().includes("Could not reach the Agent Daemon."), "settings error state");
      assert.equal(step(), providerTitle);
      assert.equal(root.querySelector("form, nav"), null);
      if (scenario === "error-disconnect") await confirmDisconnect();
      else {
        settingsFailed = false;
        await click("Try again");
        await element("#builtin-model");
      }
      break;
    }
    case "local-custom":
    case "remote-custom": {
      await element('[role="tab"][aria-selected="true"]');
      assert.equal(root.querySelector('[role="tab"][aria-selected="true"]')?.textContent, "OpenAI");
      assertInline();
      await click("Anthropic");
      await element("#builtin-model");
      assert.equal(root.querySelector('[role="tab"][aria-selected="true"]')?.textContent, "Anthropic");
      assertInline();
      await click("Custom provider");
      assert.equal(root.querySelector("#builtin-model"), null);
      assertInline();
      const baseUrl = "http://127.0.0.1:4321/v1";
      const help = (await element("#custom-base-url-help")).textContent;
      assert.ok(help?.includes(local ? "refer to this computer" : "refer to the computer running the remote Agent Daemon"));
      await fill("#custom-name", "Custom fixture");
      await fill("#custom-base-url", baseUrl);
      const modelInput = await element("#custom-model:not([disabled])");
      assert.deepEqual(discoveries, [{ baseUrl, authentication: "none" }]);
      const toggle = modelInput.closest('[data-slot="input-group"]')?.querySelector("button");
      assert.ok(toggle);
      await act(async () => toggle.click());
      const model = await element('[role="option"]');
      assert.equal(model.textContent, "discovered-model");
      assertInline();
      await act(async () => (model as HTMLButtonElement).click());
      await click("Save Provider Configuration");
      await checkNewBotGuard(false);
      assert.equal(step(), undefined);
      assert.deepEqual(saved, [{ baseUrl, authentication: "none", name: "Custom fixture", model: "discovered-model" }]);
      break;
    }
    case "read-only": {
      const operatorNotice = "Ask the Agent Daemon operator to set up a Provider Configuration.";
      await until(() => text().includes(operatorNotice), "read-only operator notice");
      assert.equal(root.querySelector('[role="tablist"], form'), null);
      const reads = settingsReads;
      await click("Re-check");
      await until(() => settingsReads > reads, "fresh settings request");
      assert.equal(step(), providerTitle);
      await click("Continue");
      await checkNewBotGuard(true);
      await until(() => text().includes(operatorNotice), "read-only workspace guard");
      assert.equal(step(), undefined);
      break;
    }
    case "skip": {
      await element("#builtin-model");
      await act(async () => emit("device-notification-opened", { scope: { expectedOrigin: current.baseUrl, connectionGeneration: "0" }, bot: notifiedBot.id, requestId: "request", destination: "conversation" }));
      assert.equal(root.querySelector("nav"), null);
      await click("Skip for now");
      await checkNewBotGuard(true);
      const selected = await element('nav [aria-current="page"]');
      assert.equal(selected.textContent, notifiedBot.name);
      assert.equal(step(), undefined);
      await act(async () => {
        current = { ...current, connectionGeneration: "1" };
        await emit("connection-changed", current);
      });
      await element("#builtin-model");
      // The old notification targets the other Bot while the replacement is in Step 2.
      const obsolete = { scope: { expectedOrigin: current.baseUrl, connectionGeneration: "0" }, bot: otherBot.id, requestId: "old", destination: "conversation" };
      await act(async () => emit("device-notification-opened", obsolete));
      await click("Skip for now");
      await checkNewBotGuard(true);
      assert.equal((await element('nav [aria-current="page"]')).textContent, notifiedBot.name);
      await act(async () => emit("device-notification-opened", obsolete));
      assert.equal((await element('nav [aria-current="page"]')).textContent, notifiedBot.name);
      return savedStorage();
    }
    case "relaunch":
      await element("#builtin-model");
      assert.equal(step(), providerTitle);
      break;
    case "auto-skip":
      await checkNewBotGuard(false);
      assert.equal(step(), undefined);
      assert.equal(settingsReads, 1);
      break;
    case "provider-removal-request":
    case "provider-removal-poll":
    case "provider-removal-event": {
      const message = 'textarea[aria-label="Message"]';
      await element(`${message}:not([disabled])`);
      await fill(message, "Unsent plan");
      const draft = await element(message) as HTMLTextAreaElement;
      settings = emptySettings;
      if (scenario === "provider-removal-request") await click("Send message");
      if (scenario === "provider-removal-poll") {
        assert.ok(pollSettings, "the focused workspace schedules a 30s settings refetch");
        await act(async () => pollSettings!());
      }
      if (scenario === "provider-removal-event") {
        const conversationStream = streams.get(`/bots/${otherBot.id}/events`);
        assert.ok(conversationStream);
        await act(async () => conversationStream.onmessage({ connectionGeneration: "0", sequence: 1, payload: {
          kind: "event", id: "1", event: "item", data: JSON.stringify({ kind: "message", position: "1", settled: false,
            message: { id: 1, role: "user", text: "Queued" }, work: { messageId: 1, status: "queued", reason: "provider_unconfigured" },
          }),
        } }));
      }
      await element(`${message}[disabled]`);
      assert.equal(step(), undefined);
      assert.equal(root.querySelector(message), draft);
      assert.equal(draft.value, "Unsent plan");
      assert.match(text(), /Set up a Provider Configuration before sending messages/);
      break;
    }
    case "provider-refetch-error": {
      const message = 'textarea[aria-label="Message"]';
      await element("#builtin-model");
      await click("Skip for now");
      await checkNewBotGuard(true);
      await element(`${message}[disabled]`);
      // Observe the refetch's final error through the shared query in Providers settings.
      const { openSettings } = await import("../../src/lib/appUiStore.ts");
      await act(async () => openSettings("providers", null));
      await element("#settings-providers");
      settingsFailed = true;
      const now = Date.now;
      const stale = now() + 6000;
      Date.now = () => stale;
      try { await act(async () => browser.dispatchEvent(new browser.Event("visibilitychange"))); }
      finally { Date.now = now; }
      await until(() => document.querySelector('[role="dialog"]')?.textContent?.includes("Could not reach the Agent Daemon."), "failed background settings refetch");
      await click("Close Settings");
      await checkNewBotGuard(true);
      assert.equal(root.querySelector(`${message}[disabled]`) !== null, true, "the composer must remain blocked");
      assert.match(text(), /Set up a Provider Configuration before sending messages/);
      break;
    }
    case "login-autostart-retry": {
      const create = await element(addButton);
      const warning = "Could not update whether the local Agent Daemon starts when you sign in.";
      assert.ok(text().includes(warning));
      await click("Try again");
      assert.ok(text().includes(warning), "a failed retry must leave the warning available");
      await click("Try again");
      await until(() => !text().includes(warning), "the successful retry clears the warning");
      assert.equal(loginRetries, 2);
      assert.equal(root.querySelector(addButton), create, "the retry keeps the current workspace mounted");
      break;
    }
    default: throw new Error(`Unknown onboarding scenario ${scenario}`);
  }
}

type JsonResponseBody = Extract<JsonResponse["outcome"], { kind: "json" }>["body"];

self.onmessage = async ({ data }) => {
  try {
    postMessage({ storage: await run(data) });
  } catch (error) {
    const errors = error instanceof AggregateError ? error.errors : [error];
    postMessage({ error: errors.map(cause => cause instanceof Error ? cause.stack : String(cause)).join("\n") });
  }
};
