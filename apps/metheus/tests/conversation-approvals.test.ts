import { expect, test } from "bun:test";
import { act, createElement } from "react";
import { createRoot } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import { ApprovalPrompt, ConversationApproval } from "../src/components/AgentConversation.tsx";
import type { BotApproval, ConversationItem } from "../src/lib/agentDaemon.ts";
import { applyConversationFrame, createConversationFeed, loadEarlierTimelinePage, reconcileConversationSnapshot, selectConversationTimeline } from "../src/lib/conversationSession.ts";
import { approvalOperation, approvalTargetLabel } from "../src/lib/approvalDisplay.ts";
import outcomeUnknown from "../src/lib/i18n/outcomeUnknown.json";
import { DisplayLanguageProvider } from "../src/lib/i18n/displayLanguage.tsx";
import { TimelineCache } from "../src/lib/timelineCache.ts";
import { memoryTimelineCacheStore } from "./helpers/memoryTimelineCache.ts";

const alwaysAsk = { code: "approval_always_ask", message: "Operator reason diagnostic" } as const;

test("Library save consent distinguishes one-time copies from ongoing reads in every language", () => {
  const approval = { id: "save", bot: "bot", botName: "Editor", target: "host", tool: "library_save",
    operation: "fallback", status: "pending", reason: alwaysAsk } as const;
  const labels = new Set<string>();
  for (const locale of ["en", "zh-Hans", "zh-Hant", "ja"] as const) {
    for (const display of [{ kind: "workspace_snapshot", path: "plan.md" }, { kind: "workspace_link", path: "plan.md" },
      { kind: "web_snapshot", url: "https://example.org/report" }] as const) {
      const label = approvalOperation(locale, { ...approval, display });
      expect(label).toContain(display.kind === "web_snapshot" ? display.url : display.path);
      labels.add(label);
    }
  }
  expect(labels.size).toBe(12);
});

test.each([
  ["en", "Public Web"], ["zh-Hans", "公开网络"], ["zh-Hant", "公開網路"], ["ja", "公開ウェブ"],
])("localizes pending and settled web saves, reads and redirects in %s", (locale, label) => {
  const render = (approval: BotApproval) => renderToStaticMarkup(createElement(DisplayLanguageProvider, {
    preferredLanguages: [locale], children: createElement(ConversationApproval, {
      approval, disabled: false, respond: async () => true,
    }),
  }));
  const url = "https://example.org/report";
  for (const status of ["pending", "allowed", "denied"] as const) {
    const approval = { id: "save", bot: "bot", botName: "Editor", target: "public_web", tool: "library_save",
      operation: "fallback", status, reason: alwaysAsk };
    const save = render({ ...approval, display: { kind: "web_snapshot", url } });
    expect(save).toContain(label);
    expect(save).toContain(url);
    expect(save).not.toContain(approval.target);
    for (const operation of [url, "https://example.org/redirect?from=report"]) {
      const read = render({ ...approval, tool: "web_fetch", operation });
      expect(read).toContain(label);
      expect(read).toContain(operation);
      expect(read).not.toContain(approval.target);
    }
    expect(render({ ...approval, tool: "custom_tool" })).toContain(approval.target);
  }
});

test("host shell approvals localize the structured timeout and preserve the command", () => {
  const approval = {
    id: "run", bot: "bot", botName: "Editor", target: "host", tool: "shell",
    operation: '"/work"\necho "(timeout 60s)"', status: "pending", reason: alwaysAsk,
  } as const;
  for (const [locale, label] of [["en", "Timeout"], ["zh-Hans", "超时"], ["zh-Hant", "逾時"], ["ja", "タイムアウト"]] as const) {
    const text = approvalOperation(locale, { ...approval, display: { kind: "host_shell", timeoutSecs: 7200 } });
    expect(text).toContain(label);
    expect(text).toContain((7200).toLocaleString(locale));
    expect(text).toContain(approval.operation);
  }
});

test("visual transcription approval identifies the host disclosure and budget in every catalog", () => {
  const plan = {
    bot_id: "proofreader", document_id: "invoice-id", document_revision: 19, filename: "statement.pdf",
    provider: "Vision endpoint", model: "Model Z", total_pages: 80, selected_pages: [2, 3, 4],
    cached_pages: [2], send_pages: [3, 4], retry_pages: [3], max_tokens: 12000,
    remaining_tokens: 20000, document_page_limit: 100,
  };
  const labels = new Set<string>();
  for (const locale of ["en", "zh-Hans", "zh-Hant", "ja"] as const) {
    const label = approvalOperation(locale, {
      id: "scan", bot: "proofreader", botName: "Reader", target: "Vision endpoint", tool: "library_transcribe",
      operation: "", status: "pending", reason: alwaysAsk, display: { kind: "library_transcription", plan },
    });
    for (const detail of ["proofreader", "invoice-id", "19", "statement.pdf", "Vision endpoint", "Model Z", "2, 3, 4", "(3, 4)", "12,000", "(3)"]) {
      expect(label.normalize("NFKC")).toContain(detail);
    }
    labels.add(label);
  }
  expect(labels.size).toBe(4);
});

