import { expect, spyOn, test } from "bun:test";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Window, type HTMLElement as BrowserElement } from "happy-dom";
import { act, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { AgentConversationView } from "../src/components/AgentConversation.tsx";
import { AgentDesktop } from "../src/components/AgentDesktop.tsx";
import { TooltipProvider } from "../src/components/ui/tooltip.tsx";
import type { BotCardPart } from "../src/lib/agentDaemon.ts";
import { createConversationFeed, reconcileConversationSnapshot } from "../src/lib/conversationSession.ts";
import { GeneralSettings } from "../src/components/settings/GeneralSettings.tsx";
import { AppearanceProvider } from "../src/lib/appearance.tsx";
import { DisplayLanguageProvider } from "../src/lib/i18n/displayLanguage.tsx";
import type { LocalDaemonController } from "../src/lib/localDaemon.ts";
import type { LocalAgentDaemon, Shell } from "../src/lib/shell.ts";

const unexpectedDaemonCall = async () => { throw new Error("Unexpected Agent Daemon call"); };
const local: LocalDaemonController = {
  autostart: false, ready: false, attached: false, checking: false, pairing: false, error: "",
  check: unexpectedDaemonCall, pairLocal: unexpectedDaemonCall, setAutostart: unexpectedDaemonCall,
};

async function withGeneralSettings(run: (browser: Window, start: (languages: string[], content?: ReactNode) => Promise<void>) => Promise<void>) {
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
  let root: ReturnType<typeof createRoot> | undefined;
  async function start(languages: string[], content?: ReactNode) {
    await act(async () => root?.unmount());
    const nextRoot = createRoot(element as unknown as HTMLElement);
    root = nextRoot;
    await act(async () => nextRoot.render(
      <DisplayLanguageProvider preferredLanguages={languages}>
        <AppearanceProvider><GeneralSettings local={local} /></AppearanceProvider>
        {content}
      </DisplayLanguageProvider>,
    ));
  }
  try {
    await run(browser, start);
  } finally {
    await act(async () => root?.unmount());
    Object.assign(globalThis, previous);
    await browser.close();
  }
}

function languageButtons(browser: Window) {
  return [...browser.document.querySelectorAll<BrowserElement>('[aria-labelledby="display-language-label"] button')];
}

async function chooseLanguage(browser: Window, label: string) {
  await act(async () => languageButtons(browser).find(button => button.textContent === label)!.click());
}

test("General applies a chosen language immediately and remembers it on the next launch", async () => {
  await withGeneralSettings(async (browser, start) => {
    await start(["fr-FR", "zh-HK"]);
    expect(browser.document.documentElement.lang).toBe("zh-Hant");
    expect(browser.document.body.textContent).toContain("開啟 Metheus 時啟動本機 Agent Daemon");

    await chooseLanguage(browser, "日本語");
    expect(browser.document.documentElement.lang).toBe("ja");
    expect(browser.document.body.textContent).toContain("表示言語");
    expect(browser.document.body.textContent).toContain("Metheus の起動時にローカルの Agent Daemon を起動する");

    await start(["zh-SG"]);
    expect(browser.document.documentElement.lang).toBe("ja");
    expect(browser.document.body.textContent).toContain("表示言語");

    await chooseLanguage(browser, "システム");
    expect(browser.document.documentElement.lang).toBe("zh-Hans");
    expect(browser.document.body.textContent).toContain("界面语言");
  });
});

test("the open Conversation and composer follow a language change", async () => {
  await withGeneralSettings(async (browser, start) => {
    const bot = { id: "bot", name: "Proofreader", duties: null, allowAutonomousTaskCreation: true };
    await start(["en"], <AgentConversationView bot={bot} feed={createConversationFeed()} target={undefined}
      onMissing={() => {}} onScheduledTasksChanged={() => {}} />);
    const { document } = browser;
    const composer = document.querySelector('form[aria-label="Message composer"]')!;
    expect(composer.querySelector('textarea[placeholder="Message Proofreader…"]')).not.toBeNull();

    await chooseLanguage(browser, "日本語");
    expect(document.querySelector('form[aria-label="メッセージ作成"]') === composer).toBe(true);
    expect(composer.querySelector('textarea[placeholder="Proofreader にメッセージを送る…"]')).not.toBeNull();
    expect(composer.querySelector('button[aria-label="ファイルを添付"]')).not.toBeNull();
    expect(composer.querySelector('button[aria-label="メッセージを送信"]')).not.toBeNull();
    expect(document.querySelector('[role="region"][aria-label="会話のタイムライン"]')).not.toBeNull();
  });
});

test("Conversation translates attachment, activity, and card controls while preserving their content", async () => {
  await withGeneralSettings(async (browser, start) => {
    const bot = { id: "bot", name: "Proofreader", duties: null, allowAutonomousTaskCreation: true };
    const card: BotCardPart = { kind: "bot_card", id: "date_card", summary: "Schedule proofing", catalogVersion: 1, messages: [
      { version: "1.0", createSurface: { surfaceId: "date_card", catalogId: "https://metheus.app/bot-card/v1" } },
      { version: "1.0", updateComponents: { surfaceId: "date_card", components: [
        { id: "root", component: "Column", children: ["when", "deadline", "confirm", "label"] },
        { id: "when", component: "DateTimeInput", enableDate: true, value: "2027-03-15" },
        { id: "deadline", component: "DateTimeInput", label: "Deadline", enableDate: true, enableTime: true, value: "2027-03-15T09:30:00+08:00" },
        { id: "confirm", component: "Button", child: "label", action: { event: { name: "confirm" } } },
        { id: "label", component: "Text", text: "Confirm proofing" },
      ] } },
      { version: "1.0", updateDataModel: { surfaceId: "date_card", path: "/", value: {} } },
    ] };
    const feed = createConversationFeed();
    reconcileConversationSnapshot(feed, { bot, cursor: "4", hasEarlier: false, unsettled: [], work: [], provisional: [], items: [
      { kind: "message", position: "1", settled: true, message: { id: 1, role: "user", text: "Check this file.", attachments: [
        { id: "draft", name: "draft.txt", mediaType: "text/plain", available: true },
      ] } },
      { kind: "tool", position: "2", settled: true, tool: { id: "review", name: "review_draft", status: "failed", reason: "The draft was unavailable." } },
      { kind: "message", position: "3", settled: false, message: { id: 3, role: "assistant", text: "Looks good to me.", cards: [card] },
        cardStates: [{ cardId: card.id, outcome: "pending" }] },
      { kind: "message", position: "4", settled: false, message: { id: 4, role: "assistant", text: "One last question.", cards: [
        { kind: "question", id: "question", questions: [{ id: "note", kind: "text", required: false, prompt: "Any notes?" }] },
      ] }, cardStates: [{ cardId: "question", outcome: "pending" }] },
    ] });
    await start(["en"], <AgentConversationView bot={bot} feed={feed} target={undefined}
      onMissing={() => {}} onScheduledTasksChanged={() => {}} />);
    const { document } = browser;
    expect(document.querySelector('button[aria-label="View draft.txt"]')).not.toBeNull();
    expect(document.querySelector('time[datetime="2027-03-15"]')?.textContent).toBe("March 15, 2027");

    await chooseLanguage(browser, "日本語");
    expect(document.querySelector('button[aria-label="draft.txt を表示"]') !== null).toBe(true);
    expect(document.querySelector('[aria-label="ツールのアクティビティ"]')?.textContent).toBe("review_draft失敗The draft was unavailable.");
    expect(document.querySelector('form[aria-label="Bot の質問"]')?.textContent).toContain("Any notes?（任意）");
    expect(document.body.textContent).toContain("Looks good to me.");
    expect(document.querySelector('[aria-label="Schedule proofing"] button')?.textContent).toBe("Confirm proofing");
    const date = document.querySelector('input[type="date"]');
    expect(date?.getAttribute("lang")).toBe("ja");
    expect(document.querySelector('time[datetime="2027-03-15"]')?.textContent).toBe("2027年3月15日");
    expect(date?.getAttribute("value")).toBe("2027-03-15");
    expect(document.querySelector('time[datetime="2027-03-15T09:30:00"]')?.textContent).toBe("2027年3月15日 9:30");
    expect(document.body.textContent).toContain("Deadline");
  });
});

test("Conversation navigation follows the Display Language", async () => {
  const baseUrl = "https://daemon.example";
  const daemon: LocalAgentDaemon = {
    baseUrl, paired: false, autostart: false, ensure: unexpectedDaemonCall,
    setAutostart: unexpectedDaemonCall, pairingCode: unexpectedDaemonCall, pair: unexpectedDaemonCall,
  };
  const client = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity } } });
  client.setQueryData(["daemon-protocol", baseUrl], true);
  client.setQueryData(["agent-bots", baseUrl], []);
  const originalShell = globalThis.__METHEUS_SHELL__;
  const shell: Shell = {
    protocol: { version: 5, header: "x-metheus-protocol-version" }, preferredLanguages: ["en"], agentDaemon: daemon,
    setDesktopToolsEnabled: async () => {},
    service: { baseUrl: () => baseUrl, deviceToken: () => "fixture-pairing", status: () => ({ revoked: false }),
      certificateUntrusted: unexpectedDaemonCall, store: unexpectedDaemonCall, clear: unexpectedDaemonCall },
    notifications: { onOpen: () => () => {}, show: unexpectedDaemonCall },
    pairing: { onRequest: () => () => {} }, browser: { open: unexpectedDaemonCall },
    attachments: { save: unexpectedDaemonCall, saveRemoteImage: unexpectedDaemonCall },
    updates: { check: unexpectedDaemonCall, download: unexpectedDaemonCall, restart: unexpectedDaemonCall },
  };
  globalThis.__METHEUS_SHELL__ = shell;
  const fetcher = spyOn(globalThis, "fetch").mockRejectedValue(new TypeError("Offline"));
  try {
    await withGeneralSettings(async (browser, start) => {
      await start(["en"], <QueryClientProvider client={client}><TooltipProvider>
        <AgentDesktop daemon={daemon} paired baseUrl={baseUrl} />
      </TooltipProvider></QueryClientProvider>);
      expect(browser.document.querySelector('nav[aria-label="Bots"]')).not.toBeNull();

      await chooseLanguage(browser, "繁體中文");
      expect(browser.document.querySelector('nav[aria-label="Bot 清單"]') !== null).toBe(true);
      expect(browser.document.querySelector('button[aria-label="新增 Bot"]') !== null).toBe(true);
      expect(browser.document.querySelector('button[aria-label="切換側邊欄"]') !== null).toBe(true);
    });
  } finally {
    fetcher.mockRestore();
    globalThis.__METHEUS_SHELL__ = originalShell;
    client.clear();
  }
});

test("General labels the System option when unsupported OS languages fall back to English", async () => {
  await withGeneralSettings(async (browser, start) => {
    await start(["fr-FR"]);
    expect(browser.document.documentElement.lang).toBe("en");
    expect(languageButtons(browser).map(button => button.textContent))
      .toEqual(["System (English)", "English", "简体中文", "繁體中文", "日本語"]);

    await chooseLanguage(browser, "日本語");
    expect(languageButtons(browser)[0]?.textContent).toBe("システム (English)");
  });
});
