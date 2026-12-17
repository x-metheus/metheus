import { expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { ConversationChatWait } from "../src/components/AgentConversation.tsx";
import type { AgentBot, ChatWait } from "../src/lib/agentDaemon.ts";
import type { useConversationSession } from "../src/lib/conversationSession.ts";
import { DisplayLanguageProvider } from "../src/lib/i18n/displayLanguage.tsx";
import type { Locale } from "../src/lib/i18n/locale.ts";

type Row = ReturnType<typeof useConversationSession>["timeline"][number];
const bot: AgentBot = { id: "bot", name: "Ada", duties: null, allowAutonomousTaskCreation: true };
const message: Row = { kind: "message", message: { id: 7, role: "user", text: "Check this too" } };
const approval: Row = { kind: "approval", approval: {
  id: "edit", bot: bot.id, botName: bot.name, tool: "edit", target: "host", operation: "draft.txt",
  status: "pending", reason: "Always ask",
} };
const credential: Row = { kind: "credential_request", request: {
  id: "login", bot: bot.id, status: "pending", kind: "login", persistence: "vault", label: "Log in",
  reason: "Review draft", allowedHosts: [], fields: [{ name: "password", secret: true }],
} };
const help: Row = { kind: "computer_help", help: { id: "screen", reason: { kind: "verification" }, status: "waiting_for_handback" } };
const edit = { kind: "approval", requestId: "edit" } as const;
const login = { kind: "credential_request", requestId: "login" } as const;
const screen = { kind: "computer_help", requestId: "screen" } as const;

function render(rootBlockers: ChatWait["rootBlockers"], timeline: Row[], pending: Row[] = [], locale: Locale = "en", messageCount = 1) {
  const wait = { oldestMessageId: 8 - messageCount, latestMessageId: 7, pendingSinceMs: 1000, messageCount, rootTurnId: "turn", rootBlockers };
  return renderToStaticMarkup(<DisplayLanguageProvider preferredLanguages={[locale]}>
    <ConversationChatWait bot={bot} wait={wait} timeline={timeline} pending={pending} />
  </DisplayLanguageProvider>);
}

test.each([
  ["en", "this message", "these messages", "request above", "request below", "Hand back control"],
  ["zh-Hans", "这条消息", "这些消息", "上方的请求", "下方的请求", "交还控制权"],
  ["zh-Hant", "這則訊息", "這些訊息", "上方的請求", "下方的請求", "交還控制權"],
  ["ja", "このメッセージ", "これらのメッセージ", "上のリクエスト", "下のリクエスト", "操作権を返して"],
] as const)("%s names the Bot in each ChatWait variant", (locale, one, many, above, below, handback) => {
  for (const [html, label] of [
    [render([], [message], [], locale), one],
    [render([edit], [message], [], locale, 2), many],
    [render([edit], [approval, message], [], locale), above],
    [render([login], [message], [credential], locale), below],
    [render([screen], [help, message], [], locale), handback],
  ] as const) {
    expect(html).toContain(label);
    expect(html).toContain("Ada");
  }
});

test("only a matching, actionable root request can replace the generic ChatWait", () => {
  const generic = "Ada hasn&#x27;t started handling this message yet";
  expect(render([edit], [approval, message])).toContain("Respond to the request above so Ada can continue");
  expect(render([login], [], [credential, message])).toContain("Respond to the request above so Ada can continue");
  expect(render([login], [message], [credential])).toContain("Respond to the request below so Ada can continue");
  expect(render([screen], [message], [help])).toContain("Hand back control so Ada can continue");
  expect(render([edit], [message])).toContain(generic);
  expect(render([edit], [credential, help, message])).toContain(generic);
  expect(render([{ ...edit, requestId: "other" }], [approval, message])).toContain(generic);
  expect(render([{ ...edit, requestId: "login" }], [credential, message])).toContain(generic);
  expect(render([edit], [{ ...approval, approval: { ...approval.approval, bot: "other" } }, message])).toContain(generic);
  expect(render([edit], [{ ...approval, approval: { ...approval.approval, status: "allowed" } }, message])).toContain(generic);
  expect(render([login], [{ ...credential, request: { ...credential.request, status: "fulfilled" } }, message])).toContain(generic);
  const pendingHelp: Row = { ...help, help: { ...help.help, status: "pending" } };
  expect(render([screen], [pendingHelp, message])).toContain("Respond to the request above so Ada can continue");
  expect(render([screen], [message], [pendingHelp])).toContain("Respond to the request below so Ada can continue");
  expect(render([screen], [message])).toContain(generic);
  expect(render([{ ...screen, requestId: "other" }], [pendingHelp, message])).toContain(generic);
  for (const status of ["handed_back", "cancelled", "stale"] as const) {
    expect(render([screen], [{ ...help, help: { ...help.help, status } }, message])).toContain(generic);
  }
});