test("an older pending approval stays visible without being cached and reflects another client's decision", async () => {
  const feed = createConversationFeed();
  const pending = {
    id: "approval-fixture", bot: "bot-fixture", botName: "Proofreader",
    tool: "edit", target: "Agent Daemon host", operation: "/workspace/draft.txt",
    status: "pending" as const, reason: alwaysAsk,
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
    bot, cursor: "10", items: [latest], unsettled: [item], hasEarlier: true, work: [],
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

  const resolved = {
    ...pending, status: "allowed" as const,
    resolution: { code: "approval_approved_in_chat" as const, message: "Approved in Chat." },
  };
  applyConversationFrame(feed, { id: "15", event: "item", data: { ...item, settled: true, approval: resolved } });
  expect(selectConversationTimeline(feed)).toEqual([{ kind: "approval", approval: resolved }, message]);
  expect(feed.cursor).toBe("15");
});

test("credential approval renders metadata as text and retains it when the decision arrives", () => {
  const feed = createConversationFeed();
  const pending: BotApproval = {
    id: "vault-use", bot: "bot-fixture", botName: "Proofreader",
    tool: "http_request", target: "https://api.example.com:8443", operation: "POST",
    status: "pending", reason: { code: "approval_credential_required", message: "English operator diagnostic" },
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

  const localized = renderToStaticMarkup(createElement(DisplayLanguageProvider, {
    preferredLanguages: ["ja"], children: createElement(ApprovalPrompt, {
      approval: pending, disabled: false, respond: async () => true,
    }),
  }));
  expect(localized).toContain("このリクエストで保存済み認証情報を使うには承認が必要です。");
  expect(localized).not.toContain("English operator diagnostic");

  const stale = { ...pending, status: "stale" as const };
  applyConversationFrame(feed, { id: "15", event: "item", data: { ...item, settled: true, approval: stale } });
  expect([...feed.approvals.values()]).toEqual([stale]);
});

test.each([
  ["en", "Agent Daemon host (", ")"],
  ["zh-Hans", "Agent Daemon 主机（", "）"],
  ["zh-Hant", "Agent Daemon 主機（", "）"],
  ["ja", "Agent Daemon ホスト（", "）"],
] as const)("localizes pending and settled host targets in %s", (locale, prefix, suffix) => {
  const id = "680d0198-678d-40c2-8bca-3d327fd4b25e";
  const label = `${prefix}${id}${suffix}`;
  const target = { kind: "daemon_host", id } as const;
  for (const status of ["pending", "allowed"] as const) {
    const approval: BotApproval = {
      id: "host-edit", bot: "bot-fixture", botName: "Proofreader", tool: "edit",
      operation: "/workspace/draft.txt", target, status, reason: alwaysAsk,
    };
    const markup = renderToStaticMarkup(createElement(DisplayLanguageProvider, {
      preferredLanguages: [locale], children: createElement(ConversationApproval, {
        approval, disabled: false, respond: async () => true,
      }),
    }));
    expect(markup).toContain(label);
    const customLabel = `Agent Daemon host (${id})`;
    expect(approvalTargetLabel(locale, { ...approval, tool: "custom_tool", target: customLabel })).toBe(customLabel);
  }
});

test.each([
  ["en", "Agent Workspace", "Target Device"],
  ["zh-Hans", "Agent 工作区", "目标设备"],
  ["zh-Hant", "Agent 工作區", "目標裝置"],
  ["ja", "Agent ワークスペース", "対象デバイス"],
] as const)("%s localizes Workspace attachments and transfers without translating arguments", (locale, workspace, device) => {
  const render = (approval: BotApproval) => renderToStaticMarkup(createElement(DisplayLanguageProvider, {
    preferredLanguages: [locale], children: createElement(ConversationApproval, {
      approval, disabled: false, respond: async () => true,
    }),
  }));
  for (const status of ["pending", "allowed"] as const) {
    const approval: BotApproval = {
      id: "file", bot: "bot", botName: "Proofreader", tool: "attach_images", status,
      target: { kind: "daemon_host", id: "host" }, operation: "Attach files", reason: alwaysAsk,
      display: { kind: "workspace_attach", paths: ["projects/Target Device/note.txt", "chart.png"] },
    };
    for (const tool of ["read", "edit", "write", "shell"]) {
      const onDevice = render({ id: "device", bot: "bot", botName: "Proofreader", tool, status,
        target: { kind: "device", name: "Laptop → Agent Workspace" }, operation: "draft.txt", reason: alwaysAsk });
      for (const text of [device, "Laptop → Agent Workspace", tool]) expect(onDevice).toContain(text);
    }
    const file = render(approval);
    for (const text of [workspace, "projects/Target Device/note.txt", "chart.png", approval.tool]) expect(file).toContain(text);
    expect(file).not.toContain(approval.operation);
    const route = render({ ...approval, target: "raw route", tool: "transfer", operation: "write sample.txt",
      display: { kind: "transfer", sources: [{ kind: "workspace" }], destination: { kind: "device", name: "Laptop → Agent Workspace" } } });
    for (const text of [workspace, device, "Laptop → Agent Workspace", "write sample.txt"]) expect(route).toContain(text);
    expect(route).not.toContain("raw route");
  }
});

test.each(["en", "zh-Hans", "zh-Hant", "ja"] as const)("warns before approving an unknown outcome in %s", locale => {
  const approval = {
    id: "repeat-write", bot: "bot-fixture", botName: "Proofreader", target: "Agent Daemon host",
    tool: "write", operation: "/workspace/draft.txt", status: "pending" as const,
    reason: { code: "approval_outcome_unknown" as const, message: "Confirm this operation." },
  };
  const render = (warn: boolean) => {
    const event = warn ? { ...approval, outcomeUnknown: true as const } : approval;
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
  const ruleText = "A Bot Approval Rule requires approval for this operation.";
  const edit: BotApproval = {
    id: "edit", bot: "bot-fixture", botName: "Proofreader", status,
    tool: "edit", operation: "/workspace/draft.txt", target: { kind: "daemon_host", id: "buildbox" }, reason: alwaysAsk,
    resolution: { code, message: "Operator resolution diagnostic" },
  };
  const plaintext = status === "denied";
  const current: BotApproval = {
    ...edit, id: "credential",
    tool: plaintext ? "shell" : "http_request",
    operation: plaintext ? "/workspace/publish.sh" : "POST",
    target: plaintext ? edit.target : "https://api.example.com:8443",
    reason: { code: plaintext ? "approval_plaintext_credential_access" : "approval_credential_required", message: "Operator reason diagnostic" },
    credentialDetail: {
      credentialLabels: ["<Demo token>", "Demo login"], fieldNames: ["token", "password"],
      plaintextCommandAccess: plaintext,
      ...(plaintext ? {} : { method: "POST", targetHost: "api.example.com:8443" }),
    },
  };
  const decisions: string[] = [];
  const view = createElement(DisplayLanguageProvider, {
    preferredLanguages: ["en"], children: [edit, current].map(approval => createElement(ConversationApproval, {
      key: approval.id, approval, disabled: true, respond: async id => { decisions.push(id); return true; },
    })),
  });
  const rendered = document.createElement("div");
  const browser = document.defaultView!;
  const globals = {
    window: browser, IS_REACT_ACT_ENVIRONMENT: true,
    requestAnimationFrame: browser.requestAnimationFrame.bind(browser),
    cancelAnimationFrame: browser.cancelAnimationFrame.bind(browser),
  };
  const previous = Object.fromEntries(Object.keys(globals).map(key => [key, Reflect.get(globalThis, key)]));
  Object.assign(globalThis, globals);
  document.body.append(rendered);
  const root = createRoot(rendered);
  try {
    await act(async () => root.render(view));
    const triggers = rendered.querySelectorAll<HTMLButtonElement>("button[aria-expanded]");
    expect(triggers).toHaveLength(2);
    const editTrigger = triggers[0]!;
    const currentTrigger = triggers[1]!;
    for (const trigger of triggers) {
      expect(trigger.getAttribute("aria-expanded")).toBe("false");
      expect(trigger.textContent).toContain(label);
      expect(trigger.textContent).toContain("Approval details");
      expect(trigger.disabled).toBe(false);
    }
    expect(editTrigger.textContent).toContain("edit · Agent Daemon host (buildbox) · /workspace/draft.txt");
    const target = plaintext ? "Agent Daemon host (buildbox)" : "https://api.example.com:8443";
    expect(currentTrigger.textContent).toContain(`${current.tool} · ${target} · ${current.operation}`);
    expect(editTrigger.textContent).not.toContain("Plaintext credential access");
    expect(currentTrigger.textContent?.includes("Plaintext credential access")).toBe(plaintext);
    expect(rendered.textContent).not.toContain("<Demo token>");
    expect(rendered.textContent).not.toContain(ruleText);
    expect(rendered.textContent).not.toContain(resolutionText);
    expect(rendered.textContent).not.toContain("will read plaintext credentials");
    expect(rendered.textContent).not.toContain("Approve once");
    expect(rendered.querySelector("[data-slot='trace']")).toBeNull();

    await act(async () => currentTrigger.click());
    const currentPanel = document.getElementById(currentTrigger.getAttribute("aria-controls")!);
    expect(currentTrigger.getAttribute("aria-expanded")).toBe("true");
    expect(currentPanel?.textContent).toContain(`Target: ${target}`);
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

    await act(async () => editTrigger.click());
    const editPanel = document.getElementById(editTrigger.getAttribute("aria-controls")!);
    expect(editPanel?.textContent).toContain(edit.operation);
    expect(editPanel?.textContent).toContain(ruleText);
    expect(editPanel?.textContent).not.toContain("Operator");
    expect(editPanel?.textContent).not.toContain("Credentials:");
    await act(async () => currentTrigger.click());
    expect(currentTrigger.getAttribute("aria-expanded")).toBe("false");
    expect(editTrigger.getAttribute("aria-expanded")).toBe("true");
    expect(decisions).toEqual([]);
  } finally {
    await act(async () => root.unmount());
    rendered.remove();
    Object.assign(globalThis, previous);
  }
});
