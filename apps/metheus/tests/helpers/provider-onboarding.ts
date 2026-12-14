import assert from "node:assert/strict";
import type { Channel } from "@tauri-apps/api/core";
import { emit } from "@tauri-apps/api/event";
import { mockIPC, mockWindows } from "@tauri-apps/api/mocks";
import { Window, type HTMLButtonElement, type HTMLInputElement, type HTMLTextAreaElement } from "happy-dom";
import { act } from "react";
import type { AgentBot, AgentSettings, ConversationSnapshot, ProviderConfiguration } from "../../src/lib/agentDaemon.ts";
import type { CredentialRequest } from "../../src/lib/credentialRequests.ts";
import type { BootstrapState, CancellationHandle, ConnectionScope, DaemonHealthObservation, JsonRequest, JsonResponse, StreamFrame } from "../../src/lib/generated/bindings.ts";
import { avatarColors, metheusAvatar } from "./bot-avatar.ts";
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

async function run({ scenario, storage = [] }: { scenario: string; storage?: [string, string][] }) {
  const browser = new Window({ url: "http://127.0.0.1:7322" });
  // Use Motion's JS fallback. Happy DOM rejects animations cancelled on dialog dismissal.
  Reflect.deleteProperty(browser.Element.prototype, "animate");
  const root = browser.document.createElement("div");
  root.id = "root";
  browser.document.body.append(root);
  for (const [key, value] of storage) browser.localStorage.setItem(key, value);
  Object.assign(globalThis, {
    window: browser, document: browser.document, localStorage: browser.localStorage,
    HTMLElement: browser.HTMLElement, SVGElement: browser.SVGElement, Element: browser.Element, Node: browser.Node, NodeFilter: browser.NodeFilter,
    requestAnimationFrame: browser.requestAnimationFrame.bind(browser),
    cancelAnimationFrame: browser.cancelAnimationFrame.bind(browser),
    ResizeObserver: browser.ResizeObserver, MutationObserver: browser.MutationObserver,
    IntersectionObserver: browser.IntersectionObserver, matchMedia: browser.matchMedia.bind(browser),
    getComputedStyle: browser.getComputedStyle.bind(browser),
    IS_REACT_ACT_ENVIRONMENT: true,
  });
  const paired = scenario !== "save";
  const loginAutostartRetry = scenario === "login-autostart-retry";
  const local = scenario === "local-custom";
  const protocolVersion = scenario === "bot-old-peer" ? 13 : 14;
  let current: BootstrapState = {
    appVersion: "0.1.0",
    paired, baseUrl: paired ? (local ? localUrl : remoteUrl) : null, connectionGeneration: "0", revokedOrigin: null,
    localDaemon: { baseUrl: localUrl, mode: "manual", managed: false, paired: local },
    preferredLanguages: ["en"], macos: false, protocol: { version: 14, minDaemonVersion: 13 },
    problem: loginAutostartRetry ? { code: "shell_local_login_autostart_failed", message: "Native login error" } : null,
  };
  const providerRemoval = scenario.startsWith("provider-removal-");
  const avatars = scenario === "bot-avatars";
  if (avatars) browser.happyDOM.settings.device.prefersReducedMotion = "reduce";
  let settings = scenario === "auto-skip" ? { ...savedSettings, active: { ...savedSettings.active!, source: "environment" as const } }
    : providerRemoval || loginAutostartRetry || scenario.startsWith("bot-") ? savedSettings : { ...emptySettings, writable: scenario !== "read-only" };
  const initialSettings = Promise.withResolvers<void>();
  let settingsReads = 0;
  let settingsFailed = scenario === "retry" || scenario === "error-disconnect";
  const saved: unknown[] = [];
  const writeResponse = Promise.withResolvers<void>();
  const creations: Pick<AgentBot, "name" | "avatar">[] = [];
  const discoveries: unknown[] = [];
  const bots = scenario === "skip" || avatars ? [otherBot, notifiedBot] : (providerRemoval || scenario === "provider-refetch-error") ? [otherBot] : [];
  const request = {
    id: "capture", bot: notifiedBot.id, status: "pending", kind: "custom", persistence: "vault",
    label: "Reports token", reason: "For reports", allowedHosts: [], fields: [],
  } satisfies CredentialRequest;
  const streams = new Map<string, Channel<StreamFrame>>();
  let pollSettings: (() => void) | undefined;
  if (scenario === "provider-removal-poll") {
    const { timeoutManager } = await import("@tanstack/react-query");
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
        if (path === "/bots") return reply(bots);
        if (path.endsWith("/credential-requests") || path.endsWith("/credential-requests?status=pending")) return reply([]);
        const bot = bots.find(({ id }) => path === `/bots/${id}`);
        if (bot) return reply({
          bot, cursor: "0", hasEarlier: false, items: avatars && bot.id === request.bot ? [
            { kind: "credential_request", position: "1", settled: false, credentialRequest: request },
          ] : [], unsettled: [], work: [], provisional: [],
          activityStatus: null, nativeDesktopConsentPending: false,
        } satisfies ConversationSnapshot);
        throw new Error(`Unexpected daemon request ${method} ${path}`);
      }
      case "stream_daemon_events": {
        const { connectionGeneration } = args.handle as CancellationHandle;
        assert.equal(connectionGeneration, current.connectionGeneration);
        streams.set((args.request as { path: string }).path, args.frames as Channel<StreamFrame>);
        (args.frames as Channel<StreamFrame>).onmessage({ connectionGeneration, sequence: 0, payload: { kind: "connected" } });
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
  async function click(label: string, container = browser.document.body) {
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
  const newBot = 'button[aria-label="New Bot"]';
  const providerTitle = "Set up a Provider Configuration";
  const step = () => root.querySelector("#onboarding-title")?.textContent;
  const text = () => root.textContent ?? "";
  const assertInline = () => assert.equal(document.querySelector('[role="dialog"], [role="alertdialog"]'), null);
  const confirmDisconnect = async () => {
    await click("Disconnect");
    await click("Disconnect", await element('[role="alertdialog"]') as typeof document.body);
    await until(() => step() === "Connect to an Agent Daemon", "Step 1 after disconnect");
  };

  async function checkCreatedBot() {
    const selected = await element('nav [aria-current="page"][aria-label="First Bot"]');
    assert.equal(selected.textContent, "First Bot");
    assert.deepEqual(avatarColors(selected, 24), avatarColors(await element('header:has(h1[title="First Bot"])'), 32));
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
      await element(`${newBot}:not([disabled])`);
      break;
    }
    case "bot-avatars": {
      const selected = await element('nav [aria-current="page"][aria-label="Other Bot"]');
      const other = await element('nav button[aria-label="Notification Bot"]:not([aria-current])');
      const colors = avatarColors(selected, 24);
      const otherColors = avatarColors(other, 24);
      const conversation = await until(() => streams.get("/bots/other/events"), "selected Conversation");
      const moving = "[data-part][transform]";
      const face = selected.querySelector("svg")!;
      assert.ok(selected.querySelector(moving));
      assert.equal(other.querySelector(moving), null);
      assert.notEqual(face.innerHTML, other.querySelector("svg")!.innerHTML);
      await act(async () => conversation.onmessage({ connectionGeneration: "0", sequence: 1, payload: {
        kind: "event", id: "1", event: "bot", data: JSON.stringify({ ...otherBot, name: "Renamed Bot" }),
      } }));
      const header = await element('header:has(h1[title="Renamed Bot"])');
      assert.deepEqual(avatarColors(header, 32), colors);
      const renamed = await element('nav [aria-current="page"][aria-label="Renamed Bot"]');
      assert.equal(renamed.querySelector("svg"), face);
      const stillPose = (surface: typeof header) => [...surface.querySelectorAll(moving)].map(part => part.getAttribute("transform"));
      const idle = stillPose(header);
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
      const working = stillPose(header);
      assert.notDeepEqual(working, idle);
      assert.deepEqual(stillPose(renamed), working);
      await act(async () => conversation.onmessage({ connectionGeneration: "0", sequence: 3, payload: {
        kind: "event", id: null, event: "native_desktop_consent", data: JSON.stringify(true),
      } }));
      const attention = stillPose(header);
      assert.notDeepEqual(attention, working);
      assert.deepEqual(stillPose(renamed), attention);
      assert.ok(!text().includes("Working…"));

      const sync = await until(() => streams.get("/conversations/events"), "workspace sync");
      await act(async () => sync.onmessage({ connectionGeneration: "0", sequence: 1, payload: {
        kind: "event", id: null, event: "caught_up", data: "",
      } }));
      await act(async () => sync.onmessage({ connectionGeneration: "0", sequence: 2, payload: {
        kind: "event", id: null, event: "credential_request", data: JSON.stringify(request),
      } }));
      const label = "Notification Bot · Credential requested";
      const alert = await element(`nav button[aria-label="${label}"]`);
      assert.equal(alert.querySelectorAll("svg").length, 1);
      assert.equal(alert.querySelector("[data-part]"), null);
      assert.equal(streams.has("/bots/notified/events"), false);
      await click(label);
      await element('nav [aria-current="page"][aria-label="Notification Bot · Credential requested"]');
      assert.deepEqual(avatarColors(header, 32), otherColors);
      await until(() => browser.document.activeElement?.id === "credential-request-capture", "focused credential request");
      assert.equal(renamed.querySelector(moving), null);
      assert.ok(header.querySelector(moving));
      break;
    }
    case "bot-avatar-retry": {
      async function selectBrand() {
        const trigger = await element("#avatar-style") as HTMLButtonElement;
        await act(async () => trigger.click());
        const brand = await until(() => [...document.querySelectorAll<HTMLButtonElement>('[role="option"]')]
          .find(option => option.textContent === "Metheus"), "Metheus avatar option");
        await act(async () => brand.click());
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
      assert.deepEqual(avatarColors(await element('header:has(h1[title="First Bot"])'), 32), preview);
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
      break;
    }
    case "bot-double-submit": {
      const create = await element(`${newBot}:not([disabled])`) as HTMLButtonElement;
      await act(async () => create.click());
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
      assert.deepEqual(avatarColors(await element('header:has(h1[title="First Bot"])'), 32), preview);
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
      const create = await element(`${newBot}:not([disabled])`);
      await act(async () => (create as HTMLButtonElement).click());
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
      await element(`${newBot}:not([disabled])`);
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
      await element(`${newBot}[disabled]`);
      await until(() => text().includes(operatorNotice), "read-only workspace guard");
      assert.equal(step(), undefined);
      break;
    }
    case "skip": {
      await element("#builtin-model");
      await act(async () => emit("device-notification-opened", { scope: { expectedOrigin: current.baseUrl, connectionGeneration: "0" }, bot: notifiedBot.id, requestId: "request", destination: "conversation" }));
      assert.equal(root.querySelector("nav"), null);
      await click("Skip for now");
      await element(`${newBot}[disabled]`);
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
      await element(`${newBot}[disabled]`);
      assert.equal((await element('nav [aria-current="page"]')).textContent, notifiedBot.name);
      await act(async () => emit("device-notification-opened", obsolete));
      assert.equal((await element('nav [aria-current="page"]')).textContent, notifiedBot.name);
      return Array.from({ length: browser.localStorage.length }, (_, index) => {
        const key = browser.localStorage.key(index)!;
        return [key, browser.localStorage.getItem(key)!] as [string, string];
      });
    }
    case "relaunch":
      await element("#builtin-model");
      assert.equal(step(), providerTitle);
      break;
    case "auto-skip":
      await element(`${newBot}:not([disabled])`);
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
      await element(`${newBot}[disabled]`);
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
      assert.equal(root.querySelector(`${newBot}[disabled]`) !== null, true, "Bot creation must remain blocked");
      assert.equal(root.querySelector(`${message}[disabled]`) !== null, true, "the composer must remain blocked");
      assert.match(text(), /Set up a Provider Configuration before sending messages/);
      break;
    }
    case "login-autostart-retry": {
      const create = await element(`${newBot}:not([disabled])`);
      const warning = "Could not update whether the local Agent Daemon starts when you sign in.";
      assert.ok(text().includes(warning));
      await click("Try again");
      assert.ok(text().includes(warning), "a failed retry must leave the warning available");
      await click("Try again");
      await until(() => !text().includes(warning), "the successful retry clears the warning");
      assert.equal(loginRetries, 2);
      assert.equal(root.querySelector(newBot), create, "the retry keeps the current workspace mounted");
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
