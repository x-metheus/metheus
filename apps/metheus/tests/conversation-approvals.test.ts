import { expect, test } from "bun:test";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import { ApprovalPrompt, ConversationApproval, ToolActivity } from "../src/components/AgentConversation.tsx";
import type { BotApproval, ConversationItem } from "../src/lib/agentDaemon.ts";
import { applyConversationFrame, createConversationFeed, loadEarlierTimelinePage, reconcileConversationSnapshot, selectConversationTimeline } from "../src/lib/conversationSession.ts";
import outcomeUnknown from "../src/lib/i18n/outcomeUnknown.json";
import { DisplayLanguageProvider } from "../src/lib/i18n/displayLanguage.tsx";
import { TimelineCache } from "../src/lib/timelineCache.ts";
import { memoryTimelineCacheStore } from "./helpers/memoryTimelineCache.ts";

test("an older pending approval stays visible without being cached and reflects another client's decision", async () => {
  const feed = createConversationFeed();
  const pending = {
    id: "approval-fixture", bot: "bot-fixture", botName: "Proofreader",
    tool: "edit", target: "Agent Daemon host", operation: "/workspace/draft.txt",
    status: "pending" as const, reason: "An Always ask rule matches.",
  };
  const item = { kind: "approval", position: "8", settled: false, approval: pending } as const;
  const bot = { id: pending.bot, name: pending.botName, duties: null, allowAutonomousTaskCreation: true };
  const latest: ConversationItem = {
    kind: "message", position: "41", settled: true,
    message: { id: 41, role: "assistant", text: "The draft is ready for review." },
  };
  const key = { daemon: "https://daemon.example", bot: bot.id };
  const cache = new TimelineCache(memoryTimelineCacheStore(), () => 6).forBot(key);
  const cachedItems = async () => (await cache.readBefore("42", 30))?.items;
  reconcileConversationSnapshot(feed, {
    bot, cursor: "10", items: [latest], unsettled: [item], hasEarlier: true, work: [], provisional: [],
    activityStatus: null, nativeDesktopConsentPending: false,
  }, cache);
  const message = { kind: "message", message: latest.message } as const;
  expect(selectConversationTimeline(feed)).toEqual([message]);
  expect(selectConversationTimeline(feed, "pending")).toEqual([{ kind: "approval", approval: pending }]);
  expect(await cachedItems()).toEqual([latest]);

  await loadEarlierTimelinePage(feed, async before => {
    expect(before).toBe("41");
    return { items: [item], hasEarlier: false };
  }, cache);
  expect(selectConversationTimeline(feed)).toEqual([{ kind: "approval", approval: pending }, message]);
  expect(selectConversationTimeline(feed, "pending")).toEqual([]);
  expect(await cachedItems()).toEqual([latest]);
  expect(await cache.readBefore("41", 30)).toBeUndefined();

  const resolved = { ...pending, status: "allowed" as const, reason: "Approved in Chat. An Always ask rule matches." };
  applyConversationFrame(feed, { id: "15", event: "item", data: { ...item, settled: true, approval: resolved } });
  expect(selectConversationTimeline(feed)).toEqual([{ kind: "approval", approval: resolved }, message]);
  expect(feed.cursor).toBe("15");
});

test("credential approval renders metadata as text and retains it when the decision arrives", () => {
  const feed = createConversationFeed();
  const pending: BotApproval = {
    id: "vault-use", bot: "bot-fixture", botName: "Proofreader",
    tool: "http_request", target: "https://api.example.com:8443", operation: "POST",
    status: "pending", reason: "A Vault Credential requires approval for this request.",
    credentialDetail: {
      credentialLabels: ["<Demo token>", "Demo login"],
      fieldNames: ["password", "token"],
      method: "POST", targetHost: "api.example.com:8443", plaintextCommandAccess: false,
    },
  };
  const item = { kind: "approval", position: "8", settled: false, approval: pending } as const;
  applyConversationFrame(feed, { id: "10", event: "item", data: item });
  const markup = renderToStaticMarkup(createElement(DisplayLanguageProvider, {
    preferredLanguages: ["en"], children: createElement(ConversationApproval, {
      approval: feed.approvals.get(pending.id)!, disabled: false, respond: async () => true,
    }),
  }));
  expect(markup).toContain("POST");
  expect(markup).toContain("https://api.example.com:8443");
  expect(markup).toContain("&lt;Demo token&gt;, Demo login");
  expect(markup).toContain("password, token");
  expect(markup).toContain("Approve once");
  expect(markup).toContain("A Vault Credential requires approval for this request.");
  expect(markup).not.toContain("<Demo token>");
  expect(markup).not.toContain("will read plaintext");

  const coded = { ...pending, reason: { code: "approval_credential_required" as const, message: "English operator diagnostic" } };
  const localized = renderToStaticMarkup(createElement(DisplayLanguageProvider, {
    preferredLanguages: ["ja"], children: createElement(ApprovalPrompt, {
      approval: coded, disabled: false, respond: async () => true,
    }),
  }));
  expect(localized).toContain("このリクエストで保存済み認証情報を使うには承認が必要です。");
  expect(localized).not.toContain("English operator diagnostic");

  const stale = { ...pending, status: "stale" as const };
  applyConversationFrame(feed, { id: "15", event: "item", data: { ...item, settled: true, approval: stale } });
  expect([...feed.approvals.values()]).toEqual([stale]);
});

test.each(["en", "zh-Hans", "zh-Hant", "ja"] as const)("warns before approving an unknown outcome in %s", locale => {
  const approval = {
    id: "repeat-write", bot: "bot-fixture", botName: "Proofreader", target: "Agent Daemon host",
    tool: "write", operation: "/workspace/draft.txt", status: "pending" as const,
    reason: "Confirm this operation.", outcomeUnknown: true,
  };
  const render = (outcomeUnknown: boolean) => {
    const event = { ...approval, outcomeUnknown };
    return renderToStaticMarkup(createElement(DisplayLanguageProvider, {
      preferredLanguages: [locale], children: createElement(ApprovalPrompt, {
        approval: event, disabled: false, respond: async () => true,
      }),
    }));
  };
  expect(render(true)).toContain(outcomeUnknown[locale]);
  expect(render(false)).not.toContain(outcomeUnknown[locale]);
});

test.each([
  { status: "allowed", label: "Allowed", code: "approval_approved_in_chat", resolutionText: "Approved in Conversation." },
  { status: "denied", label: "Denied", code: "approval_denied_in_chat", resolutionText: "Denied in Conversation." },
  { status: "stale", label: "Approval expired", code: "approval_stale", resolutionText: "This approval is no longer pending." },
] as const)("$status approvals collapse and disclose audit details with and without credential metadata", async ({ status, label, code, resolutionText }) => {
  const legacyReason = "Archived approval reason <legacy>.";
  const legacy: BotApproval = {
    id: "legacy", bot: "bot-fixture", botName: "Proofreader", status,
    tool: "edit", operation: "/workspace/draft.txt", target: "Agent Daemon host", reason: legacyReason,
  };
  const plaintext = status === "denied";
  const current: BotApproval = {
    ...legacy, id: "current",
    tool: plaintext ? "shell" : "http_request",
    operation: plaintext ? "/workspace/publish.sh" : "POST",
    target: plaintext ? "Agent Daemon host (buildbox)" : "https://api.example.com:8443",
    reason: { code: plaintext ? "approval_plaintext_credential_access" : "approval_credential_required", message: "Operator reason diagnostic" },
    resolution: { code, message: "Operator resolution diagnostic" },
    credentialDetail: {
      credentialLabels: ["<Demo token>", "Demo login"], fieldNames: ["token", "password"],
      plaintextCommandAccess: plaintext,
      ...(plaintext ? {} : { method: "POST", targetHost: "api.example.com:8443" }),
    },
  };
  const decisions: string[] = [];
  const view = createElement(DisplayLanguageProvider, {
    preferredLanguages: ["en"], children: [legacy, current].map(approval => createElement(ConversationApproval, {
      key: approval.id, approval, disabled: true, respond: async id => { decisions.push(id); return true; },
    })),
  });
  const rendered = document.createElement("div");
  const globals = { window: document.defaultView, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.fromEntries(Object.keys(globals).map(key => [key, Reflect.get(globalThis, key)]));
  Object.assign(globalThis, globals);
  document.body.append(rendered);
  const root = createRoot(rendered);
  try {
    await act(async () => root.render(view));
    const triggers = rendered.querySelectorAll<HTMLButtonElement>("button[aria-expanded]");
    expect(triggers).toHaveLength(2);
    const legacyTrigger = triggers[0]!;
    const currentTrigger = triggers[1]!;
    for (const trigger of triggers) {
      expect(trigger.getAttribute("aria-expanded")).toBe("false");
      expect(trigger.textContent).toContain(label);
      expect(trigger.textContent).toContain("Approval details");
      expect(trigger.disabled).toBe(false);
    }
    expect(legacyTrigger.textContent).toContain("edit · Agent Daemon host · /workspace/draft.txt");
    expect(currentTrigger.textContent).toContain(`${current.tool} · ${current.target} · ${current.operation}`);
    expect(legacyTrigger.textContent).not.toContain("Plaintext credential access");
    expect(currentTrigger.textContent?.includes("Plaintext credential access")).toBe(plaintext);
    expect(rendered.textContent).not.toContain("<Demo token>");
    expect(rendered.textContent).not.toContain(legacyReason);
    expect(rendered.textContent).not.toContain(resolutionText);
    expect(rendered.textContent).not.toContain("will read plaintext credentials");
    expect(rendered.textContent).not.toContain("Approve once");
    expect(rendered.querySelector("[data-slot='trace']")).toBeNull();

    await act(async () => currentTrigger.click());
    const currentPanel = document.getElementById(currentTrigger.getAttribute("aria-controls")!);
    expect(currentTrigger.getAttribute("aria-expanded")).toBe("true");
    expect(currentPanel?.textContent).toContain(`Target: ${current.target}`);
    expect(currentPanel?.textContent).toContain(resolutionText);
    expect(currentPanel?.innerHTML).toContain("&lt;Demo token&gt;");
    expect(currentPanel?.textContent).not.toContain("Operator");
    if (plaintext) {
      expect(currentPanel?.textContent).toContain(current.operation);
      expect(currentPanel?.textContent).toContain('METHEUS_CREDENTIAL_FILE_1: "<Demo token>" / "token"');
      expect(currentPanel?.textContent).toContain('METHEUS_CREDENTIAL_FILE_2: "Demo login" / "password"');
      expect(currentPanel?.textContent).toContain("The command process will read plaintext credentials and may copy or return them to the Bot.");
    } else {
      expect(currentPanel?.textContent).toContain("POST api.example.com:8443");
      expect(currentPanel?.textContent).toContain("Credentials: <Demo token>, Demo login");
      expect(currentPanel?.textContent).toContain("Fields: token, password");
      expect(currentPanel?.textContent).toContain("A Vault Credential requires approval for this request.");
      expect(currentPanel?.textContent).not.toContain("METHEUS_CREDENTIAL_FILE_");
    }

    await act(async () => legacyTrigger.click());
    const legacyPanel = document.getElementById(legacyTrigger.getAttribute("aria-controls")!);
    expect(legacyPanel?.textContent).toContain(legacy.operation);
    expect(legacyPanel?.textContent).toContain(legacyReason);
    expect(legacyPanel?.innerHTML).toContain("&lt;legacy&gt;");
    expect(legacyPanel?.textContent).not.toContain("Credentials:");
    await act(async () => currentTrigger.click());
    expect(currentTrigger.getAttribute("aria-expanded")).toBe("false");
    expect(legacyTrigger.getAttribute("aria-expanded")).toBe("true");
    expect(decisions).toEqual([]);
  } finally {
    await act(async () => root.unmount());
    rendered.remove();
    Object.assign(globalThis, previous);
  }
});

test("Precheck activity uses the Display Language and quotes external tool detail", async () => {
  const view = createElement(DisplayLanguageProvider, {
    preferredLanguages: ["ja"], children: [
      createElement(ToolActivity, {
        key: "precheck",
        tool: { id: "precheck", name: "Release feed", kind: "precheck", status: "failed",
          problem: { code: "precheck_timed_out", message: "English Precheck diagnostic" } },
        disabled: false, retry: async () => {},
      }),
      createElement(ToolActivity, {
        key: "mcp",
        tool: { id: "mcp", name: "Inventory", status: "failed",
          problem: { code: "tool_mcp_failed", message: "English MCP diagnostic", output: "External detail [redacted]" } },
        disabled: false, retry: async () => {},
      }),
      createElement(ToolActivity, {
        key: "legacy",
        tool: { id: "legacy", name: "Read", status: "failed", reason: "Saved failure reason" },
        disabled: false, retry: async () => {},
      }),
    ],
  });
  const rendered = document.createElement("div");
  const globals = { window: document.defaultView, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.fromEntries(Object.keys(globals).map(key => [key, Reflect.get(globalThis, key)]));
  Object.assign(globalThis, globals);
  document.body.append(rendered);
  const root = createRoot(rendered);
  try {
    await act(async () => root.render(view));
    expect(rendered.textContent).toContain("「Release feed」の事前チェック");
    expect(rendered.textContent).toContain("事前チェックが入力の読み取り中にタイムアウトしました。");
    expect(rendered.textContent).toContain("MCP サーバーがツールの呼び出しを完了できませんでした。");
    expect(rendered.textContent).toContain("Saved failure reason");
    expect(rendered.textContent).not.toContain("English");
    expect(rendered.textContent).not.toContain("External detail [redacted]");
    const details = rendered.querySelector<HTMLButtonElement>("button[aria-expanded]")!;
    expect(details.textContent).toBe("詳細");
    await act(async () => details.click());
    expect(rendered.querySelector("q")?.textContent).toBe("External detail [redacted]");
  } finally {
    await act(async () => root.unmount());
    rendered.remove();
    Object.assign(globalThis, previous);
  }
});
