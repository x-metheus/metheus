import { expect, spyOn, test } from "bun:test";
import { notifyManager, QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Window, EventTarget as BrowserEventTarget, type HTMLElement as BrowserElement, type HTMLButtonElement as BrowserButton, type HTMLInputElement as BrowserInput, type HTMLTextAreaElement as BrowserTextarea } from "happy-dom";
import { act, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { AgentConversationView, ConversationMessage } from "../src/components/AgentConversation.tsx";
import { AgentDesktop } from "../src/components/AgentDesktop.tsx";
import { sourceLocation } from "../src/lib/botLibrary.ts";
import { AgentMessageAttachments } from "../src/components/AgentMessageAttachments.tsx";
import { BotAvatar } from "../src/components/BotAvatar.tsx";
import { BotLibrary } from "../src/components/BotLibrary.tsx";
import { BotAvatarPicker } from "../src/components/BotAvatarPicker.tsx";
import { CredentialRequestCard } from "../src/components/CredentialRequestCard.tsx";
import { ProblemDisplay } from "../src/components/ProblemDisplay.tsx";
import { BotPermissions } from "../src/components/settings/BotPermissions.tsx";
import { CredentialVault } from "../src/components/settings/CredentialVault.tsx";
import { GeneralSettings } from "../src/components/settings/GeneralSettings.tsx";
import { ProviderSettings } from "../src/components/settings/ProviderSettings.tsx";
import { SettingsDialog, useSettingsDialog } from "../src/components/settings/Settings.tsx";
import { MessageScroller, MessageScrollerButton, MessageScrollerContent, MessageScrollerItem, MessageScrollerProvider, MessageScrollerViewport } from "../src/components/ui/message-scroller.tsx";
import { SidebarProvider } from "../src/components/ui/sidebar.tsx";
import { TooltipProvider } from "../src/components/ui/tooltip.tsx";
import type { AgentSettings, BotCardPart, BotPermissionSettings, ConversationSnapshot, ProviderConfigurations, VaultCredential } from "../src/lib/agentDaemon.ts";
import { useSyncAppearance } from "../src/lib/appearance.ts";
import { MotionProvider } from "../src/lib/MotionProvider.tsx";
import { closeBotDetails, closeSettings, restoreMotionPreference, setUiConnectionGeneration } from "../src/lib/appUiStore.ts";
import { createConversationFeed, reconcileConversationSnapshot } from "../src/lib/conversationSession.ts";
import { DisplayLanguageProvider } from "../src/lib/i18n/displayLanguage.tsx";
import { useLocalDaemon, type LocalDaemonController } from "../src/lib/localDaemon.ts";
import { commands, type LocalDaemonInfo } from "../src/lib/generated/bindings.ts";
import { daemonBootstrap } from "../src/lib/daemonIpc.ts";
import { initializeConnection } from "../src/lib/pairing.ts";
import type { Collaboration, LibraryLocator } from "../src/lib/generated/daemonApi.ts";
import { daemonQueries, refreshBotLibraries } from "../src/lib/daemonQueries.ts";
import { avatarColors, metheusAvatar } from "./helpers/bot-avatar.ts";
import { installNativeFixture } from "./helpers/native-daemon.ts";
import { fixtureDaemonInstanceId } from "./helpers/native-defaults.ts";
import { waitForText } from "./helpers/waitForText.ts";

const remoteScope = { expectedOrigin: "https://daemon.example", connectionGeneration: "0" };
const daemonHealth = { service: "metheus-agent-daemon", protocolVersion: 9, instanceId: fixtureDaemonInstanceId };

const unexpectedDaemonCall = async () => { throw new Error("Unexpected Agent Daemon call"); };
const local: LocalDaemonController = {
  mode: "manual", canSetMode: true, managed: false, attached: false, checking: false, error: undefined,
  check: unexpectedDaemonCall, pairLocal: unexpectedDaemonCall, setMode: unexpectedDaemonCall,
};

function AppearanceSync() {
  useSyncAppearance();
  return null;
}

type StartDesktop = (languages: string[], content?: ReactNode) => Promise<void>;

async function withDesktop(
  run: (browser: Window, start: StartDesktop) => Promise<void>,
  view: ReactNode = <GeneralSettings local={local} />,
) {
  const browser = new Window({ url: "http://127.0.0.1:7322" });
  const element = browser.document.createElement("div");
  browser.document.body.append(element);
  const globals = {
    window: browser, document: browser.document, localStorage: browser.localStorage,
    HTMLElement: browser.HTMLElement, Element: browser.Element, EventTarget: BrowserEventTarget,
    Node: browser.Node, FormData: browser.FormData, File: browser.File,
    DOMRect: browser.DOMRect, MutationObserver: browser.MutationObserver, ResizeObserver: browser.ResizeObserver,
    IntersectionObserver: browser.IntersectionObserver, matchMedia: browser.matchMedia.bind(browser),
    getComputedStyle: browser.getComputedStyle.bind(browser),
    requestAnimationFrame: browser.requestAnimationFrame.bind(browser),
    cancelAnimationFrame: browser.cancelAnimationFrame.bind(browser),
    IS_REACT_ACT_ENVIRONMENT: true,
  };
  const previous = Object.fromEntries(Object.keys(globals).map(key => [key, Reflect.get(globalThis, key)]));
  Object.assign(globalThis, globals);
  let root: ReturnType<typeof createRoot> | undefined;
  const client = new QueryClient();
  async function start(languages: string[], content?: ReactNode) {
    await act(async () => root?.unmount());
    restoreMotionPreference();
    const nextRoot = createRoot(element as unknown as HTMLElement);
    root = nextRoot;
    await act(async () => nextRoot.render(
      <DisplayLanguageProvider preferredLanguages={languages}>
        <AppearanceSync />
        <MotionProvider>
          <QueryClientProvider client={client}>
            {view}
            {content}
          </QueryClientProvider>
        </MotionProvider>
      </DisplayLanguageProvider>,
    ));
  }
  try {
    await run(browser, start);
  } finally {
    await act(async () => root?.unmount());
    client.clear();
    // Already queued React Query notifications still read window after unmount.
    await new Promise<void>(resolve => notifyManager.schedule(resolve));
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
  await withDesktop(async (browser, start) => {
    await start(["fr-FR", "zh-HK"]);
    expect(browser.document.documentElement.lang).toBe("zh-Hant");
    expect(browser.document.body.textContent).toContain("本機 Agent Daemon 執行模式");

    await chooseLanguage(browser, "日本語");
    expect(browser.document.documentElement.lang).toBe("ja");
    expect(browser.document.body.textContent).toContain("表示言語");
    expect(browser.document.body.textContent).toContain("ローカルの Agent Daemon の実行モード");

    await start(["zh-SG"]);
    expect(browser.document.documentElement.lang).toBe("ja");
    expect(browser.document.body.textContent).toContain("表示言語");

    await chooseLanguage(browser, "システム");
    expect(browser.document.documentElement.lang).toBe("zh-Hans");
    expect(browser.document.body.textContent).toContain("界面语言");
  });
});

// Happy DOM has no layout. Deliver the browser's initial visibility report for each avatar.
function showAvatars() {
  globalThis.IntersectionObserver = class extends IntersectionObserver {
    constructor(private callback: IntersectionObserverCallback) { super(callback); }
    override observe(target: Element) {
      queueMicrotask(() => this.callback([{ target, isIntersecting: true } as IntersectionObserverEntry], this));
    }
  };
}

test("General remembers Motion and applies the live OS limit to avatars and picker previews", async () => {
  await withDesktop(async (browser, start) => {
    showAvatars();
    const launch = (pose: "working" | "attention") => start(["en"], <>
      <BotAvatar botId="bot" avatar={metheusAvatar} size={32} frame={{ pose }} interactive />
      <BotAvatar botId="other" avatar={metheusAvatar} size={48} interactive />
      <BotAvatarPicker draft={metheusAvatar} disabled={false} onChange={() => {}} />
    </>);
    const buttons = () => [...browser.document.querySelectorAll<BrowserElement>('[aria-labelledby="motion-label"] button')];
    const choose = (label: string) => act(async () => buttons().find(button => button.textContent === label)!.click());
    const selected = () => buttons().find(button => button.getAttribute("aria-pressed") === "true")?.textContent;
    const effective = () => browser.document.documentElement.dataset.motion;
    const system = (reduce: boolean) => act(async () => {
      browser.happyDOM.settings.device.prefersReducedMotion = reduce ? "reduce" : "no-preference";
      browser.dispatchEvent(new browser.Event("resize"));
    });
    const cases = [{ size: 32, live: true }, { size: 96, live: true }, { size: 48, live: false }];
    const avatars = () => cases.map(({ size }) => browser.document.querySelector(`svg[width="${size}"]`)!);
    const artwork = () => avatars().map(svg => svg.innerHTML);
    const checkMotion = async (moving: boolean) => {
      const before = artwork();
      if (!moving) {
        for (const svg of avatars()) svg.dispatchEvent(new browser.PointerEvent("pointerdown"));
      }
      await new Promise(requestAnimationFrame);
      await new Promise(requestAnimationFrame);
      artwork().forEach((svg, index) => expect(svg !== before[index]).toBe(moving && cases[index]!.live));
    };
    browser.localStorage.setItem("metheus.animateBotAvatars", "false");
    await launch("working");
    expect(browser.document.getElementById("motion-label")?.textContent).toBe("Motion");
    expect(selected()).toBe("Reduced");
    expect(effective()).toBe("reduced");
    await checkMotion(false);
    const [working] = artwork();
    await choose("Full");
    expect(browser.localStorage.getItem("metheus.motion")).toBe("full");
    await checkMotion(true);
    await system(true);
    expect(selected()).toBe("Full");
    expect(effective()).toBe("reduced");
    await checkMotion(false);
    await system(false);
    expect(effective()).toBe("full");
    await checkMotion(true);
    await choose("Off");
    await system(true);
    expect(effective()).toBe("off");
    await checkMotion(false);
    expect(browser.localStorage.getItem("metheus.motion")).toBe("off");
    await launch("attention");
    expect(selected()).toBe("Off");
    expect(artwork()[0]).not.toBe(working);
    await system(false);
    await choose("Reduced");
    expect(browser.localStorage.getItem("metheus.motion")).toBe("reduced");
    await checkMotion(false);
  });
});

test("Motion finishes an active jump to latest and leaves subsequent manual scrolling alone", async () => {
  await withDesktop(async (browser, start) => {
    const scrolls: ScrollToOptions[] = [];
    await start(["en"], <MessageScrollerProvider defaultScrollPosition="start">
      <MessageScroller>
        <MessageScrollerViewport ref={node => {
          if (!node) return;
          Object.defineProperties(node, { scrollHeight: { value: 1000 }, clientHeight: { value: 200 } });
          node.scrollTo = options => { if (typeof options === "object") scrolls.push(options); };
        }}>
          <MessageScrollerContent><MessageScrollerItem messageId="last" ref={node => {
            if (node) node.getBoundingClientRect = () => new browser.DOMRect(0, 0, 100, 1000);
          }} /></MessageScrollerContent>
        </MessageScrollerViewport>
        <MessageScrollerButton />
      </MessageScroller>
    </MessageScrollerProvider>);
    const jump = () => act(async () => browser.document.querySelector<BrowserButton>('[data-slot="message-scroller-button"]')!.click());
    const choose = (label: string) => act(async () => [...browser.document.querySelectorAll<BrowserElement>('[aria-labelledby="motion-label"] button')]
      .find(button => button.textContent === label)!.click());
    await jump();
    expect(scrolls.at(-1)).toEqual({ top: 800, behavior: "smooth" });
    await choose("Reduced");
    expect(scrolls.at(-1)).toEqual({ top: 800, behavior: "instant" });
    scrolls.length = 0;
    await jump();
    await choose("Off");
    await jump();
    expect(scrolls.map(scroll => scroll.behavior)).toEqual(["instant", "instant"]);
    await choose("Full");
    await jump();
    const viewport = browser.document.querySelector('[data-slot="message-scroller-viewport"]')!;
    viewport.dispatchEvent(new browser.WheelEvent("wheel", { bubbles: true, deltaY: -10 }));
    await choose("Off");
    expect(scrolls.at(-1)?.behavior).toBe("smooth");
  });
});

test("appearance changes from the desktop UI store apply and persist across launches", async () => {
  const { setAppearanceMode } = await import("../src/lib/appUiStore.ts");
  await withDesktop(async (browser, start) => {
    browser.localStorage.setItem("metheus.appearance", "light");
    await start(["en"]);
    expect(browser.document.documentElement.style.colorScheme).toBe("light");

    await act(async () => setAppearanceMode("dark"));
    expect(browser.document.documentElement.classList.contains("dark")).toBe(true);
    expect(browser.localStorage.getItem("metheus.appearance")).toBe("dark");

    await start(["en"]);
    expect(browser.document.documentElement.style.colorScheme).toBe("dark");
  });
});

test("selected Bot preferences keep separate choices for each Agent Daemon", async () => {
  const { restoreSelectedBot, selectBot, useAppUi } = await import("../src/lib/appUiStore.ts");
  const first = "https://first-daemon.example";
  const second = "https://second-daemon.example";
  function Selection() {
    const stored = useAppUi(state => state.selectedBots[first]);
    const other = useAppUi(state => state.selectedBots[second]);
    return <output>{stored} / {other}</output>;
  }

  await withDesktop(async (browser, start) => {
    browser.localStorage.setItem(`metheus.agent-bot:${first}`, "first-bot");
    browser.localStorage.setItem(`metheus.agent-bot:${second}`, "second-bot");
    restoreSelectedBot(first);
    restoreSelectedBot(second);
    await start(["en"]);
    expect(browser.document.querySelector("output")?.textContent).toBe("first-bot / second-bot");
    await act(async () => selectBot(first, "replacement-bot"));
    expect(browser.document.querySelector("output")?.textContent).toBe("replacement-bot / second-bot");
    expect(browser.localStorage.getItem(`metheus.agent-bot:${first}`)).toBe("replacement-bot");
    expect(browser.localStorage.getItem(`metheus.agent-bot:${second}`)).toBe("second-bot");
  }, <Selection />);
});

test("skipping provider setup lasts only for the current connection generation", async () => {
  const { setUiConnectionGeneration, skipProviderStep, useProviderStepSkipped } = await import("../src/lib/appUiStore.ts");
  const generation = "41";
  function ProviderStep() {
    const skipped = useProviderStepSkipped(generation);
    return <button id="skip-setup" onClick={() => skipProviderStep(generation)}>{skipped ? "Skipped" : "Skip setup"}</button>;
  }

  await withDesktop(async (browser, start) => {
    setUiConnectionGeneration(generation);
    await start(["en"]);
    const skip = browser.document.querySelector<BrowserElement>("#skip-setup")!;
    expect(skip.textContent).toBe("Skip setup");
    const storedKeys = browser.localStorage.length;
    await act(async () => skip.click());
    expect(skip.textContent).toBe("Skipped");
    expect(browser.localStorage.length).toBe(storedKeys);
    await start(["en"]);
    expect(browser.document.querySelector("#skip-setup")?.textContent).toBe("Skipped");
    await act(async () => setUiConnectionGeneration("42"));
    expect(browser.document.querySelector("#skip-setup")?.textContent).toBe("Skip setup");
  }, <ProviderStep />);
});

test("onboarding starts on Local and shares the selected connection tab", async () => {
  const { setOnboardingConnectionTab, useAppUi } = await import("../src/lib/appUiStore.ts");
  function ConnectionTabs() {
    const tab = useAppUi(state => state.onboardingConnectionTab);
    return <output>{tab}</output>;
  }
  await withDesktop(async (browser, start) => {
    await start(["en"]);
    const selected = browser.document.querySelector("output")!;
    expect(selected.textContent).toBe("local");
    await act(async () => setOnboardingConnectionTab("remote"));
    expect(selected.textContent).toBe("remote");
    await act(async () => setOnboardingConnectionTab("local"));
  }, <ConnectionTabs />);
});

test("General switches local lifecycle modes, explains unmanaged attachment and retries a partial save", async () => {
  const daemon: LocalDaemonInfo = { baseUrl, paired: true, mode: "app-bound", managed: false };
  const bootstrap = { localDaemon: { ...daemon } };
  const writes: unknown[] = [];
  const restore = installNativeFixture({
    baseUrl, bootstrap,
    handlers: {
      ensure_local_daemon: () => ({ attached: true, managed: false, protocolVersion: 9 }),
      set_local_daemon_mode: args => {
        writes.push(args);
        bootstrap.localDaemon.mode = args.mode as LocalDaemonInfo["mode"];
        if (writes.length === 1) throw { code: "shell_local_login_autostart_failed", message: "raw failure" };
        return null;
      },
    },
  });
  function LocalGeneral() {
    const local = useLocalDaemon(daemon, true, "0");
    return <GeneralSettings local={local} />;
  }
  try {
    initializeConnection(await daemonBootstrap());
    await withDesktop(async (browser, start) => {
      await start(["en"]);
      const getButton = (text: string) => [...browser.document.querySelectorAll("button")]
        .find(button => button.textContent?.includes(text))!;
      expect(getButton("Run with app").getAttribute("aria-pressed")).toBe("true");
      expect(browser.document.body.textContent).toContain("stops local Scheduled Tasks and interrupts active work");
      await waitForText(() => browser.document.body.textContent, "will stay running when you exit Metheus");
      expect(getButton("Background service").textContent).toContain("after you sign in");

      await act(async () => getButton("Background service").click());
      expect(getButton("Background service").getAttribute("aria-pressed")).toBe("true");
      await waitForText(() => browser.document.querySelector('[role="alert"]')?.textContent ?? "",
        "Could not update whether the local Agent Daemon starts when you sign in.");
      expect(browser.document.body.textContent).not.toContain("raw failure");
      await act(async () => getButton("Try again").click());
      await waitForSettingsElement(browser, '#autostart ~ * button:not([disabled])');
      await act(async () => getButton("Manual").click());
      expect(getButton("Manual").getAttribute("aria-pressed")).toBe("true");
      expect(browser.document.querySelector('[role="alert"]')).toBeNull();
      expect(writes).toEqual([
        { mode: "background", connectionGeneration: "0" },
        { mode: "background", connectionGeneration: "0" },
        { mode: "manual", connectionGeneration: "0" },
      ]);
    }, <LocalGeneral />);
  } finally {
    restore();
  }
});

test("the open Conversation and composer follow a language change", async () => {
  await withDesktop(async (browser, start) => {
    const bot = { id: "bot", name: "Proofreader", duties: null, allowAutonomousTaskCreation: true };
    await start(["en"], <AgentConversationView bot={bot} scope={remoteScope} feed={createConversationFeed()} target={undefined}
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

test("a rejected message identifies the composer field in the Display Language", async () => {
  const serviceUrl = "https://composer.example";
  const restoreNative = installNativeFixture({
    protocol: { version: 9, minDaemonVersion: 9 },
    baseUrl: serviceUrl,
  });
  const bot = { id: "bot", name: "Proofreader", duties: null, allowAutonomousTaskCreation: true };
  const message = "message text must be nonempty";
  const fetcher = spyOn(globalThis, "fetch")
    .mockResolvedValueOnce(Response.json(daemonHealth))
    .mockResolvedValueOnce(Response.json({ bot, cursor: "0", hasEarlier: false, unsettled: [], work: [], provisional: [], items: [] }))
    .mockResolvedValueOnce(new Response(new ReadableStream(), { headers: { "Content-Type": "text/event-stream" } }))
    .mockResolvedValueOnce(Response.json({ code: "message_text_required", field: "text", message }, { status: 400 }));
  try {
    await withDesktop(async (browser, start) => {
      const feed = createConversationFeed();
      feed.draft = "Check this file.";
      await start(["ja"], <AgentConversationView bot={bot} scope={{ expectedOrigin: serviceUrl, connectionGeneration: "0" }} feed={feed} target={undefined}
        onMissing={() => {}} onScheduledTasksChanged={() => {}} />);
      const { document } = browser;
      const composer = document.querySelector('form[aria-label="メッセージ作成"]')!;
      await act(async () => composer.dispatchEvent(new browser.Event("submit", { bubbles: true, cancelable: true })));
      const textarea = composer.querySelector("textarea")!;
      expect(textarea.getAttribute("aria-invalid")).toBe("true");
      const description = document.getElementById(textarea.getAttribute("aria-describedby")!);
      expect(description?.textContent).toBe("メッセージを入力してから送信してください。");
      expect(composer.textContent).not.toContain(message);
    });
  } finally {
    fetcher.mockRestore();
    restoreNative();
  }
});

test("a stored Turn failure follows the Display Language of the open Conversation", async () => {
  await withDesktop(async (browser, start) => {
    const bot = { id: "bot", name: "Proofreader", duties: null, allowAutonomousTaskCreation: true };
    const feed = createConversationFeed();
    const message = { id: 1, role: "user", text: "Check this draft." } as const;
    const problem = { code: "turn_provider_rate_limited", message: "Operator diagnostic from the stored Turn" } as const;
    reconcileConversationSnapshot(feed, { bot, cursor: "1", hasEarlier: false, unsettled: [], work: [], provisional: [], activityStatus: null, nativeDesktopConsentPending: false, items: [
      { kind: "message", position: "1", settled: true, message, work: { messageId: message.id, status: "failed", problem } },
    ] });
    await start(["en"], <AgentConversationView bot={bot} scope={remoteScope} feed={feed} target={undefined}
      onMissing={() => {}} onScheduledTasksChanged={() => {}} />);
    const timeline = browser.document.querySelector('[role="region"][aria-label="Conversation Timeline"]')!;
    const english = "The model provider is receiving too many requests. Wait a moment before trying again.";
    expect(timeline.querySelector('[role="alert"] span')?.textContent).toBe(english);

    await chooseLanguage(browser, "日本語");
    expect(timeline.querySelector('[role="alert"] span')?.textContent)
      .toBe("モデルプロバイダーへのリクエストが多すぎます。しばらく待ってから再試行してください。");
  });
});

test("Conversation translates attachment, Activity Status, and card controls while preserving their content", async () => {
  await withDesktop(async (browser, start) => {
    const bot = { id: "bot", name: "Proofreader", duties: null, allowAutonomousTaskCreation: true, avatar: metheusAvatar };
    const card: BotCardPart = { kind: "bot_card", id: "date_card", summary: "Schedule proofing", catalogVersion: 1, revision: 1,
      responses: [{ componentId: "confirm", groupId: "schedule", fieldIds: ["when", "deadline"], blocking: true, lifetime: "single_use" }], messages: [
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
    reconcileConversationSnapshot(feed, { bot, cursor: "4", hasEarlier: false, unsettled: [], work: [{ messageId: 1, status: "running" }], provisional: [], activityStatus: null, nativeDesktopConsentPending: false, items: [
      { kind: "message", position: "1", settled: true, message: { id: 1, role: "user", text: "Check this file.", attachments: [
        { id: "draft", name: "draft.txt", mediaType: "text/plain", available: true },
      ] } },
      { kind: "message", position: "3", settled: false, message: { id: 3, role: "assistant", text: "Looks good to me.", cards: [card] },
        cardStates: [{ cardId: card.id, groupId: "schedule", outcome: "pending" }] },
      { kind: "message", position: "4", settled: false, message: { id: 4, role: "assistant", text: "One last question.", cards: [
        { kind: "question", id: "question", blocking: true, questions: [{ id: "note", kind: "text", required: false, prompt: "Any notes?" }] },
      ] }, cardStates: [{ cardId: "question", outcome: "pending" }] },
    ] });
    await start(["en"], <AgentConversationView bot={bot} scope={remoteScope} feed={feed} target={undefined}
      onMissing={() => {}} onScheduledTasksChanged={() => {}} />);
    const { document } = browser;
    expect(document.querySelector('button[aria-label="View draft.txt"]')).not.toBeNull();
    expect(document.querySelector('time[datetime="2027-03-15"]')?.textContent).toBe("March 15, 2027");

    await chooseLanguage(browser, "日本語");
    expect(document.querySelector('button[aria-label="draft.txt を表示"]') !== null).toBe(true);
    const status = document.querySelector('[data-slot="marker"][role="status"]')!;
    expect(status.textContent).toBe("処理中…");
    expect(avatarColors(status.querySelector('[data-slot="marker-icon"]')!, 16)).toContain(metheusAvatar.colors.flame);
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
  const daemon: LocalDaemonInfo = { baseUrl, paired: false, mode: "manual", managed: false };
  const client = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity } } });
  client.setQueryData(daemonQueries.protocol(remoteScope).queryKey, true);
  client.setQueryData(daemonQueries.bots(remoteScope).queryKey, []);
  client.setQueryData(daemonQueries.settings(remoteScope).queryKey, configuredSettings);
  const restoreNative = installNativeFixture({
    baseUrl, protocol: { version: 9, minDaemonVersion: 9 },
  });
  const fetcher = spyOn(globalThis, "fetch").mockRejectedValue(new TypeError("Offline"));
  try {
    initializeConnection(await daemonBootstrap());
    await withDesktop(async (browser, start) => {
      await start(["en"], <QueryClientProvider client={client}><TooltipProvider>
        <AgentDesktop daemon={daemon} paired baseUrl={baseUrl} />
      </TooltipProvider></QueryClientProvider>);
      expect(browser.document.querySelector('nav[aria-label="Bots"]')).not.toBeNull();

      await chooseLanguage(browser, "繁體中文");
      expect(browser.document.querySelector('nav[aria-label="Bot 清單"]') !== null).toBe(true);
      expect(browser.document.querySelector('button[aria-label="新增"]') !== null).toBe(true);
      expect(browser.document.querySelector('[data-sidebar="footer"] button[aria-label="設定"]') !== null).toBe(true);
      expect(browser.document.querySelector('[role="separator"][aria-label="側邊欄"]')).not.toBeNull();

      const add = await waitForSettingsElement(browser, 'button[aria-label="新增"]') as BrowserButton;
      await act(async () => add.click());
      const newBot = await waitForSettingsElement(browser, '[role="menuitem"]');
      expect(newBot.textContent.trim()).toBe("新增 Bot");
      await act(async () => (newBot as BrowserElement).click());
      const submit = await waitForSettingsElement(browser, '[role="dialog"] button[type="submit"]');
      await act(async () => (submit as BrowserElement).click());
      const name = await waitForSettingsElement(browser, '#bot-name[aria-invalid="true"]');
      expectFieldProblem(browser, name as unknown as Element, "請輸入 Bot 名稱。");

      const { setBotAction } = await import("../src/lib/appUiStore.ts");
      await act(async () => setBotAction(undefined));
      expect(browser.document.querySelector('[role="dialog"]')).toBeNull();
    });
  } finally {
    fetcher.mockRestore();
    restoreNative();
    client.clear();
  }
});

test("General labels the System option when unsupported OS languages fall back to English", async () => {
  await withDesktop(async (browser, start) => {
    await start(["fr-FR"]);
    expect(browser.document.documentElement.lang).toBe("en");
    expect(languageButtons(browser).map(button => button.textContent))
      .toEqual(["System (English)", "English", "简体中文", "繁體中文", "日本語"]);

    await chooseLanguage(browser, "日本語");
    expect(languageButtons(browser)[0]?.textContent).toBe("システム (English)");
  });
});

const baseUrl = "http://127.0.0.1:7322";
const scope = { expectedOrigin: baseUrl, connectionGeneration: "0" };
const unconfiguredSettings = {
  active: null, storedCredentials: { openai: false, anthropic: false }, writable: true,
} satisfies AgentSettings;
const configuredSettings = {
  ...unconfiguredSettings, active: { provider: "openai", model: "fixture-model", source: "saved" },
  storedCredentials: { openai: true, anthropic: false },
} satisfies AgentSettings;

function workspace() {
  const daemon: LocalDaemonInfo = { baseUrl, paired: false, mode: "manual", managed: false };
  return <TooltipProvider><AgentDesktop daemon={daemon} paired baseUrl={baseUrl} cacheAvailable={false} /></TooltipProvider>;
}

function changeInput(browser: Window, input: BrowserInput | BrowserTextarea, value: string) {
  const prototype = input instanceof browser.HTMLInputElement ? browser.HTMLInputElement.prototype : browser.HTMLTextAreaElement.prototype;
  Object.getOwnPropertyDescriptor(prototype, "value")!.set!.call(input, value);
  input.dispatchEvent(new browser.Event("input", { bubbles: true }));
}

async function newBotItem(browser: Window) {
  const add = await waitForSettingsElement(browser, 'button[aria-label="Add"]') as BrowserButton;
  await act(async () => add.click());
  const item = await waitForSettingsElement(browser, '[role="menuitem"]') as BrowserElement;
  expect(item.textContent.trim()).toBe("New Bot");
  return item;
}

async function dismissMenu(browser: Window, item: BrowserElement) {
  await act(async () => item.dispatchEvent(new browser.KeyboardEvent("keydown", { key: "Escape", bubbles: true })));
}

async function saveOpenAiProvider(browser: Window) {
  const add = browser.document.querySelector<BrowserButton>('button[aria-label="Add provider"]')!;
  await act(async () => add.click());
  const choice = [...browser.document.querySelectorAll<BrowserElement>('[role="menuitem"]')].find(item => item.textContent === "OpenAI")!;
  await act(async () => choice.click());
  const model = await waitForSettingsElement(browser, "#builtin-model") as BrowserInput;
  const key = browser.document.querySelector<BrowserInput>("#builtin-key")!;
  await act(async () => {
    changeInput(browser, model, "fixture-model");
    changeInput(browser, key, "fixture-key");
  });
  await act(async () => model.form!.querySelector<BrowserButton>('button[type="submit"]')!.click());
  await waitForSettingsElement(browser, 'button[aria-label="Edit OpenAI"]');
  const close = browser.document.querySelector<BrowserButton>('button[aria-label="Close Settings"]')!;
  await act(async () => close.click());
}

const providerSettingsAccess = [["writable", true], ["read-only", false]] as const;

test.each(providerSettingsAccess)("an empty workspace requires a Provider Configuration with %s Settings", async (_, writable) => {
  await withSettingsResponses({
    "/health": daemonHealth,
    "/bots": [],
    "/settings": { ...unconfiguredSettings, writable },
    "/settings/providers": { currentId: null, configurations: [] },
    "PUT /settings": configuredSettings,
  }, async (browser, start) => {
    initializeConnection(await daemonBootstrap());
    setUiConnectionGeneration("1");
    setUiConnectionGeneration("0");
    await start(["en"]);
    await waitForSettingsElement(browser, writable ? "#builtin-model" : 'main [data-slot="alert"]');
    const bypassLabel = writable ? "Skip for now" : "Continue";
    const bypass = [...browser.document.querySelectorAll("button")].find(button => button.textContent === bypassLabel);
    expect(bypass).toBeDefined();
    await act(async () => bypass!.click());
    const sidebarNewBot = await newBotItem(browser);
    await waitForSettingsElement(browser, 'main [data-slot="empty-title"]');
    expect(sidebarNewBot.getAttribute("aria-disabled")).toBe("true");
    expect(browser.document.querySelector('main [data-slot="empty-description"]')?.textContent)
      .toContain("Set up a Provider Configuration before creating a Bot.");
    await act(async () => sidebarNewBot.click());
    await dismissMenu(browser, sidebarNewBot);
    expect(browser.document.querySelector('[role="dialog"]')).toBeNull();

    const guidance = browser.document.querySelector('main [data-slot="empty-content"]')!;
    const configure = guidance.querySelector<BrowserButton>("button");
    if (!writable) {
      expect(configure).toBeNull();
      expect(guidance.textContent).toContain("Ask the Agent Daemon operator to set up a Provider Configuration.");
      return;
    }
    expect(configure?.textContent).toBe("Open Providers settings");
    await act(async () => { configure!.focus(); configure!.click(); });
    await waitForSettingsElement(browser, "#settings-providers");
    const close = browser.document.querySelector<BrowserElement>('button[aria-label="Close Settings"]')!;
    await act(async () => close.click());
    expect(browser.document.activeElement === configure).toBe(true);

    await act(async () => configure!.click());
    await waitForSettingsElement(browser, "#settings-providers");
    await saveOpenAiProvider(browser);
    const emptyNewBot = browser.document.querySelector<BrowserButton>('main [data-slot="empty-content"] button')!;
    expect(emptyNewBot.textContent?.trim()).toBe("New Bot");
    expect(browser.document.activeElement === emptyNewBot).toBe(true);
    expect((await newBotItem(browser)).getAttribute("aria-disabled")).not.toBe("true");
  }, workspace());
});

test("pending and failed Agent Settings refreshes preserve the last confirmed provider state", async () => {
  const refreshedSettings = Promise.withResolvers<AgentSettings>();
  const responses: Record<string, unknown> = {
    "/health": daemonHealth,
    "/bots": [],
    "/settings": configuredSettings,
  };
  await withSettingsResponses(responses, async (browser, start, client) => {
    initializeConnection(await daemonBootstrap());
    await start(["en"]);
    const newBot = await newBotItem(browser);
    responses["/settings"] = refreshedSettings.promise;
    await act(async () => { void client.invalidateQueries({ queryKey: daemonQueries.settings(scope).queryKey }); });
    expect(newBot.getAttribute("aria-disabled")).not.toBe("true");

    await act(async () => refreshedSettings.resolve(unconfiguredSettings));
    await waitForSettingsElement(browser, '[role="menuitem"]:first-child[aria-disabled="true"]');

    responses["/settings"] = new Response(null, { status: 503 });
    await act(async () => {
      await client.invalidateQueries({ queryKey: daemonQueries.settings(scope).queryKey });
      // The cache updates before React subscribers receive the failed refresh.
      await new Promise<void>(resolve => notifyManager.schedule(resolve));
    });
    expect(client.getQueryState(daemonQueries.settings(scope).queryKey)?.status).toBe("error");
    expect(newBot.getAttribute("aria-disabled")).toBe("true");
    expect(browser.document.querySelector('main [data-slot="empty-description"]')?.textContent)
      .toBe("Set up a Provider Configuration before creating a Bot.");
  }, workspace());
});

test.each(providerSettingsAccess)("an open New Bot dialog blocks creation after provider removal with %s Settings", async (_, writable) => {
  let botCreations = 0;
  const responses: Record<string, unknown> = {
    "/health": daemonHealth,
    "/bots": [],
    "/settings": configuredSettings,
    "/settings/providers": { currentId: null, configurations: [] },
    "PUT /settings": configuredSettings,
    "POST /bots": () => {
      botCreations++;
      return Response.json({ code: "provider_unconfigured" }, { status: 409 });
    },
  };
  await withSettingsResponses(responses, async (browser, start, client) => {
    initializeConnection(await daemonBootstrap());
    await start(["en"]);
    const newBot = await newBotItem(browser);
    await act(async () => newBot.click());
    const name = await waitForSettingsElement(browser, "#bot-name") as BrowserInput;
    const form = name.form!;
    const submit = form.querySelector<BrowserButton>('button[type="submit"]')!;
    await act(async () => changeInput(browser, name, "Proofreader"));
    expect(submit.disabled).toBe(false);

    responses["/settings"] = { ...unconfiguredSettings, writable };
    await act(async () => { await client.invalidateQueries({ queryKey: daemonQueries.settings(scope).queryKey }); });
    await waitForSettingsElement(browser, '[role="dialog"] button[type="submit"][disabled]');
    await act(async () => form.dispatchEvent(new browser.Event("submit", { bubbles: true, cancelable: true })));
    expect(botCreations).toBe(0);
    expect(submit.disabled).toBe(true);
    expect(name.value).toBe("Proofreader");
    const guidance = form.querySelector('[role="alert"]')!;
    expect(guidance.textContent).toContain("Set up a Provider Configuration before creating a Bot.");

    const configure = guidance.querySelector<BrowserButton>("button");
    if (writable) {
      expect(configure?.textContent).toBe("Open Providers settings");
      await act(async () => { configure!.focus(); configure!.click(); });
      await waitForSettingsElement(browser, "#settings-providers");
      const close = browser.document.querySelector<BrowserButton>('button[aria-label="Close Settings"]')!;
      await act(async () => close.dispatchEvent(new browser.KeyboardEvent("keydown", { key: "Escape", bubbles: true })));
      expect(browser.document.querySelector("#settings-providers")).toBeNull();
      expect(browser.document.activeElement === configure).toBe(true);
      expect(name.isConnected).toBe(true);

      await act(async () => configure!.click());
      await waitForSettingsElement(browser, "#settings-providers");
      await saveOpenAiProvider(browser);
      expect(submit.disabled).toBe(false);
      expect(name.value).toBe("Proofreader");
      expect(browser.document.activeElement === name).toBe(true);
    } else {
      expect(configure).toBeNull();
      expect(guidance.textContent).toContain("Ask the Agent Daemon operator to set up a Provider Configuration.");
    }
    const cancel = [...form.querySelectorAll("button")].find(button => button.textContent === "Cancel")!;
    await act(async () => cancel.click());
  }, workspace());
});

const planner = { id: "planner", name: "Planner", duties: null, allowAutonomousTaskCreation: true };
const plannerConversation = {
  bot: planner, cursor: "1", hasEarlier: false, unsettled: [], provisional: [],
  activityStatus: null, nativeDesktopConsentPending: false,
  work: [{ messageId: 1, status: "queued", reason: "provider_unconfigured" }],
  items: [{ kind: "message", position: "1", settled: false, message: { id: 1, role: "user", text: "Earlier message" } }],
} satisfies ConversationSnapshot;

function openEventStream() {
  return new Response(new ReadableStream(), { headers: { "content-type": "text/event-stream" } });
}

function draftFileTransfer(browser: Window, name: string) {
  return {
    types: ["Files"], dropEffect: "copy",
    files: [new browser.File(["Attachment contents"], name, { type: "text/plain" })],
  };
}

function dispatchFileDrag(browser: Window, target: BrowserElement, type: "drop" | "dragover", dataTransfer: ReturnType<typeof draftFileTransfer>) {
  const event = new browser.Event(type, { bubbles: true, cancelable: true });
  Object.defineProperty(event, "dataTransfer", { value: dataTransfer });
  target.dispatchEvent(event);
  return event;
}

test.each(providerSettingsAccess)("provider removal preserves the Conversation draft and queued work with %s Settings", async (_, writable) => {
  const sent: unknown[] = [];
  const responses: Record<string, unknown> = {
    "/health": daemonHealth,
    "/bots": [planner],
    "/bots/planner": plannerConversation,
    "/bots/planner/events": openEventStream,
    "/conversations/events": openEventStream,
    "/bots/planner/credential-requests": [],
    "/settings": configuredSettings,
    "/settings/providers": { currentId: null, configurations: [] },
    "PUT /settings": configuredSettings,
    "POST /bots/planner/messages": (options?: RequestInit) => {
      sent.push(JSON.parse(String(options?.body)));
      return new Response(null, { status: 204 });
    },
  };
  await withSettingsResponses(responses, async (browser, start, client) => {
    initializeConnection(await daemonBootstrap());
    await start(["en"]);
    const message = await waitForSettingsElement(browser, 'textarea[aria-label="Message"]:not([disabled])') as BrowserTextarea;
    const composer = message.form!;
    const send = composer.querySelector<BrowserButton>('button[aria-label="Send message"]')!;
    const attach = composer.querySelector<BrowserButton>('button[aria-label="Attach files"]')!;
    const picker = composer.querySelector<BrowserInput>('input[type="file"]')!;
    await act(async () => {
      changeInput(browser, message, "Unsent plan");
      dispatchFileDrag(browser, composer, "drop", draftFileTransfer(browser, "draft.txt"));
    });
    expect(composer.textContent).toContain("draft.txt");
    expect(send.disabled).toBe(false);

    responses["/settings"] = { ...unconfiguredSettings, writable };
    await act(async () => { await client.invalidateQueries({ queryKey: daemonQueries.settings(scope).queryKey }); });
    await waitForSettingsElement(browser, 'textarea[aria-label="Message"][disabled]');
    expect(message.disabled).toBe(true);
    expect(send.disabled).toBe(true);
    expect(attach.disabled).toBe(true);
    expect(picker.disabled).toBe(true);
    const pressEnter = () => message.dispatchEvent(new browser.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    const transfer = draftFileTransfer(browser, "blocked-drop.txt");
    await act(async () => {
      send.click();
      pressEnter();
      composer.dispatchEvent(new browser.Event("submit", { bubbles: true, cancelable: true }));
      const dragOver = dispatchFileDrag(browser, composer, "dragover", transfer);
      expect(dragOver.defaultPrevented).toBe(true);
      dispatchFileDrag(browser, composer, "drop", transfer);
      Object.defineProperty(picker, "files", { configurable: true, value: draftFileTransfer(browser, "blocked-picker.txt").files });
      picker.dispatchEvent(new browser.Event("change", { bubbles: true }));
    });
    expect(transfer.dropEffect).toBe("none");
    expect(sent).toEqual([]);
    expect(message.value).toBe("Unsent plan");
    expect(composer.textContent).toContain("draft.txt");
    expect(composer.textContent).not.toContain("blocked-drop.txt");
    expect(composer.textContent).not.toContain("blocked-picker.txt");
    const conversation = browser.document.querySelector('section[aria-label="Conversation with Planner"]')!;
    expect(conversation.textContent).toContain("Set up a provider and choose a model to continue.");
    const guidance = composer.previousElementSibling!;
    expect(guidance.getAttribute("role")).toBe("alert");
    expect(guidance.textContent).toContain("Set up a Provider Configuration before sending messages.");
    const configure = guidance.querySelector<BrowserButton>("button");
    if (!writable) {
      expect(configure).toBeNull();
      expect(guidance.textContent).toContain("Ask the Agent Daemon operator to set up a Provider Configuration.");
      return;
    }
    expect(configure?.textContent).toBe("Open Providers settings");
    await act(async () => configure!.click());
    await waitForSettingsElement(browser, "#settings-providers");
    await saveOpenAiProvider(browser);
    expect(browser.document.activeElement === message).toBe(true);
    expect(send.disabled).toBe(false);
    expect(attach.disabled).toBe(false);
    expect(guidance.isConnected).toBe(false);
    expect(picker.accept.split(",")).toEqual(expect.arrayContaining([".pdf", ".docx", ".xlsx", ".xls", ".ods", ".png", ".txt"]));
    await act(async () => {
      Object.defineProperty(picker, "files", { value: draftFileTransfer(browser, "plan.pdf").files });
      picker.dispatchEvent(new browser.Event("change", { bubbles: true }));
    });
    const dropped = crypto.randomUUID();
    const picked = crypto.randomUUID();
    const paused = Promise.withResolvers<Awaited<ReturnType<typeof commands.uploadDaemonAttachment>>>();
    const upload = spyOn(commands, "uploadDaemonAttachment").mockReturnValueOnce(paused.promise).mockImplementation(async (_, request) => ({
      status: "ok", data: { connectionGeneration: scope.connectionGeneration, status: 200, outcome: { kind: "success", value: {
        asset_id: request.filename === "draft.txt" ? dropped : picked, document_id: null,
        filename: request.filename, byte_size: request.byteSize, media_type: "application/octet-stream",
      } } },
    }));
    try {
      await act(async () => pressEnter());
      const cancel = composer.querySelector<BrowserButton>('button[aria-label="Cancel"]');
      expect(cancel).not.toBeNull();
      await act(async () => {
        cancel!.click();
        paused.reject(new Error("Cancelled"));
      });
      expect(sent).toEqual([]);
      expect(message.value).toBe("Unsent plan");
      expect(composer.textContent).toContain("plan.pdf");
      await act(async () => pressEnter());
      await waitForSettingsElement(browser, 'textarea[aria-label="Message"]:not([disabled])');
      expect(upload.mock.calls.slice(1).map(([, request]) => [request.target, request.filename])).toEqual([["chat", "draft.txt"], ["chat", "plan.pdf"]]);
      expect(sent).toEqual([expect.objectContaining({
        text: "Unsent plan",
        attachments: [{ type: "reference", id: dropped }, { type: "reference", id: picked }],
      })]);
    } finally {
      upload.mockRestore();
    }
  }, workspace());
});

async function withSettingsResponses(
  responses: Record<string, unknown>,
  run: (browser: Window, start: StartDesktop, client: QueryClient) => Promise<void>,
  view: ReactNode,
  version = 9,
) {
  const restoreNative = installNativeFixture({
    protocol: { version, minDaemonVersion: 9 },
    baseUrl,
  });
  const fetcher = spyOn(globalThis, "fetch").mockImplementation((async (input, options) => {
    const { pathname, searchParams } = new URL(String(input));
    const route = options?.method ? `${options.method} ${pathname}` : pathname;
    if (!Object.hasOwn(responses, route)) throw new Error(`Unexpected daemon request ${route}`);
    const entry = responses[route];
    const response = await (typeof entry === "function" ? entry(options, searchParams) : entry);
    return response instanceof Response ? response : Response.json(response);
  }) as typeof fetch);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  try {
    await withDesktop((browser, start) => run(browser, start, client), <QueryClientProvider client={client}>{view}</QueryClientProvider>);
  } finally {
    client.clear();
    fetcher.mockRestore();
    restoreNative();
  }
}

async function waitForSettingsElement(browser: Window, selector: string) {
  const deadline = performance.now() + 1000;
  do {
    const element = browser.document.querySelector(selector);
    if (element) return element;
    await act(async () => { await Bun.sleep(1); });
  } while (performance.now() < deadline);
  throw new Error(`Settings did not render ${selector}`);
}

test("programmatic Settings navigation opens Providers and restores focus when closed", async () => {
  const { openSettings } = await import("../src/lib/appUiStore.ts");
  function Settings() {
    const settings = useSettingsDialog();
    return <SidebarProvider>
      <button id="open-provider-settings" onClick={() => openSettings("providers")}>Configure provider</button>
      <SettingsDialog scope={scope} local={local} settings={settings} returnFocus={() => null} />
    </SidebarProvider>;
  }

  await withSettingsResponses({
    "/settings": { active: null, storedCredentials: {}, writable: true },
    "/settings/providers": { currentId: null, configurations: [] },
  }, async (browser, start) => {
    await start(["en"]);
    const trigger = browser.document.querySelector<BrowserElement>("#open-provider-settings")!;
    await act(async () => { trigger.focus(); trigger.click(); });
    await waitForSettingsElement(browser, '#settings-providers');
    const close = browser.document.querySelector<BrowserElement>('button[aria-label="Close Settings"]')!;
    await act(async () => close.click());
    expect(browser.document.querySelector('[role="dialog"]')).toBeNull();
    expect(browser.document.activeElement).toBe(trigger);
  }, <Settings />);
});

test("Settings search shows results for a localized section title and an English keyword", async () => {
  function Settings() {
    const settings = useSettingsDialog();
    return <SidebarProvider>
      <SettingsDialog scope={scope} local={local} settings={settings} returnFocus={() => null} />
    </SidebarProvider>;
  }

  await withDesktop(async (browser, start) => {
    browser.location.hash = "#/settings/general";
    await start(["ja-JP"]);
    const search = browser.document.querySelector<BrowserInput>('input[aria-label="設定を検索"]')!;
    const setValue = Object.getOwnPropertyDescriptor(browser.HTMLInputElement.prototype, "value")!.set!;
    const searchFor = (query: string) => act(async () => {
      setValue.call(search, query);
      search.dispatchEvent(new browser.Event("input", { bubbles: true }));
    });
    const resultLabels = () => [...browser.document.querySelectorAll('nav[aria-label="設定の検索結果"] button')]
      .map(button => button.getAttribute("aria-label"));

    await searchFor("一般");
    expect(resultLabels()).toContain("表示言語、一般");

    await searchFor("API key");
    expect(resultLabels()).toEqual(["プロバイダー設定、プロバイダー"]);
  }, <Settings />).finally(closeSettings);
});

test("the Credential Vault formats the last-used date in the Display Language", async () => {
  const lastUsedAt = new Date(2026, 10, 23, 13, 14, 15).toISOString();
  const credential: VaultCredential = {
    handle: "vault:login", name: "Work account", description: null, kind: "login", revision: 1, allowedHosts: ["work.example"],
    requireApprovalOnUse: false, allowInQuery: false, fields: [], createdAt: lastUsedAt, updatedAt: lastUsedAt, lastUsedAt,
  };
  await withSettingsResponses({ "/settings/credential-vault": [credential] }, async (browser, start) => {
    await start(["ja-JP"]);
    const time = await waitForSettingsElement(browser, "time");
    expect(time.getAttribute("datetime")).toBe(lastUsedAt);
    expect(time.textContent).toBe("最終使用日時 2026/11/23 13:14:15");
    expect(browser.document.querySelector("h2")?.textContent).toBe("認証情報保管庫");
    expect(browser.document.body.textContent).toContain("Work account");
  }, <CredentialVault scope={scope} />);
});

test("sidebar, floating trigger, drawer and picker avatars react locally to hovering, tracking and pressing", async () => {
  const bot = { ...planner, avatar: metheusAvatar };
  const other = { ...bot, id: "writer", name: "Writer" };
  const daemon: LocalDaemonInfo = { baseUrl, paired: false, mode: "manual", managed: false };
  await withSettingsResponses({
    "/health": daemonHealth,
    "/bots": [bot, other],
    "/bots/planner/scheduled-tasks": { plans: [], failures: [] },
    "/bots/planner": { ...plannerConversation, bot, work: [], items: [] },
    "/bots/planner/events": openEventStream,
    "/conversations/events": openEventStream,
    "/bots/planner/credential-requests": [],
    "/settings": configuredSettings,
  }, async (browser, start) => {
    showAvatars();
    // Sample the same animation time so blinking and breathing cannot satisfy the assertions.
    let time: number | undefined;
    const request = globalThis.requestAnimationFrame;
    globalThis.requestAnimationFrame = callback => request(now => callback(time ?? now));
    initializeConnection(await daemonBootstrap());
    await start(["en"], <BotAvatarPicker draft={metheusAvatar} disabled={false} onChange={() => {}} />);
    await waitForSettingsElement(browser, 'textarea[aria-label="Message"]:not([disabled])');
    time = performance.now() + 500;
    await new Promise(requestAnimationFrame);
    const checkInteraction = async (selector: string) => {
      const svg = browser.document.querySelector(`${selector} [data-part]`)!.closest("svg")!;
      const size = Number(svg.getAttribute("width"));
      svg.getBoundingClientRect = () => new browser.DOMRect(0, 0, size, size);
      const fire = async (type: string, x = size / 2) => {
        svg.dispatchEvent(new browser.PointerEvent(type, { pointerType: "mouse", clientX: x, clientY: size / 2 }));
        await new Promise(requestAnimationFrame);
        return svg.innerHTML;
      };
      const before = svg.innerHTML;
      const hover = await fire("pointerenter");
      expect(hover, selector).not.toBe(before);
      const left = await fire("pointermove", 2);
      const right = await fire("pointermove", size - 2);
      expect(right, selector).not.toBe(left);
      expect(await fire("pointerdown", size - 2), selector).not.toBe(right);
      expect(await fire("pointerup", size - 2), selector).toBe(right);
      expect(await fire("pointerleave"), selector).toBe(before);
    };
    for (const selector of ['nav [aria-label="Planner"]', 'nav [aria-label="Writer"]', 'h1 button', '[role="img"]']) {
      await checkInteraction(selector);
    }
    await act(async () => browser.document.querySelector<BrowserButton>("h1 button")!.click());
    try {
      await new Promise(requestAnimationFrame);
      await checkInteraction('#scheduled-tasks button[aria-label="Edit avatar"]');
    } finally {
      await act(async () => browser.document.querySelector<BrowserButton>('button[aria-label="Close drawer"]')!.click());
    }
  }, <TooltipProvider><AgentDesktop daemon={daemon} paired baseUrl={baseUrl} /></TooltipProvider>);
});

test("the empty mobile workspace keeps its title accessible and returns Settings focus to the floating sidebar toggle", async () => {
  await withSettingsResponses({
    "/health": daemonHealth,
    "/bots": [],
    "/settings": configuredSettings,
  }, async (browser, start) => {
    browser.happyDOM.setInnerWidth(390);
    initializeConnection(await daemonBootstrap());
    await start(["en"]);
    await waitForSettingsElement(browser, 'main [data-slot="empty-title"]');
    expect(browser.document.querySelector("main h1.sr-only")?.textContent).toBe("Bots");
    expect(browser.document.querySelector("main header, main h1 button")).toBeNull();
    expect(browser.document.querySelector('[data-slot="resizable-handle"]')).toBeNull();
    const toggle = browser.document.querySelector<BrowserButton>('main button[aria-label="Toggle Sidebar"]')!;
    await act(async () => toggle.click());
    const settings = await waitForSettingsElement(browser, 'button[aria-label="Settings"]') as BrowserButton;
    await act(async () => settings.click());
    const close = await waitForSettingsElement(browser, 'button[aria-label="Close Settings"]') as BrowserButton;
    await act(async () => close.click());
    expect(browser.document.activeElement).toBe(toggle);

    const content = browser.document.querySelector('main [data-slot="empty-title"]');
    await act(async () => {
      // Happy DOM records the initial media query match on its first resize event.
      browser.dispatchEvent(new browser.Event("resize"));
      browser.happyDOM.setInnerWidth(1024);
    });
    expect(browser.document.querySelector('[role="separator"][aria-label="Sidebar"]')).not.toBeNull();
    expect(browser.document.querySelector('main [data-slot="empty-title"]')).toBe(content);
  }, workspace());
});

const libraryFile = {
  document_id: "doc", document_revision: 1, asset_id: "asset", title: "notes.txt", filename: "notes.txt",
  media_type: "text/plain", kind: "file", source_status: "available", parse_status: "pending",
  created_at: 1, created_local: "2026-04-01T09:00:00Z", available_actions: ["preview", "open", "remove"],
};
const libraryPage = { bot_id: "planner", library_revision: 1, local_now: "2026-04-01T10:00:00Z", next_cursor: null, items: [libraryFile] };

const scan = { ...libraryFile, storage_mode: "private_asset", media_type: "application/pdf", title: "Scan", filename: "bill.pdf",
  available_actions: ["preview", "transcribe"], parse_status: "needs_ocr", ocr_status: "unavailable" };
const scanPath = "/bots/planner/library/doc/transcription";
const scanStatus = { document_revision: 1, total_pages: 27, completed_pages: [1], active_requests: [] };
const scanPlan = { bot_id: "planner", document_id: "doc", document_revision: 1, filename: "bill.pdf", total_pages: 27,
  selected_pages: [1, 2, 3], send_pages: [2, 3], cached_pages: [1, 24], retry_pages: [2], max_tokens: 5000, remaining_tokens: 75000,
  document_page_limit: 43, model: "Vision Z", provider: "North (https://north.example)" };

function buttonText(browser: Window, label: string) {
  const button = Array.from(browser.document.querySelectorAll<BrowserButton>("button")).find(b => b.textContent === label);
  if (!button) throw new Error(`Missing button ${label}`);
  return button;
}

test.each([
  ["en", "Transcribe Scan", "Cancel request pending", "Request approval", "Transcription unavailable"],
  ["zh-Hans", "转录「Scan」", "取消请求 pending", "请求审批", "暂时无法转录"],
  ["zh-Hant", "轉錄「Scan」", "取消要求 pending", "請求核准", "目前無法轉錄"],
  ["ja", "「Scan」を文字起こし", "リクエスト pending をキャンセル", "承認をリクエスト", "文字起こしを利用できません"],
] as const)("%s can cancel before approval and cannot request transcription when planning fails", async (locale, title, cancel, request, error) => {
  let active = true;
  const requests: string[] = [];
  await withSettingsResponses({
    "/bots/planner/library": { ...libraryPage, items: [{ ...scan, media_type: "image/png", kind: "image" }] },
    [scanPath]: () => ({ ...scanStatus, total_pages: 1, completed_pages: [], active_requests: active ? ["pending"] : [] }),
    [`DELETE ${scanPath}/pending`]: () => { active = false; return new Response(null, { status: 204 }); },
    [`POST ${scanPath}/plan`]: () => Response.json({ code: "request_invalid", message: "unconfigured" }, { status: 409 }),
    [`POST ${scanPath}`]: () => requests.push("requested"),
  }, async (browser, start) => {
    initializeConnection(await daemonBootstrap());
    await start([locale]);
    const text = () => browser.document.body.textContent;
    const open = await waitForSettingsElement(browser, `button[aria-label="${title}"]`) as BrowserButton;
    await act(async () => open.click());
    await waitForText(text, cancel);
    await act(async () => buttonText(browser, cancel).click());
    await waitForText(text, error);
    expect(active).toBe(false);
    expect(text()).not.toContain(request);
    expect(text()).not.toContain("unconfigured");
    expect(requests).toEqual([]);
  }, <BotLibrary scope={scope} botId="planner" />, 20);
});

test("a held Library request uses the live approval plan and refreshes the published title and badge after failed local OCR", async () => {
  const request = Promise.withResolvers<unknown>();
  let stream!: ReadableStreamDefaultController<Uint8Array>;
  let started = 0;
  let published = false;
  const status = () => ({ document_revision: 1, total_pages: 3, completed_pages: published ? [1, 2, 3] : [1],
    active_requests: started && !published ? ["live"] : [] });
  const event = (allowed: boolean) => {
    const approval = { id: "live", bot: "planner", botName: "Planner", tool: "library_transcribe", status: allowed ? "allowed" : "pending",
      target: "Vision endpoint", operation: "", reason: "Ask", display: { kind: "library_transcription", plan: { ...scanPlan, total_pages: 3, model: "New model" } } };
    const data = { kind: "approval", position: "2", settled: allowed, approval };
    stream.enqueue(new TextEncoder().encode(`id: ${allowed ? 3 : 2}\nevent: item\ndata: ${JSON.stringify(data)}\n\n`));
  };
  await withSettingsResponses({
    "/health": daemonHealth, "/bots": [planner], "/settings": configuredSettings,
    "/bots/planner": { ...plannerConversation, work: [] }, "/bots/planner/credential-requests": [],
    "/bots/planner/scheduled-tasks": { plans: [], failures: [] }, "/conversations/events": openEventStream,
    "/bots/planner/events": () => new Response(new ReadableStream<Uint8Array>({ start(controller) { stream = controller; } }),
      { headers: { "content-type": "text/event-stream" } }),
    "/bots/planner/library": () => ({ ...libraryPage, library_revision: published ? 2 : 1, items: [{ ...scan, ocr_status: "failed",
      title: published ? "Hotel invoice" : "Scan", parse_status: published ? "ready" : "needs_ocr" }] }),
    [scanPath]: status,
    [`POST ${scanPath}/plan`]: () => ({ ...scanPlan, total_pages: 3, ...(published && { send_pages: [], cached_pages: [1, 2, 3], retry_pages: [], max_tokens: 0 }) }),
    [`POST ${scanPath}`]: () => { started++; event(false); return request.promise; },
    "POST /bots/planner/approvals/live": (options: RequestInit) => {
      published = JSON.parse(String(options.body)).decision === "approve";
      event(true);
      request.resolve(status());
      return new Response(null, { status: 204 });
    },
  }, async (browser, start, client) => {
    initializeConnection(await daemonBootstrap());
    await start(["en"]);
    const text = () => browser.document.body.textContent;
    const details = await waitForSettingsElement(browser, 'button[aria-label="Bot details"]') as BrowserButton;
    await act(async () => details.click());
    const drawer = await waitForSettingsElement(browser, "#scheduled-tasks");
    await act(async () => drawer.querySelectorAll<BrowserButton>('[role="tab"]')[1]!.click());
    const action = await waitForSettingsElement(browser, 'button[aria-label="Transcribe Scan"]') as BrowserButton;
    await act(async () => action.click());
    await waitForText(text, "Vision Z");
    await act(async () => buttonText(browser, "Whole file").click());
    await waitForText(text, "Request approval");
    await act(async () => buttonText(browser, "Request approval").click());
    await act(async () => { await refreshBotLibraries(client, scope); });
    const dialog = browser.document.querySelector('[role="dialog"]')!;
    await waitForText(() => dialog.textContent, "New model");
    expect(dialog.textContent).not.toContain("Vision Z");
    expect(published).toBe(false);
    await act(async () => buttonText(browser, "Approve once").click());
    await waitForText(() => drawer.textContent, "Hotel invoice");
    expect(drawer.querySelector('[role="listitem"] [data-slot="badge"]')?.textContent).toBe("Ready");
    await waitForText(() => dialog.textContent, "Send 0 page images");
    expect(started).toBe(1);
  }, workspace(), 20).finally(() => { request.resolve(status()); closeBotDetails(); });
});

test("the drawer reuses one pending Conversation approval and can stop a paired desktop’s request", async () => {
  const decisions: unknown[] = [];
  const approval = { id: "remote", bot: "planner", botName: "Planner", tool: "library_transcribe", status: "pending",
    target: "Vision endpoint", operation: "", reason: "Ask", display: { kind: "library_transcription", plan: scanPlan } };
  let active = true;
  await withSettingsResponses({
    "/health": daemonHealth, "/bots": [planner], "/settings": configuredSettings,
    "/bots/planner": { ...plannerConversation, work: [], items: [{ kind: "approval", position: "1", settled: false, approval }] },
    "/bots/planner/scheduled-tasks": { plans: [], failures: [] }, "/bots/planner/credential-requests": [],
    "/conversations/events": openEventStream, "/bots/planner/events": openEventStream,
    "/bots/planner/library": { ...libraryPage, items: [scan] },
    [scanPath]: () => ({ ...scanStatus, active_requests: active ? ["remote"] : [], completed_pages: active ? [1] : [1, 2] }),
    [`POST ${scanPath}/plan`]: { ...scanPlan, cached_pages: [1, 2], send_pages: [3] },
    "POST /bots/planner/approvals/remote": (options: RequestInit) => {
      decisions.push(JSON.parse(String(options.body)));
      return new Response(null, { status: 204 });
    },
    [`DELETE ${scanPath}/remote`]: () => { active = false; return new Response(null, { status: 204 }); },
  }, async (browser, start) => {
    initializeConnection(await daemonBootstrap());
    await start(["en"]);
    const text = () => browser.document.body.textContent;
    await waitForText(text, "Approve once");
    const details = await waitForSettingsElement(browser, 'button[aria-label="Bot details"]') as BrowserButton;
    await act(async () => details.click());
    const drawer = await waitForSettingsElement(browser, "#scheduled-tasks");
    await act(async () => drawer.querySelectorAll<BrowserButton>('[role="tab"]')[1]!.click());
    const action = await waitForSettingsElement(browser, 'button[aria-label="Transcribe Scan"]') as BrowserButton;
    await act(async () => action.click());
    await waitForText(text, "Cancel request remote");
    const dialog = browser.document.querySelector('[role="dialog"]')!;
    expect(dialog.textContent).toContain("Vision Z");
    expect(dialog.textContent).toContain("Approve once");
    expect(text().split("Approve once")).toHaveLength(2);
    expect(decisions).toEqual([]);
    await act(async () => buttonText(browser, "Approve once").click());
    expect(decisions).toEqual([{ decision: "approve" }]);
    await act(async () => buttonText(browser, "Cancel request remote").click());
    await waitForText(text, "2 of 27 pages");
    expect(active).toBe(false);
    expect(dialog.textContent).not.toContain("Cancel request");
  }, workspace(), 20).finally(() => closeBotDetails());
});

test.each([
  { entry: "drawer", search: false }, { entry: "preview", search: false },
  { entry: "drawer", search: true }, { entry: "preview", search: true },
])("$entry retains cancellation while a replacement model publishes page one (search $search)", async ({ entry, search }) => {
  let revision = 1;
  let active = !search;
  const request = Promise.withResolvers<Response>();
  const preview = spyOn(commands, "previewDaemonAttachment").mockResolvedValue({ status: "ok", data: {
    connectionGeneration: "0", status: 200, outcome: { kind: "success", value: { contentType: "image/png", bytes: [65] } },
  } });
  const item = () => ({ ...scan, document_revision: revision });
  try {
    await withSettingsResponses({
      "/bots/planner/library": () => ({ ...libraryPage, items: search ? [] : [item()] }),
      "POST /bots/planner/library/search": () => ({ ...libraryPage, library_revision: revision, items: revision === 1 ? [item()] : [] }),
      "/bots/planner/library/doc": () => ({ bot_id: "planner", item: item() }),
      [scanPath]: () => ({ ...scanStatus, completed_pages: revision === 1 ? [1] : [1, 2, 3], document_revision: revision, active_requests: active ? ["model-b"] : [] }),
      [`POST ${scanPath}/plan`]: { ...scanPlan, send_pages: [1, 2, 3], cached_pages: [] },
      [`POST ${scanPath}`]: () => { active = true; return request.promise; },
      [`DELETE ${scanPath}/model-b`]: () => {
        active = false;
        request.resolve(new Response(null, { status: 409 }));
        return new Response(null, { status: 204 });
      },
    }, async (browser, start, client) => {
      initializeConnection(await daemonBootstrap());
      await start(["en"]);
      const text = () => browser.document.body.textContent;
      if (search) {
        const field = await waitForSettingsElement(browser, 'input[type="search"]') as BrowserInput;
        await act(async () => changeInput(browser, field, "old model term"));
      }
      const trigger = await waitForSettingsElement(browser, entry === "preview" ? 'button[title="Scan"]' : 'button[aria-label="Transcribe Scan"]') as BrowserButton;
      await act(async () => trigger.click());
      if (entry === "preview") {
        await waitForText(text, "Transcribe");
        await act(async () => buttonText(browser, "Transcribe").click());
      }
      if (search) {
        await waitForText(text, "Request approval");
        await act(async () => buttonText(browser, "Page or range").click());
        const range = browser.document.querySelector<BrowserInput>('input[placeholder="4, 6-8"]')!;
        await act(async () => changeInput(browser, range, "1-3"));
        await waitForText(text, "Request approval");
        await act(async () => buttonText(browser, "Request approval").click());
        await act(async () => { await refreshBotLibraries(client, scope); });
      }
      await waitForText(text, "Cancel request model-b");
      const cancel = buttonText(browser, "Cancel request model-b");
      await act(async () => cancel.focus());
      revision++;
      await act(async () => { await refreshBotLibraries(client, scope); });
      if (search) await waitForText(text, "No matching items.");
      await waitForText(text, "3 of 27 pages");
      expect(browser.document.activeElement).toBe(cancel);
      await act(async () => buttonText(browser, "Cancel request model-b").click());
      expect(active).toBe(false);
      await waitForText(text, "This source has changed");
      expect(text()).not.toContain("Request approval");
    }, <BotLibrary scope={scope} botId="planner" />, 20);
  } finally { request.resolve(new Response(null, { status: 409 })); preview.mockRestore(); }
});

test("paired removal revokes both the open preview and its transcription controls", async () => {
  let removed = false;
  const gone = () => Response.json({ code: "library_document_not_found", message: "removed" }, { status: 404 });
  const preview = spyOn(commands, "previewDaemonAttachment").mockResolvedValue({ status: "ok", data: {
    connectionGeneration: "0", status: 200, outcome: { kind: "success", value: { contentType: "image/png", bytes: [65] } },
  } });
  try {
    await withSettingsResponses({
      "/bots/planner/library": () => ({ ...libraryPage, items: removed ? [] : [scan] }),
      "/bots/planner/library/doc": () => removed ? gone() : { bot_id: "planner", item: scan },
      [scanPath]: () => removed ? gone() : { ...scanStatus, active_requests: ["remote"] },
    }, async (browser, start, client) => {
      initializeConnection(await daemonBootstrap());
      await start(["en"]);
      const text = () => browser.document.body.textContent;
      const trigger = await waitForSettingsElement(browser, 'button[title="Scan"]') as BrowserButton;
      await act(async () => trigger.click());
      await waitForText(text, "Transcribe");
      await act(async () => buttonText(browser, "Transcribe").click());
      await waitForText(text, "Cancel request remote");
      removed = true;
      await act(async () => { await refreshBotLibraries(client, scope); });
      await waitForText(text, "This source has changed");
      expect(text()).not.toContain("Cancel request");
      expect(text()).not.toContain("Request approval");
      expect(browser.document.querySelector('[role="dialog"] img')).toBeNull();
    }, <BotLibrary scope={scope} botId="planner" />, 20);
  } finally { preview.mockRestore(); }
});

test("only eligible Library actions plan remote pages, enforce one approval and recover from an uncertain dispatch", async () => {
  const plans: unknown[] = [];
  const requests: unknown[] = [];
  let stale = false;
  await withSettingsResponses({
    "/bots/planner/library": { ...libraryPage, items: [scan,
      { ...scan, document_id: "txt", media_type: "text/plain" }, { ...scan, document_id: "missing", source_status: "disconnected" },
      { ...scan, document_id: "link", storage_mode: "workspace_link" }, { ...scan, document_id: "no", available_actions: ["preview"] }] },
    [scanPath]: () => stale ? { ...scanStatus, document_revision: 2 } : { ...scanStatus, completed_pages: [1, 2, 3] },
    [`POST ${scanPath}/plan`]: (options: RequestInit) => {
      const input = JSON.parse(String(options.body));
      plans.push(input);
      return input.selection.kind === "pages" ? { ...scanPlan, selected_pages: input.selection.value, send_pages: input.selection.value, retry_pages: [] } : scanPlan;
    },
    [`POST ${scanPath}`]: (options: RequestInit) => {
      requests.push(JSON.parse(String(options.body)));
      return Response.json({ code: "request_invalid", message: "interrupted" }, { status: 409 });
    },
  }, async (browser, start, client) => {
    initializeConnection(await daemonBootstrap());
    await start(["en"]);
    const text = () => browser.document.body.textContent;
    await waitForText(text, "Scan");
    const buttons = browser.document.querySelectorAll<BrowserButton>('button[aria-label="Transcribe Scan"]');
    expect(buttons.length).toBe(1);
    expect(plans).toEqual([]);
    await act(async () => buttons[0]!.click());
    await waitForText(text, "Vision Z");
    for (const detail of ["North", "1, 2, 3", "(2, 3)", "Cached pages (1)", "5,000", "75,000", "43", "27", "20", "may cost extra"]) expect(text()).toContain(detail);
    expect(plans).toEqual([{ document_revision: 1, selection: { kind: "first" }, max_tokens: null }]);
    expect(text()).toContain("Select only missing pages");
    await act(async () => buttonText(browser, "Whole file").click());
    await waitForText(text, "Select up to 20 pages");
    expect(plans.length).toBe(1);
    await act(async () => buttonText(browser, "Page or range").click());
    const range = browser.document.querySelector<BrowserInput>('input[placeholder="4, 6-8"]')!;
    await act(async () => changeInput(browser, range, "3-23"));
    expect(text()).toContain("Select up to 20 pages");
    await act(async () => changeInput(browser, range, "4, 6-8"));
    await waitForText(text, "4, 6, 7, 8");
    expect(requests).toEqual([]);
    await act(async () => buttonText(browser, "Request approval").click());
    await waitForText(text, "Transcription interrupted");
    await act(async () => { await refreshBotLibraries(client, scope); });
    expect(requests).toEqual([{ document_revision: 1, selection: { kind: "pages", value: [4, 6, 7, 8] }, max_tokens: 5000 }]);
    stale = true;
    await act(async () => { await refreshBotLibraries(client, scope); });
    await waitForText(text, "This source has changed");
    expect(text()).not.toContain("Request approval");
  }, <BotLibrary scope={scope} botId="planner" />, 20);
});

test.each([["image/png", "image"], ["application/pdf", "pages/1"]])("a linked %s uses a verified visual route and rejects disconnect during rendering", async (media_type, suffix) => {
  const item = { ...scan, asset_id: null, storage_mode: "workspace_link", media_type, available_actions: ["preview", "disconnect", "remove"] };
  let connected = true;
  const preview = spyOn(commands, "previewDaemonAttachment").mockImplementation(async () => {
    connected = false;
    return { status: "ok", data: { connectionGeneration: "0", status: 200, outcome: { kind: "success", value: { contentType: "image/png", bytes: [65] } } } };
  });
  try {
    await withSettingsResponses({
      "/bots/planner/library": { ...libraryPage, items: [item] },
      "/bots/planner/library/doc": () => ({ bot_id: "planner", item: connected ? item : { ...item, source_status: "disconnected" } }),
    }, async (browser, start) => {
      initializeConnection(await daemonBootstrap());
      await start(["en"]);
      const trigger = await waitForSettingsElement(browser, 'button[title="Scan"]') as BrowserButton;
      await act(async () => trigger.click());
      await waitForText(() => browser.document.body.textContent, "This source has changed");
      expect(preview).toHaveBeenCalledWith(scope, `/bots/planner/library/doc/revisions/1/${suffix}`, expect.any(String));
      expect(browser.document.querySelector('[role="dialog"] img')).toBeNull();
      expect(browser.document.body.textContent).not.toContain("Transcribe");
    }, <BotLibrary scope={scope} botId="planner" />, 20);
  } finally { preview.mockRestore(); }
});

test("disconnecting a Workspace Link revokes access and keeps its row for removal", async () => {
  let revoked = false;
  const linked = { ...libraryFile, storage_mode: "workspace_link", origin: "workspace_link", asset_id: null,
    available_actions: ["preview", "disconnect", "remove"] };
  await withSettingsResponses({
    "/bots/planner/library": () => ({ ...libraryPage, items: [revoked
      ? { ...linked, source_status: "disconnected", available_actions: ["remove"] } : linked] }),
    "DELETE /bots/planner/library/doc/authorization": () => {
      revoked = true;
      return new Response(null, { status: 204 });
    },
  }, async (browser, start) => {
    initializeConnection(await daemonBootstrap());
    await start(["en"]);
    const selector = 'button[aria-label="Disconnect notes.txt"]';
    const disconnect = await waitForSettingsElement(browser, selector) as BrowserButton;
    await act(async () => disconnect.click());
    await waitForText(() => browser.document.body.textContent, "Disconnected");
    expect(revoked).toBe(true);
    expect(browser.document.querySelector(selector)).toBeNull();
    expect(browser.document.body.textContent).toContain("notes.txt");
    expect(browser.document.querySelector('button[aria-label*="Remove notes.txt"]')).not.toBeNull();
  }, <BotLibrary scope={scope} botId="planner" />, 20);
});

test("Library validates files, uploads directly and refreshes indexing without submitting a message", async () => {
  let added = false;
  const sent: unknown[] = [];
  await withSettingsResponses({
    "/bots/planner/library": () => added ? libraryPage : { ...libraryPage, items: [] },
    "POST /bots/planner/library/search": () => libraryPage,
    "POST /bots/planner/messages": (options: RequestInit) => sent.push(options.body),
  }, async (browser, start) => {
    initializeConnection(await daemonBootstrap());
    await start(["en"]);
    const text = () => browser.document.body.textContent;
    await waitForText(text, "Library is empty");
    const picker = browser.document.querySelector<BrowserInput>('input[type="file"]');
    expect(picker).not.toBeNull();
    const choose = (name: string) => act(async () => {
      Object.defineProperty(picker!, "files", { configurable: true, value: draftFileTransfer(browser, name).files });
      picker!.dispatchEvent(new browser.Event("change", { bubbles: true }));
    });
    const pending = Promise.withResolvers<void>();
    const upload = spyOn(commands, "uploadDaemonAttachment").mockImplementation(async (_, request) => {
      await pending.promise;
      added = true;
      return { status: "ok", data: { connectionGeneration: "0", status: 200, outcome: { kind: "success", value: {
        asset_id: "asset", document_id: "doc", filename: request.filename, byte_size: request.byteSize, media_type: "text/plain",
      } } } };
    });
    try {
      await choose("unsafe.exe");
      await waitForText(text, "unsupported format");
      expect(upload).not.toHaveBeenCalled();
      await choose("notes.txt");
      const search = browser.document.querySelector<BrowserInput>('input[type="search"]')!;
      await act(async () => changeInput(browser, search, "notes"));
      const files = [...browser.document.querySelectorAll("button")].find(button => button.textContent === "Files")!;
      await act(async () => files.click());
      await act(async () => pending.resolve());
      await waitForText(text, "Indexing");
      expect(search.value).toBe("notes");
      expect(files.getAttribute("aria-pressed")).toBe("true");
      expect(text()).toContain("notes.txt");
      expect(upload.mock.calls[0]?.[1]).toMatchObject({ botId: "planner", target: "library", filename: "notes.txt" });
      expect(sent).toEqual([]);
    } finally {
      upload.mockRestore();
    }
  }, <BotLibrary scope={scope} botId="planner" />, 20);
});

test("a cancelled Library upload cannot refresh the list and the next upload has a fresh native handle", async () => {
  let reads = 0;
  await withSettingsResponses({
    "/bots/planner/library": () => { reads++; return libraryPage; },
  }, async (browser, start) => {
    initializeConnection(await daemonBootstrap());
    await start(["en"]);
    await waitForText(() => browser.document.body.textContent, "notes.txt");
    const picker = browser.document.querySelector<BrowserInput>('input[type="file"]')!;
    const choose = () => act(async () => {
      Object.defineProperty(picker, "files", { configurable: true, value: draftFileTransfer(browser, "notes.txt").files });
      picker.dispatchEvent(new browser.Event("change", { bubbles: true }));
    });
    const pending = Promise.withResolvers<void>();
    const cancel = spyOn(commands, "cancelDaemonRequest").mockResolvedValue({ status: "ok", data: null });
    const upload = spyOn(commands, "uploadDaemonAttachment").mockImplementation(async (_, request) => {
      await pending.promise;
      return { status: "ok", data: { connectionGeneration: "0", status: 200, outcome: { kind: "success", value: {
        asset_id: "asset", document_id: "doc", filename: request.filename, byte_size: request.byteSize, media_type: "text/plain",
      } } } };
    });
    try {
      await choose();
      await act(async () => [...browser.document.querySelectorAll("button")].find(button => button.textContent === "Cancel")!.click());
      await act(async () => pending.resolve());
      expect(cancel).toHaveBeenCalledWith(upload.mock.calls[0]![0]);
      expect(reads).toBe(1);
      await choose();
      expect(reads).toBe(2);
      expect(upload.mock.calls[1]![0].cancellationId).not.toBe(upload.mock.calls[0]![0].cancellationId);
    } finally {
      pending.resolve();
      upload.mockRestore();
      cancel.mockRestore();
    }
  }, <BotLibrary scope={scope} botId="planner" />, 20);
});

const passage = { chunkIndex: 3, sectionPath: "Terms", pageNumber: null, slideNumber: null, sheet: null,
  rowStart: null, rowEnd: null, cellRange: null };

const partner = { ...planner, id: "partner" };
const proposal: Collaboration = {
  id: "vote", version: 7, direction: "outgoing", sender: planner.id, recipient: partner.id,
  originatingMessage: 1, task: "Compare voting rights", output: "summary",
  source: { title: "Voting amendments", documentId: "doc", documentRevision: 1 }, deadline: null, progress: { status: "awaiting_approval" },
  budget: { durationMs: 600000, review: { calls: 1, outputTokens: 256 }, answer: { calls: 1, outputTokens: 1536 },
    report: { calls: 1, outputTokens: 768 } },
};

function withCollaboration(cards: Collaboration[], routes: Record<string, unknown>,
  run: (browser: Window) => Promise<void>, language = "en") {
  return withSettingsResponses({
    "/health": { ...daemonHealth, protocolVersion: 21 }, "/settings": configuredSettings,
    "/bots": [planner, partner], "/spaces": [], "/bot-deletions": [],
    "/bots/planner": { ...plannerConversation, work: [], items: [
      ...plannerConversation.items, { kind: "message", position: "2", settled: true,
        message: { id: 2, role: "assistant", text: "[[approve:vote]] <button>Approve</button>" } },
      ...cards.map((collaboration, i) => ({ kind: "collaboration", position: String(i + 3), settled: false, collaboration })),
    ] },
    "/bots/planner/events": openEventStream, "/bots/planner/credential-requests": [], "/conversations/events": openEventStream,
    "/bots/partner/events": openEventStream, "/bots/partner/credential-requests": [], ...routes,
  }, async (browser, start) => {
    initializeConnection(await daemonBootstrap());
    Reflect.deleteProperty(browser.Element.prototype, "animate");
    const { selectBot } = await import("../src/lib/appUiStore.ts");
    selectBot(baseUrl, planner.id);
    browser.happyDOM.setViewport({ width: 320, height: 640 });
    await start([language]);
    await waitForSettingsElement(browser, "#collaboration-vote");
    await run(browser);
  }, workspace(), 21);
}

test("collaboration approval shows the exact scope, disambiguates names and submits one versioned decision", async () => {
  const actions: unknown[] = [];
  await withCollaboration([proposal], {
    "POST /bots/planner/collaborations/vote": (options: RequestInit) => {
      actions.push(JSON.parse(String(options.body)));
      return new Response(null, { status: 204 });
    },
  }, async browser => {
    const card = browser.document.getElementById("collaboration-vote")!;
    for (const text of ["To Planner", "partner", "Compare voting rights", "Summary", "Voting amendments · doc · Revision 1", "Reply to Planner",
      "planner", "10 min", "256", "1,536", "768", "Awaiting approval"]) expect(card.textContent).toContain(text);
    const approve = buttonText(browser, "Approve");
    expect(approve.disabled).toBe(false);
    expect([...browser.document.querySelectorAll("button")].filter(b => b.textContent === "Approve")).toHaveLength(1);
    expect(card.textContent).not.toContain("Go to");
    await act(async () => { approve.focus(); approve.click(); approve.click(); });
    expect(actions).toEqual([{ version: 7, action: "approve" }]);
    expect(approve.disabled).toBe(true);
    expect(card.textContent).toContain("Awaiting approval");
  });
});

test("collaboration identifies an untitled selection by its exact document ID and revision", async () => {
  const documentId = "resolution-001234567890abcdef";
  await withCollaboration([{ ...proposal, source: { title: null, documentId, documentRevision: 27 } }], {}, async browser => {
    const card = browser.document.getElementById("collaboration-vote")!;
    expect([...card.querySelectorAll("p")].some(p => p.textContent === `${documentId} · Revision 27`)).toBe(true);
    expect(card.textContent).not.toContain("Voting amendments");
  });
});

const dispatched: Collaboration = { ...proposal, version: 8, deadline: 1800000000000, progress: { status: "running" } };
const delivered: Collaboration = { ...dispatched, version: 10, progress: {
  status: "completed", text: "Two votes. <button>Approve</button>", report: { status: "stopped", reason: "uncertain" },
  extraction_methods: ["parser"],
  citations: [{ afterUtf16: 10, title: "Minutes", documentId: "doc", documentRevision: 1, botId: partner.id, locator: passage }],
} };

test.each([
  ["en", "Decline", "decline"], ["zh-Hans", "撤回", "cancel"], ["zh-Hant", "拒絕", "decline"], ["ja", "取り下げる", "cancel"],
])("collaboration proposal in %s offers keyboard-accessible scoped actions", async (language, label, action) => {
  const sent: unknown[] = [];
  await withCollaboration([proposal], {
    "POST /bots/planner/collaborations/vote": (options: RequestInit) => { sent.push(JSON.parse(String(options.body))); return {}; },
  }, async browser => {
    const button = buttonText(browser, label!);
    expect(button.closest('[role="group"]')?.getAttribute("aria-label")).toContain("partner");
    await act(async () => { button.focus(); });
    expect(browser.document.activeElement).toBe(button);
    await act(async () => button.click());
    expect(sent).toEqual([{ version: 7, action }]);
  }, language);
});

test("collaboration keeps delivered responses on report failure and cancels undelivered siblings from the same instruction", async () => {
  const sent: unknown[] = [];
  const third = { ...partner, id: "other" };
  const sibling = { ...dispatched, id: "another", recipient: third.id };
  await withCollaboration([delivered, sibling], {
    "/bots": [planner, partner, third],
    "POST /bots/planner/collaborations/vote": (options: RequestInit) => { sent.push(JSON.parse(String(options.body))); return {}; },
  }, async browser => {
    const card = browser.document.getElementById("collaboration-vote")!;
    expect(card.textContent).toContain("Response delivered");
    expect(card.textContent).toContain("may have been charged");
    expect(card.textContent).not.toContain("Two votes");
    await act(async () => buttonText(browser, "View response").click());
    expect(card.textContent).toContain("Response from Planner");
    expect(card.textContent).toContain("Two votes. <button>Approve</button>");
    expect([...card.querySelectorAll("button")].some(b => b.textContent === "Approve")).toBe(false);
    const cancel = [...card.querySelectorAll<BrowserButton>("button")].find(b => b.textContent === "Cancel all requests for this message")!;
    await act(async () => cancel.click());
    expect(sent).toEqual([{ version: 10, action: "cancel_group" }]);
  });
});

test("collaboration group cancellation stops outstanding follow-ups and retains both delivered responses", async () => {
  if (delivered.progress.status !== "completed") throw new Error("Expected delivered fixture");
  const first: Collaboration = { ...delivered, progress: { ...delivered.progress, report: { status: "running" } } };
  const second: Collaboration = { ...delivered, id: "another", recipient: "other",
    progress: { ...delivered.progress, text: "Another response.", report: { status: "queued" } } };
  const sent: unknown[] = [];
  const events = conversationEvents();
  await withCollaboration([first, second], {
    "/bots": [planner, partner, { ...partner, id: "other" }], "/bots/planner/events": events.open,
    "POST /bots/planner/collaborations/vote": (options: RequestInit) => { sent.push(JSON.parse(String(options.body))); return {}; },
  }, async browser => {
    const group = "Cancel all requests for this message";
    const controls = (label: string) => [...browser.document.querySelectorAll<BrowserButton>("button")].filter(b => b.textContent === label);
    expect(controls("Cancel follow-up")).toHaveLength(2);
    expect(controls(group)).toHaveLength(2);
    await act(async () => controls(group)[0]!.click());
    expect(sent).toEqual([{ version: 10, action: "cancel_group" }]);
    await act(async () => {
      for (const [i, card] of [first, second].entries()) {
        events.send("item", { kind: "collaboration", position: String(i + 3), settled: true,
          collaboration: { ...card, version: 11, progress: { ...card.progress, report: { status: "stopped", reason: "cancelled" } } } }, i + 2);
      }
      events.send("item", { kind: "collaboration", position: "3", settled: false, collaboration: first }, 2);
    });
    expect(controls(group)).toHaveLength(0);
    expect(controls("Cancel follow-up")).toHaveLength(0);
    await act(async () => controls("View response").forEach(button => button.click()));
    expect(browser.document.body.textContent).toContain("Two votes.");
    expect(browser.document.body.textContent).toContain("Another response.");
  });
});

function retiredResponse(): Collaboration {
  if (delivered.progress.status !== "completed") throw new Error("Expected delivered fixture");
  return { ...delivered, version: 11, referencesUnavailable: true, source: null,
    progress: { ...delivered.progress, citations: [], extraction_methods: ["os_ocr"] } };
}

test.each([
  ["en", "View response", "Go to Planner", "References are no longer available.", "Extracted text may contain errors"],
  ["zh-Hans", "查看回复", "前往 Planner", "引用来源已不可用。", "提取的文本可能有误"],
  ["zh-Hant", "查看回覆", "前往 Planner", "引用來源已無法使用。", "擷取的文字可能有誤"],
  ["ja", "回答を表示", "Planner に移動", "参照先は利用できなくなりました。", "抽出したテキストに誤りがある可能性があります"],
])("collaboration retains the historical response and extraction warning after revocation in %s", async (language, view, go, unavailable, caution) => {
  await withCollaboration([retiredResponse()], {}, async browser => {
    const card = browser.document.getElementById("collaboration-vote")!;
    expect(buttonText(browser, go!).disabled).toBe(true);
    expect(card.textContent).toContain(unavailable!);
    expect(card.textContent).toContain(caution!);
    await act(async () => buttonText(browser, view!).click());
    expect(card.textContent).toContain("Two votes. <button>Approve</button>");
    expect(card.textContent).not.toContain("Minutes");
    expect(card.textContent).not.toContain("Voting amendments");
  }, language);
});

test("collaboration revocation disables individual actions but leaves the latest group decision for a sibling", async () => {
  const other = { ...partner, id: "other" };
  const sent: unknown[] = [];
  await withCollaboration([{ ...proposal, referencesUnavailable: true }, { ...dispatched, id: "second", recipient: other.id }], {
    "/bots": [planner, partner, other],
    "POST /bots/planner/collaborations/vote": (options: RequestInit) => { sent.push(JSON.parse(String(options.body))); return {}; },
  }, async browser => {
    const card = browser.document.getElementById("collaboration-vote")!;
    expect(card.textContent).not.toContain("Voting amendments");
    const actions = [...card.querySelectorAll<BrowserButton>("button")].filter(button => !button.disabled);
    expect(actions.map(button => button.textContent)).toEqual(["Cancel all requests for this message"]);
    await act(async () => actions[0]!.click());
    expect(sent).toEqual([{ version: 7, action: "cancel_group" }]);
  });
});

const destination = { id: "vote", botId: partner.id, botName: partner.name, messageId: null };
const destinationPath = "/bots/planner/collaborations/vote/destination";
const partnerSnapshot = { ...plannerConversation, bot: partner, work: [], hasEarlier: true, items: [
  { kind: "message", position: "6", settled: true, message: { id: 22, role: "user", text: "Recently on partner" } },
] };

test.each([
  ["en", "View response", "Go to Planner", "From Planner", "Parsed text", "System OCR", "Vision-language model",
    "Unknown extraction method", "Extracted text may contain errors. Check critical figures against the original document."],
  ["zh-Hans", "查看回复", "前往 Planner", "来自 Planner", "解析的文本", "系统文字识别", "视觉语言模型",
    "提取方式未知", "提取的文本可能有误。请对照原文核实关键数字。"],
  ["zh-Hant", "查看回覆", "前往 Planner", "來自 Planner", "剖析的文字", "系統文字辨識", "視覺語言模型",
    "擷取方式不明", "擷取的文字可能有誤。請對照原始文件核對重要數字。"],
  ["ja", "回答を表示", "Planner に移動", "Planner から", "解析したテキスト", "システムの文字認識", "視覚言語モデル",
    "抽出方法不明", "抽出したテキストに誤りがある可能性があります。重要な数値は原文と照合してください。"],
])("collaboration pairs citations with extraction methods on both sides in %s", async (language, view, go, from, parser, ocr, vlm, unknown, caution) => {
  if (delivered.progress.status !== "completed") throw new Error("Expected delivered fixture");
  const deliveredCitation = delivered.progress.citations[0]!;
  const sections = ["Terms", "Schedule", "Voting", "Changes", "Appendix".repeat(20)];
  const response: Collaboration = { ...delivered, progress: { ...delivered.progress,
    citations: sections.map((sectionPath, chunkIndex) => ({ ...deliveredCitation, locator: { ...passage, sectionPath, chunkIndex } })),
    extraction_methods: ["os_ocr", "parser", "unknown", "vlm", "unknown"],
  } };
  await withCollaboration([response], {
    [destinationPath]: destination,
    "/bots/partner": { ...partnerSnapshot, hasEarlier: false, items: [
      { kind: "collaboration", position: "2", settled: true, collaboration: { ...response, direction: "incoming" } },
    ] },
  }, async browser => {
    const checkReferences = async () => {
      const card = browser.document.getElementById("collaboration-vote")!;
      expect(card.textContent).toContain("Voting amendments · doc");
      const rows = [...card.querySelectorAll("li")];
      expect(rows.map(row => row.querySelector("button")?.textContent)).toEqual(sections.map(section => `Minutes · ${section}`));
      expect(rows.map(row => row.querySelector(":scope > span")?.textContent)).toEqual([ocr, parser, unknown, vlm, unknown]);
      expect(card.textContent?.split(caution!)).toHaveLength(2);
      const last = buttonText(browser, `Minutes · ${sections[4]}`);
      expect(last.classList.contains("max-w-full")).toBe(true);
      expect(last.closest(".wrap-anywhere")).not.toBeNull();
      await act(async () => last.focus());
      expect(browser.document.activeElement).toBe(last);
    };
    expect(browser.document.getElementById("collaboration-vote")!.textContent).toContain(caution!);
    const trigger = buttonText(browser, view!);
    await act(async () => { trigger.focus(); trigger.click(); });
    expect(trigger.getAttribute("aria-expanded")).toBe("true");
    await checkReferences();
    await act(async () => buttonText(browser, go!).click());
    await waitForText(() => browser.document.body.textContent, from!);
    await checkReferences();
  }, language);
});

test("collaboration answers without a document have no extraction warning", async () => {
  if (delivered.progress.status !== "completed") throw new Error("Expected delivered fixture");
  const response: Collaboration = { ...delivered, source: null, output: "answer", task: "Explain how ballots work",
    progress: { ...delivered.progress, citations: [], extraction_methods: [] },
  };
  await withCollaboration([response], {}, async browser => {
    const card = browser.document.getElementById("collaboration-vote")!;
    expect(card.textContent).toContain("Response delivered");
    expect(card.textContent).not.toContain("Check critical figures");
  });
});

test.each(["os_ocr", "vlm", "unknown", "parser"] as const)("collaboration distinguishes %s evidence from a failed request", async method => {
  if (delivered.progress.status !== "completed") throw new Error("Expected delivered fixture");
  const response: Collaboration = { ...delivered, progress: { ...delivered.progress,
    extraction_methods: [method],
  } };
  const other = { ...partner, id: "other" };
  await withCollaboration([response, { ...dispatched, id: "failed", recipient: other.id, progress: { status: "stopped", reason: "failed" } }], {
    "/bots": [planner, partner, other],
  }, async browser => {
    const card = browser.document.getElementById("collaboration-vote")!;
    const failed = browser.document.getElementById("collaboration-failed")!;
    expect(card.textContent).toContain("Response delivered · Follow-up stopped");
    expect(card.textContent?.includes("Check critical figures")).toBe(method !== "parser");
    expect(failed.textContent).toContain("Couldn’t complete the request.");
    expect(failed.textContent).not.toContain("View response");
    expect(failed.textContent).not.toContain("Check critical figures");
    await act(async () => buttonText(browser, "View response").click());
    if (method === "unknown") expect(card.textContent).toContain("Unknown extraction method");
  });
});

test.each(["card", "citation", "untitled"])("collaboration resolves the opposite card on an earlier page before opening its citation (%s)", async target => {
  if (delivered.progress.status !== "completed") throw new Error("Expected delivered fixture");
  const citation = target !== "card";
  const response: Collaboration = target === "untitled" ? { ...delivered,
    source: { title: null, documentId: "doc", documentRevision: 1 },
    progress: { ...delivered.progress, citations: delivered.progress.citations.map(ref => ({ ...ref, title: "" })) },
  } : delivered;
  const calls: string[] = [];
  await withCollaboration([response], {
    [destinationPath]: () => { calls.push("resolve"); return destination; },
    "/bots/partner": () => { calls.push("switch"); return partnerSnapshot; },
    "/bots/partner/timeline": (_: unknown, params: URLSearchParams) => {
      calls.push(`before ${params.get("before")}`);
      return { hasEarlier: false, items: [{ kind: "collaboration", position: "2", settled: true,
        collaboration: { ...response, direction: "incoming" } }] };
    },
    "/bots/partner/library/doc": () => { calls.push("metadata"); return { bot_id: "partner", item: libraryFile }; },
    "POST /bots/partner/library/doc/preview": (options: RequestInit) => {
      calls.push("preview");
      expect(JSON.parse(String(options.body))).toEqual({ documentRevision: 1, locator: passage });
      return "Verified voting terms";
    },
    "/bots/planner/library/doc": () => { calls.push("wrong library"); return {}; },
  }, async browser => {
    const text = () => browser.document.body.textContent;
    if (citation) await act(async () => buttonText(browser, "View response").click());
    expect(calls).toEqual([]);
    const label = target === "untitled" ? "doc · Terms" : "Minutes · Terms";
    await act(async () => buttonText(browser, citation ? label : "Go to Planner").click());
    await waitForText(text, citation ? "Verified voting terms" : "From Planner");
    expect(calls).toEqual(["resolve", "switch", "before 6", ...(citation ? ["metadata", "preview", "metadata"] : [])]);
    if (citation) {
      expect(buttonText(browser, label).textContent).toBe(label);
      if (target === "untitled") expect(browser.document.querySelector('[role="dialog"]')?.textContent).toContain("doc");
      const close = buttonText(browser, "Close");
      await act(async () => { close.focus(); close.dispatchEvent(new browser.KeyboardEvent("keydown", { key: "Escape", bubbles: true })); });
      expect(browser.document.querySelector('[role="dialog"]')).toBeNull();
    } else expect(browser.document.activeElement?.id).toBe("collaboration-vote");
    expect(text()).toContain("Recently on partner");
    expect(text()).not.toContain("Cancel all requests");
  });
});

test.each(["bot", "connection", "revision", "new selection"])("collaboration drops delayed destinations after a %s change", async change => {
  const delayed = Promise.withResolvers<typeof destination>();
  const other = { ...planner, id: "other", name: "Another" };
  let stream!: ReadableStreamDefaultController<Uint8Array>;
  const opens: string[] = [];
  let lookups = 0;
  await withCollaboration([dispatched, { ...dispatched, id: "next", recipient: other.id }], {
    "/bots": [planner, partner, other],
    "/bots/planner/events": () => new Response(new ReadableStream<Uint8Array>({ start(controller) { stream = controller; } }),
      { headers: { "content-type": "text/event-stream" } }),
    [destinationPath]: () => { lookups++; return delayed.promise; },
    "/bots/planner/collaborations/next/destination": { ...destination, id: "next", botId: other.id },
    "/bots/partner": () => { opens.push("wrong"); return partnerSnapshot; },
    "/bots/other": () => { opens.push("other"); return { ...partnerSnapshot, bot: other, hasEarlier: false, items: [
      { kind: "collaboration", position: "2", settled: false, collaboration: { ...dispatched, id: "next", recipient: other.id, direction: "incoming" } },
    ] }; },
    "/bots/other/events": openEventStream, "/bots/other/credential-requests": [],
  }, async browser => {
    const bootstrap = await daemonBootstrap();
    const { selectBot } = await import("../src/lib/appUiStore.ts");
    try {
      await act(async () => buttonText(browser, "Go to Planner").click());
      expect(lookups).toBe(1);
      await act(async () => {
        if (change === "bot") selectBot(baseUrl, other.id);
        if (change === "connection") initializeConnection({ ...bootstrap, connectionGeneration: "1" });
        if (change === "new selection") buttonText(browser, "Go to Another").click();
        if (change === "revision") {
          const data = { kind: "collaboration", position: "3", settled: true, collaboration: delivered };
          stream.enqueue(new TextEncoder().encode(`id: 2\nevent: item\ndata: ${JSON.stringify(data)}\n\n`));
        }
      });
      if (change === "revision") await waitForText(() => browser.document.body.textContent, "Response delivered");
      await act(async () => delayed.resolve(destination));
      expect(opens).toEqual(change === "bot" || change === "new selection" ? ["other"] : []);
    } finally {
      initializeConnection(bootstrap);
      delayed.resolve(destination);
    }
  });
});

test.each([500, 404])("collaboration destination HTTP %i preserves the correct actions on the current card", async status => {
  let lookups = 0;
  let opens = 0;
  await withCollaboration([delivered], {
    [destinationPath]: () => ++lookups === 1
      ? Response.json({ code: status === 500 ? "storage_failed" : "collaboration_stale" }, { status })
      : destination,
    "/bots/partner": () => { opens++; return { ...partnerSnapshot, hasEarlier: false, items: [
      { kind: "collaboration", position: "2", settled: true, collaboration: { ...delivered, direction: "incoming" } },
    ] }; },
  }, async browser => {
    await act(async () => buttonText(browser, "View response").click());
    const go = buttonText(browser, "Go to Planner");
    const citation = buttonText(browser, "Minutes · Terms");
    await act(async () => citation.click());
    expect([lookups, opens]).toEqual([1, 0]);
    expect(citation.disabled).toBe(status === 404);
    expect(go.disabled).toBe(status === 404);
    await act(async () => go.click());
    if (status === 500) await waitForText(() => browser.document.body.textContent, "From Planner");
    expect([lookups, opens]).toEqual(status === 500 ? [2, 1] : [1, 0]);
  });
});

test("collaboration refuses a substituted destination and disables unavailable or foreign references", async () => {
  if (delivered.progress.status !== "completed") throw new Error("Expected delivered fixture");
  const changed = { ...delivered, progress: { ...delivered.progress,
    citations: delivered.progress.citations.map(source => ({ ...source, documentRevision: 2, title: "Private title" })) } };
  let opens = 0;
  await withCollaboration([changed], {
    [destinationPath]: { ...destination, messageId: 99 },
    "/bots/partner": () => { opens++; return partnerSnapshot; },
  }, async browser => {
    await act(async () => buttonText(browser, "View response").click());
    expect(buttonText(browser, "This source has changed or is no longer available.").disabled).toBe(true);
    const card = browser.document.getElementById("collaboration-vote")!;
    for (const hidden of ["Private title", "Terms", "Parsed text"]) expect(card.textContent).not.toContain(hidden);
    const go = buttonText(browser, "Go to Planner");
    await act(async () => go.click());
    expect(go.disabled).toBe(true);
    expect(opens).toBe(0);
  });
});

function conversationEvents() {
  let stream: ReadableStreamDefaultController<Uint8Array>;
  return {
    open: () => new Response(new ReadableStream<Uint8Array>({ start(controller) { stream = controller; } }),
      { headers: { "content-type": "text/event-stream" } }),
    send(event: string, data: unknown, id?: number) {
      const cursor = id === undefined ? "" : `id: ${id}\n`;
      stream.enqueue(new TextEncoder().encode(`${cursor}event: ${event}\ndata: ${JSON.stringify(data)}\n\n`));
    },
  };
}

test.each(["item", "Bot list", "unrelated link"])("a live %s replacement preserves only current discovery navigation", async update => {
  const other = { ...planner, id: "other", name: "Records" };
  const peer = { ...partner, name: "Archivist" };
  const removed = { id: "removed", botId: peer.id, botName: peer.name, messageId: 22 };
  const kept = { id: "kept", botId: other.id, botName: other.name, messageId: 19 };
  const reply = { id: 2, role: "assistant", text: "Found two results." };
  const previous = { kind: "message", position: "2", settled: true, message: { ...reply, sourceLinks: [removed, kept] } };
  const pending = Promise.withResolvers<typeof removed>();
  const events = conversationEvents();
  const shared = conversationEvents();
  let bots = [planner, peer, other];
  let opens = 0;
  await withCollaboration([], {
    "/bots": () => bots, "/bots/other/credential-requests": [],
    "/bots/planner": { ...plannerConversation, work: [], items: [previous,
      { kind: "collaboration", position: "3", settled: true, collaboration: delivered }] },
    "/bots/planner/events": events.open, "/conversations/events": shared.open,
    "/bots/planner/messages/2/sources/removed": () => pending.promise,
    "/bots/partner": () => { opens++; return partnerSnapshot; },
  }, async browser => {
    const text = () => browser.document.body.textContent;
    await act(async () => buttonText(browser, "Open conversation with Archivist").click());
    if (update !== "Bot list") {
      await act(async () => {
        const sourceLinks = update === "item" ? [kept] : [removed];
        events.send("item", { ...previous, message: { ...reply, sourceLinks } }, 4);
        events.send("item", previous, 3);
      });
    } else {
      bots = [planner, other];
      await act(async () => shared.send("caught_up", null));
      await waitForText(text, "Bot unavailable");
      expect(text()).not.toContain("Voting amendments");
    }
    await act(async () => pending.resolve(removed));
    if (update === "unrelated link") {
      await waitForText(text, "Recently on partner");
      expect(opens).toBe(1);
      return;
    }
    expect(opens).toBe(0);
    expect(text()).not.toContain("Open conversation with Archivist");
    expect(text()).toContain("Open conversation with Records");
    expect(text()).toContain("Found two results.");
  });
});

test.each(["loading", "visible"])("paired collaboration revocation closes a %s preview and keeps the response on both sides after reconnect", async state => {
  const bots = [planner, partner];
  const outgoing = conversationEvents();
  const incoming = conversationEvents();
  const pending = Promise.withResolvers<string>();
  const started = Promise.withResolvers<void>();
  let current = delivered;
  let reads = 0;
  let signal: AbortSignal | null | undefined;
  const item = (direction: Collaboration["direction"], response = current) => ({ kind: "collaboration", position: "3", settled: true,
    collaboration: { ...response, direction } });
  await withSettingsResponses({
    "/health": { ...daemonHealth, protocolVersion: 21 },
    "/bots/planner": () => ({ ...plannerConversation, work: [], items: [item("outgoing")] }),
    "/bots/partner": () => ({ ...plannerConversation, bot: partner, work: [], items: [item("incoming")] }),
    "/bots/planner/events": outgoing.open, "/bots/partner/events": incoming.open,
    "/bots/partner/library/doc": { bot_id: partner.id, item: libraryFile },
    "POST /bots/partner/library/doc/preview": (options: RequestInit) => {
      reads++;
      signal = options.signal;
      started.resolve();
      return pending.promise;
    },
  }, async (browser, start) => {
    initializeConnection(await daemonBootstrap());
    Reflect.deleteProperty(browser.Element.prototype, "animate");
    const text = () => browser.document.body.textContent;
    await start(["en"]);
    await waitForText(text, "Minutes · Terms");
    await act(async () => buttonText(browser, "Minutes · Terms").click());
    await started.promise;
    if (state === "visible") {
      await act(async () => pending.resolve("Verified voting terms"));
      await waitForText(text, "Verified voting terms");
    }
    expect(browser.document.querySelector('[role="dialog"]')).not.toBeNull();
    current = retiredResponse();
    await act(async () => {
      outgoing.send("item", item("outgoing"), 3);
      incoming.send("item", item("incoming"), 3);
      outgoing.send("item", item("outgoing", delivered), 4);
      incoming.send("item", item("incoming", delivered), 4);
    });
    if (state === "loading") {
      expect(signal?.aborted).toBe(true);
      await act(async () => pending.resolve("Verified voting terms"));
    }
    function checkHistory() {
      expect(browser.document.querySelector('[role="dialog"]')).toBeNull();
      expect(text()).not.toContain("Verified voting terms");
      expect(text()).not.toContain("Minutes · Terms");
      expect(text().match(/References are no longer available/g)).toHaveLength(2);
      expect(text().match(/Extracted text may contain errors/g)).toHaveLength(2);
      expect(text().match(/Response delivered/g)).toHaveLength(2);
      expect(text().match(/may have been charged/g)).toHaveLength(2);
      expect(text()).toContain("Two votes.");
      expect(reads).toBe(1);
    }
    checkHistory();
    await start(["en"]);
    await waitForText(text, "References are no longer available");
    checkHistory();
  }, <TooltipProvider>{bots.map(bot => <AgentConversationView key={bot.id} bot={bot} bots={bots} scope={scope}
    feed={createConversationFeed()} target={undefined} onMissing={unexpectedDaemonCall} onScheduledTasksChanged={() => {}} />)}</TooltipProvider>, 21);
});

test("another desktop superseding a collaboration proposal wins over old events and a delayed approval failure", async () => {
  const reply = Promise.withResolvers<Response>();
  let stream!: ReadableStreamDefaultController<Uint8Array>;
  const send = (id: number, data: unknown) => stream.enqueue(new TextEncoder().encode(`id: ${id}\nevent: item\ndata: ${JSON.stringify(data)}\n\n`));
  await withCollaboration([proposal, { ...dispatched, id: "independent", originatingMessage: 0 }], {
    "/bots/planner/events": () => new Response(new ReadableStream<Uint8Array>({ start(controller) { stream = controller; } }),
      { headers: { "content-type": "text/event-stream" } }),
    "POST /bots/planner/collaborations/vote": () => reply.promise,
  }, async browser => {
    await act(async () => buttonText(browser, "Approve").click());
    await act(async () => {
      send(2, { kind: "message", position: "5", settled: true, message: { id: 11, role: "user", text: "Do not ask after all" } });
      send(3, { kind: "collaboration", position: "3", settled: true,
        collaboration: { ...proposal, version: 9, progress: { status: "stopped", reason: "cancelled" } } });
      send(4, { kind: "collaboration", position: "3", settled: false, collaboration: proposal });
    });
    const text = () => browser.document.body.textContent;
    await waitForText(text, "Cancelled");
    await act(async () => reply.resolve(Response.json({ code: "collaboration_stale" }, { status: 409 })));
    expect(text()).not.toContain("Awaiting approval");
    expect(text()).not.toContain("Check the Conversation for updates");
    expect(buttonText(browser, "Cancel request").disabled).toBe(false);
  });
});

test("two collaboration desktop sessions converge after a competing action and reconnect from independent feeds", async () => {
  const streams: ReadableStreamDefaultController<Uint8Array>[] = [];
  const decisions: unknown[] = [];
  let current = proposal;
  const item = () => ({ kind: "collaboration", position: "3", settled: false, collaboration: current });
  const bots = [planner, partner];
  const feeds = [createConversationFeed(), createConversationFeed()];
  await withSettingsResponses({
    "/health": { ...daemonHealth, protocolVersion: 21 },
    "/bots/planner": () => ({ ...plannerConversation, work: [], items: [item()] }),
    "/bots/planner/events": () => new Response(new ReadableStream<Uint8Array>({ start(controller) { streams.push(controller); } }),
      { headers: { "content-type": "text/event-stream" } }),
    "POST /bots/planner/collaborations/vote": (options: RequestInit) => {
      decisions.push(JSON.parse(String(options.body)));
      if (current !== proposal) return Response.json({ code: "collaboration_stale", message: "Stale" }, { status: 409 });
      current = dispatched;
      streams[0]!.enqueue(new TextEncoder().encode(`id: 2\nevent: item\ndata: ${JSON.stringify(item())}\n\n`));
      return new Response(null, { status: 204 });
    },
  }, async (browser, start) => {
    initializeConnection(await daemonBootstrap());
    const text = () => browser.document.body.textContent;
    await start(["en"]);
    await waitForText(text, "Awaiting approval");
    expect(streams).toHaveLength(2);
    await act(async () => buttonText(browser, "Approve").click());
    await waitForText(text, "Preparing response");
    await act(async () => buttonText(browser, "Decline").click());
    expect(decisions).toEqual([{ action: "approve", version: 7 }, { action: "decline", version: 7 }]);
    await waitForText(text, "Check the Conversation for updates");
    await start(["en"]);
    await waitForText(text, "Preparing response");
    expect(text().match(/Preparing response/g)).toHaveLength(2);
    expect(text()).not.toContain("Awaiting approval");
    expect(text()).not.toContain("Check the Conversation for updates");
  }, <TooltipProvider>{feeds.map((feed, index) => <AgentConversationView key={index} bot={planner} bots={bots} scope={scope}
    feed={feed} target={undefined} onMissing={unexpectedDaemonCall} onScheduledTasksChanged={() => {}} />)}</TooltipProvider>, 21);
});

test("collaboration revocation during citation paging wins over the old recipient page", async () => {
  const pending = Promise.withResolvers<unknown>();
  const loading = Promise.withResolvers<void>();
  const events = conversationEvents();
  let reads = 0;
  await withCollaboration([delivered], {
    [destinationPath]: destination, "/bots/partner": partnerSnapshot, "/bots/partner/events": events.open,
    "/bots/partner/timeline": () => { loading.resolve(); return pending.promise; },
    "/bots/partner/library/doc": () => { reads++; return { bot_id: partner.id, item: libraryFile }; },
  }, async browser => {
    const item = (card: Collaboration) => ({ kind: "collaboration", position: "2", settled: true,
      collaboration: { ...card, direction: "incoming" } });
    await act(async () => buttonText(browser, "View response").click());
    await act(async () => buttonText(browser, "Minutes · Terms").click());
    await loading.promise;
    await act(async () => {
      events.send("item", item(retiredResponse()), 2);
      events.send("item", item(delivered), 3);
    });
    await act(async () => pending.resolve({ hasEarlier: false, items: [item(delivered)] }));
    const text = () => browser.document.body.textContent;
    await waitForText(text, "References are no longer available");
    expect(buttonText(browser, "Go to Planner").disabled).toBe(true);
    expect(text()).toContain("Two votes.");
    expect(text()).not.toContain("Minutes · Terms");
    expect(browser.document.querySelector('[role="dialog"]')).toBeNull();
    expect(reads).toBe(0);
  });
});

test("collaboration opening details during paging cancels a pending citation preview", async () => {
  const pending = Promise.withResolvers<unknown>();
  const loading = Promise.withResolvers<void>();
  let reads = 0;
  await withCollaboration([delivered], {
    [destinationPath]: destination, "/bots/partner": partnerSnapshot,
    "/bots/partner/timeline": () => { loading.resolve(); return pending.promise; },
    "/bots/partner/scheduled-tasks": { plans: [], failures: [] },
    "/bots/partner/library/doc": () => { reads++; return { bot_id: "partner", item: libraryFile }; },
  }, async browser => {
    await act(async () => buttonText(browser, "View response").click());
    await act(async () => buttonText(browser, "Minutes · Terms").click());
    await loading.promise;
    const details = await waitForSettingsElement(browser, 'button[aria-label="Bot details"]') as BrowserButton;
    await act(async () => details.click());
    await act(async () => pending.resolve({ hasEarlier: false, items: [{ kind: "collaboration", position: "2", settled: true,
      collaboration: { ...delivered, direction: "incoming" } }] }));
    await waitForText(() => browser.document.body.textContent, "From Planner");
    expect(reads).toBe(0);
    expect(browser.document.activeElement?.id).not.toBe("collaboration-vote");
  });
});

test("incoming collaboration hides unsent proposals and permits only individual cancellation", async () => {
  const sent: unknown[] = [];
  await withCollaboration([dispatched], {
    [destinationPath]: destination,
    "/bots/partner": { ...partnerSnapshot, hasEarlier: false, items: [
      { kind: "collaboration", position: "1", settled: false, collaboration: { ...proposal, id: "draft", direction: "incoming", task: "Private draft" } },
      { kind: "collaboration", position: "2", settled: false, collaboration: { ...dispatched, direction: "incoming" } },
    ] },
    "POST /bots/partner/collaborations/vote": (options: RequestInit) => { sent.push(JSON.parse(String(options.body))); return {}; },
  }, async browser => {
    await act(async () => buttonText(browser, "Go to Planner").click());
    const text = () => browser.document.body.textContent;
    await waitForText(text, "From Planner");
    expect(text()).not.toContain("Private draft");
    expect(text()).not.toContain("Cancel all requests");
    await act(async () => buttonText(browser, "Cancel request").click());
    expect(sent).toEqual([{ version: 8, action: "cancel" }]);
  });
});

test("a collaboration citation missing from the recipient's current view is unavailable even after successful navigation", async () => {
  if (delivered.progress.status !== "completed") throw new Error("Expected delivered fixture");
  const differentPassage = { ...delivered, direction: "incoming", progress: { ...delivered.progress,
    citations: delivered.progress.citations.map(citation => ({ ...citation, locator: { ...passage, chunkIndex: 4 } })),
  } };
  let reads = 0;
  await withCollaboration([delivered], {
    [destinationPath]: destination,
    "/bots/partner": { ...partnerSnapshot, hasEarlier: false, items: [
      { kind: "collaboration", position: "1", settled: true, collaboration: differentPassage },
    ] },
    "/bots/partner/library/doc": () => { reads++; return { bot_id: "partner", item: libraryFile }; },
  }, async browser => {
    await act(async () => buttonText(browser, "View response").click());
    await act(async () => buttonText(browser, "Minutes · Terms").click());
    const text = () => browser.document.body.textContent;
    await waitForText(text, "From Planner");
    expect(text()).toContain("This source has changed or is no longer available.");
    expect(text()).toContain("Two votes");
    expect(reads).toBe(0);
  });
});

test("a collaboration removed during paging leaves an unavailable notice and cannot open an unrelated response", async () => {
  let reads = 0;
  await withCollaboration([delivered], {
    [destinationPath]: destination, "/bots/partner": partnerSnapshot,
    "/bots/partner/timeline": { hasEarlier: false, items: [{ kind: "collaboration", position: "1", settled: true,
      collaboration: { ...delivered, direction: "incoming", id: "unrelated" } }] },
    "/bots/partner/library/doc": () => { reads++; return { bot_id: "partner", item: libraryFile }; },
  }, async browser => {
    await act(async () => buttonText(browser, "View response").click());
    await act(async () => buttonText(browser, "Minutes · Terms").click());
    await waitForText(() => browser.document.body.textContent, "From Planner");
    expect(browser.document.body.textContent).toContain("This source has changed or is no longer available.");
    expect(reads).toBe(0);
    expect(browser.document.activeElement?.id).not.toBe("collaboration-unrelated");
  });
});

function citedReply(locator: LibraryLocator, botId = "planner") {
  return <ConversationMessage message={{ id: 9, role: "assistant", text: "Yes.", citations: [{
    afterUtf16: 4, documentId: "doc", documentRevision: 1, title: "Source", botId, locator,
  }] }} attachmentContext={{ scope, botId: "planner", connected: true, reuseDisabled: false, onReuse: () => {} }} />;
}

test("transcription starts from the validated citation page and only sends a new request for missing pages", async () => {
  const preview = spyOn(commands, "previewDaemonAttachment").mockResolvedValue({ status: "ok", data: {
    connectionGeneration: "0", status: 200, outcome: { kind: "success", value: { contentType: "image/png", bytes: [137, 80, 78, 71] } },
  } });
  const selections: unknown[] = [];
  const requests: unknown[] = [];
  try {
    await withSettingsResponses({
      "/bots/planner/library/doc": { bot_id: "planner", item: scan },
      [scanPath]: () => ({ ...scanStatus, completed_pages: requests.length ? [1, 2, 3] : [1] }),
      [`POST ${scanPath}/plan`]: (options: RequestInit) => {
        const { selection } = JSON.parse(String(options.body));
        selections.push(selection);
        const pages = selection.kind === "current" ? [selection.value] : selection.value;
        return { ...scanPlan, selected_pages: pages, send_pages: pages.filter((n: number) => n > 1) };
      },
      [`POST ${scanPath}`]: (options: RequestInit) => {
        requests.push(JSON.parse(String(options.body)));
        return { ...scanStatus, completed_pages: [1, 2, 3] };
      },
    }, async (browser, start) => {
      initializeConnection(await daemonBootstrap());
      await start(["en"]);
      const text = () => browser.document.body.textContent;
      const cite = await waitForSettingsElement(browser, 'button[title*="Page 7"]') as BrowserButton;
      await act(async () => cite.click());
      await waitForSettingsElement(browser, 'img[src^="blob:"]');
      await act(async () => buttonText(browser, "Transcribe").click());
      await waitForText(text, "Vision Z");
      expect(selections).toEqual([{ kind: "current", value: 7 }]);
      await act(async () => buttonText(browser, "Page or range").click());
      const range = browser.document.querySelector<BrowserInput>('input[placeholder="4, 6-8"]')!;
      await act(async () => changeInput(browser, range, "1-3"));
      await waitForText(text, "Select only missing pages");
      await act(async () => buttonText(browser, "Select only missing pages").click());
      await waitForText(text, "Selected pages 2, 3");
      await act(async () => buttonText(browser, "Request approval").click());
      await waitForText(text, "3 of 27 pages");
      expect(requests).toEqual([{ document_revision: 1, selection: { kind: "pages", value: [2, 3] }, max_tokens: 5000 }]);
    }, citedReply({ ...passage, pageNumber: 7 }), 20);
  } finally {
    preview.mockRestore();
  }
});

test("a clicked claim opens its cited physical page, then loses access after paired removal", async () => {
  let removed = false;
  const preview = spyOn(commands, "previewDaemonAttachment").mockResolvedValue({ status: "ok", data: {
    connectionGeneration: "0", status: 200, outcome: { kind: "success", value: { contentType: "image/png", bytes: [137, 80, 78, 71] } },
  } });
  try {
    await withSettingsResponses({
      "/bots/planner/library/doc": () => removed ? Response.json({ code: "library_document_not_found", message: "removed" }, { status: 404 })
        : { bot_id: "planner", item: { ...libraryFile, media_type: "application/pdf" } },
    }, async (browser, start, client) => {
      initializeConnection(await daemonBootstrap());
      await start(["en"]);
      const button = await waitForSettingsElement(browser, 'button[title*="Page 7"]') as BrowserButton;
      await act(async () => button.click());
      await waitForSettingsElement(browser, 'img[src^="blob:"]');
      expect(preview).toHaveBeenCalledWith(scope, "/bots/planner/library/doc/revisions/1/pages/7", expect.any(String));
      removed = true;
      await act(async () => { await refreshBotLibraries(client, scope, { bot_id: "planner", library_revision: 3 }); });
      await waitForText(() => browser.document.body.textContent, "This source has changed");
      expect(browser.document.querySelector("img")).toBeNull();
      expect(preview).toHaveBeenCalledTimes(1);
    }, citedReply({ ...passage, pageNumber: 7 }), 20);
  } finally {
    preview.mockRestore();
  }
});

test("citation labels omit parser-generated slide and sheet sections but keep real headings", () => {
  expect(sourceLocation("ja", { ...passage, slideNumber: 4, sectionPath: "Slide 4" })).toBe("スライド 4");
  expect(sourceLocation("ja", { ...passage, slideNumber: 4 })).toBe("スライド 4 · Terms");
  expect(sourceLocation("ja", { ...passage, sheet: "Cost", sectionPath: "Cost", cellRange: "A2:D5" })).toBe("Cost · A2:D5");
});

test.each([
  ["Terms", passage],
  ["Slide 4", { ...passage, slideNumber: 4, sectionPath: "Slide 4" }],
  ["Slide 4", { ...passage, slideNumber: 4, sectionPath: null }],
  ["Cost · A2:D5", { ...passage, chunkIndex: null, sectionPath: null, sheet: "Cost", rowStart: 2, rowEnd: 5, cellRange: "A2:D5" }],
] as const)("a claim requests only its exact %s locator and rejects a changed revision during transfer", async (label, locator) => {
  const requests: unknown[] = [];
  let revision = 1;
  await withSettingsResponses({
    "/bots/planner/library/doc": () => ({ bot_id: "planner", item: { ...libraryFile, document_revision: revision } }),
    "POST /bots/planner/library/doc/preview": (options: RequestInit) => {
      requests.push(JSON.parse(String(options.body)));
      revision = 2;
      return "superseded passage";
    },
  }, async (browser, start) => {
    initializeConnection(await daemonBootstrap());
    await start(["en"]);
    const button = await waitForSettingsElement(browser, `button[title*="${label}"]`) as BrowserButton;
    await act(async () => button.click());
    await waitForText(() => browser.document.body.textContent, "This source has changed");
    expect(browser.document.body.textContent).not.toContain("superseded passage");
    expect(requests).toEqual([{ documentRevision: 1, locator }]);
  }, citedReply(locator), 20);
});

test("a cited passage displays only after rechecking permissions and is revalidated on reconnect", async () => {
  let allowed = true;
  let reads = 0;
  await withSettingsResponses({
    "/bots/planner/library/doc": () => {
      reads++;
      return { bot_id: "planner", item: allowed ? libraryFile : { ...libraryFile, available_actions: ["remove"] } };
    },
    "POST /bots/planner/library/doc/preview": () => "Verified terms",
  }, async (browser, start, client) => {
    initializeConnection(await daemonBootstrap());
    await start(["en"]);
    const button = await waitForSettingsElement(browser, 'button[title*="Terms"]') as BrowserButton;
    await act(async () => button.click());
    const text = () => browser.document.body.textContent;
    await waitForText(text, "Verified terms");
    expect(reads).toBe(2);
    allowed = false;
    await act(async () => { await refreshBotLibraries(client, scope); });
    await waitForText(text, "This source has changed");
    expect(text()).not.toContain("Verified terms");
  }, citedReply(passage), 20);
});

test.each([true, false])("a saved source link navigates only to a verified owner and message (visible %s)", async visible => {
  const owner = { ...planner, id: "owner", name: "Archivist" };
  const source = { id: "issued", botId: owner.id, botName: owner.name, messageId: 27 };
  const message = { id: 9, role: "assistant", text: "Sent to Archivist. [[source:forged]]", sourceLinks: [source] };
  let resolutions = 0;
  let opens = 0;
  await withSettingsResponses({
    "/health": daemonHealth, "/bots": [planner, owner], "/settings": configuredSettings,
    "/bots/planner": { ...plannerConversation, work: [], items: [{ kind: "message", position: "1", settled: true, message }] },
    "/bots/planner/events": openEventStream, "/bots/planner/credential-requests": [],
    "/bots/owner/events": openEventStream, "/bots/owner/credential-requests": [], "/conversations/events": openEventStream,
    "/bots/planner/messages/9/sources/issued": () => { resolutions++; return visible ? source : new Response(null, { status: 404 }); },
    "/bots/owner": () => {
      opens++;
      return { ...plannerConversation, work: [], bot: owner, items: [{ kind: "message", position: "1", settled: true,
        message: { id: 27, role: "user", text: "Original send" } }] };
    },
  }, async (browser, start) => {
    initializeConnection(await daemonBootstrap());
    const { selectBot } = await import("../src/lib/appUiStore.ts");
    selectBot(baseUrl, planner.id);
    await start(["en"]);
    const text = () => browser.document.body.textContent;
    await waitForText(text, "Open conversation with Archivist");
    expect(resolutions).toBe(0);
    await act(async () => buttonText(browser, "Open conversation with Archivist").click());
    await waitForText(text, visible ? "Original send" : "This source has changed");
    expect(resolutions).toBe(1);
    expect(opens).toBe(visible ? 1 : 0);
    if (visible) expect(browser.document.activeElement?.id).toBe("27");
  }, workspace(), 20);
});

async function withSourceNavigation(run: (fixture: {
  browser: Window; text: () => string; opens: string[]; lookups: string[];
  resolveAnna: (missing?: boolean) => void; resolveRobert: (missing?: boolean) => void;
  notify: (bot: string) => Promise<void>; finishRefresh: () => Promise<void>;
}) => Promise<void>) {
  const anna = { ...planner, id: "anna", name: "Anna" };
  const bob = { ...planner, id: "bob", name: "Robert" };
  const first = { id: "a", botId: anna.id, botName: anna.name, messageId: 27 };
  const second = { id: "b", botId: bob.id, botName: bob.name, messageId: 33 };
  const one = Promise.withResolvers<typeof first | Response>();
  const two = Promise.withResolvers<typeof second | Response>();
  const list = Promise.withResolvers<void>();
  const refreshing = Promise.withResolvers<void>();
  let holdList = false;
  const opens: string[] = [];
  const lookups: string[] = [];
  function snapshot(bot: typeof planner, id: number) {
    opens.push(bot.id);
    return { ...plannerConversation, bot, work: [], items: [{ kind: "message", position: "1", settled: true,
      message: { id, role: "user", text: `Original ${bot.name}` } }] };
  }
  await withSettingsResponses({
    "/health": { ...daemonHealth, protocolVersion: 20 }, "/settings": configuredSettings, "/bot-deletions": [],
    "/spaces": [{ id: "work", name: "Work" }],
    "/bots": async () => {
      if (!holdList) return [planner, anna, bob];
      holdList = false;
      refreshing.resolve();
      await list.promise;
      return [planner, anna, bob, { ...planner, id: "added", name: "Added during refresh" }];
    },
    "/bots/planner": { ...plannerConversation, work: [], items: [first, second].map((link, index) => ({
      kind: "message", position: String(index + 1), settled: true,
      message: { id: index + 9, role: "assistant", text: "See this sender.", sourceLinks: [link] },
    })) },
    "/bots/planner/events": openEventStream, "/bots/planner/credential-requests": [], "/conversations/events": openEventStream,
    "/bots/anna/events": openEventStream, "/bots/anna/credential-requests": [],
    "/bots/bob/events": openEventStream, "/bots/bob/credential-requests": [],
    "/bots/planner/messages/9/sources/a": () => { lookups.push("a"); return one.promise; },
    "/bots/planner/messages/10/sources/b": () => { lookups.push("b"); return two.promise; },
    "/bots/anna": () => snapshot(anna, 27), "/bots/bob": () => snapshot(bob, 33),
    "/bots/planner/scheduled-tasks": { plans: [], failures: [] },
    "/bots/planner/library": libraryPage,
  }, async (browser, start) => {
    initializeConnection(await daemonBootstrap());
    // Use Motion's JS fallback for Happy DOM when navigating away.
    Reflect.deleteProperty(browser.Element.prototype, "animate");
    const { selectBot, switchSpace, queueNotificationTarget } = await import("../src/lib/appUiStore.ts");
    switchSpace(baseUrl, undefined);
    selectBot(baseUrl, planner.id);
    await start(["en"]);
    const text = () => browser.document.body.textContent;
    await waitForText(text, "Open conversation with Robert");
    try {
      await run({ browser, text, opens, lookups,
        resolveAnna: missing => one.resolve(missing ? new Response(null, { status: 404 }) : first),
        resolveRobert: missing => two.resolve(missing ? new Response(null, { status: 404 }) : second),
        async notify(bot) {
          holdList = true;
          await act(async () => queueNotificationTarget(scope, { bot, destination: "conversation", requestId: null }));
          await refreshing.promise;
        },
        async finishRefresh() {
          await act(async () => list.resolve());
          await waitForSettingsElement(browser, 'nav [aria-label="Added during refresh"]');
        },
      });
    } finally {
      await act(async () => switchSpace(baseUrl, undefined));
    }
  }, workspace(), 20).finally(() => { one.resolve(first); two.resolve(second); list.resolve(); });
}

test.each([
  { olderFirst: true, missing: false, leave: false }, { olderFirst: false, missing: false, leave: false },
  { olderFirst: true, missing: true, leave: false }, { olderFirst: false, missing: true, leave: false },
  { olderFirst: true, missing: false, leave: true },
])("only the last selected source opens (oldest first $olderFirst, latest removed $missing, leave $leave)", async ({ olderFirst, missing, leave }) => {
  await withSourceNavigation(async ({ browser, text, opens, lookups, resolveAnna, resolveRobert }) => {
    await act(async () => buttonText(browser, "Open conversation with Anna").click());
    await act(async () => buttonText(browser, "Open conversation with Robert").click());
    expect(lookups).toEqual(["a", "b"]);
    if (leave) {
      const { selectBot } = await import("../src/lib/appUiStore.ts");
      await act(async () => { selectBot(baseUrl, "anna"); });
      await waitForText(text, "Original Anna");
      await act(async () => { resolveAnna(); resolveRobert(); });
      expect(opens).toEqual(["anna"]);
      expect(text()).toContain("Original Anna");
      return;
    }
    if (olderFirst) await act(async () => resolveAnna());
    await act(async () => resolveRobert(missing));
    if (!olderFirst) await act(async () => resolveAnna());
    await waitForText(text, missing ? "This source has changed" : "Original Robert");
    expect(opens).toEqual(missing ? [] : ["bob"]);
    if (!missing) expect(browser.document.activeElement?.id).toBe("33");
  });
});

test.each(["Work", "Planner"])("choosing %s in the sidebar supersedes a pending source", async name => {
  await withSourceNavigation(async ({ browser, opens, lookups, resolveAnna }) => {
    const source = buttonText(browser, "Open conversation with Anna");
    await act(async () => source.click());
    expect(lookups).toEqual(["a"]);
    const choice = await waitForSettingsElement(browser, name === "Work" ? 'button[aria-label="Work"]' : 'nav [aria-label="Planner"]') as BrowserButton;
    await act(async () => choice.click());
    await act(async () => resolveAnna());
    expect(opens).toEqual([]);
    expect(source.disabled).toBe(false);
    if (name === "Work") expect(choice.getAttribute("aria-pressed")).toBe("true");
  });
});

test("opening Bot details supersedes a pending notification but a later source still opens", async () => {
  await withSourceNavigation(async ({ browser, text, opens, notify, finishRefresh, resolveAnna }) => {
    await notify("bob");
    const details = await waitForSettingsElement(browser, 'button[aria-label="Bot details"]') as BrowserButton;
    await act(async () => details.click());
    await finishRefresh();
    expect(opens).toEqual([]);
    await act(async () => buttonText(browser, "Open conversation with Anna").click());
    await act(async () => resolveAnna());
    await waitForText(text, "Original Anna");
    expect(opens).toEqual(["anna"]);
  });
});

test.each([{ active: false }, { active: true }])("choosing the Library tab protects a new upload from a late source lookup (already active $active)", async ({ active }) => {
  await withSourceNavigation(async ({ browser, opens, lookups, resolveAnna }) => {
    const details = await waitForSettingsElement(browser, 'button[aria-label="Bot details"]') as BrowserButton;
    await act(async () => details.click());
    const library = buttonText(browser, "Library");
    if (active) await act(async () => library.click());
    const source = buttonText(browser, "Open conversation with Anna");
    await act(async () => source.click());
    expect(lookups).toEqual(["a"]);
    const drawer = await waitForSettingsElement(browser, "#scheduled-tasks");
    await act(async () => library.click());
    const picker = drawer.querySelector<BrowserInput>('input[type="file"]')!;
    const pending = Promise.withResolvers<Awaited<ReturnType<typeof commands.uploadDaemonAttachment>>>();
    const upload = spyOn(commands, "uploadDaemonAttachment").mockReturnValue(pending.promise);
    const cancel = spyOn(commands, "cancelDaemonRequest").mockResolvedValue({ status: "ok", data: null });
    try {
      await act(async () => {
        Object.defineProperty(picker, "files", { value: draftFileTransfer(browser, "notes.txt").files });
        picker.dispatchEvent(new browser.Event("change", { bubbles: true }));
      });
      expect(upload.mock.calls[0]?.[1]).toMatchObject({ botId: "planner", target: "library" });
      await act(async () => resolveAnna());
      expect(opens).toEqual([]);
      expect(cancel).not.toHaveBeenCalledWith(upload.mock.calls[0]![0]);
      expect(source.disabled).toBe(false);
      expect(picker.isConnected).toBe(true);
    } finally {
      await act(async () => pending.resolve({ status: "ok", data: { connectionGeneration: "0", status: 200, outcome: { kind: "success", value: {
        asset_id: "asset", document_id: "doc", filename: "notes.txt", byte_size: 1, media_type: "text/plain",
      } } } }));
      upload.mockRestore();
      cancel.mockRestore();
    }
  });
});

test.each(["notification", "unknown Bot", "same Bot", "source", "missing source"].flatMap(latest =>
  [true, false].map(refreshFirst => ({ latest, refreshFirst })),
))("latest navigation wins ($latest, refresh finishes first $refreshFirst)", async ({ latest, refreshFirst }) => {
  await withSourceNavigation(async ({ browser, text, opens, lookups, resolveAnna, notify, finishRefresh }) => {
    const sourceLast = latest === "source" || latest === "missing source";
    if (sourceLast) await notify("bob");
    await act(async () => buttonText(browser, "Open conversation with Anna").click());
    expect(lookups).toEqual(["a"]);
    if (!sourceLast) await notify(latest === "same Bot" ? planner.id : latest === "unknown Bot" ? "removed" : "bob");
    if (refreshFirst) await finishRefresh();
    await act(async () => resolveAnna(latest === "missing source"));
    if (!refreshFirst) await finishRefresh();
    if (latest === "missing source") await waitForText(text, "This source has changed");
    if (latest === "source") await waitForText(text, "Original Anna");
    if (latest === "notification") await waitForText(text, "Original Robert");
    expect(opens).toEqual(latest === "source" ? ["anna"] : latest === "notification" ? ["bob"] : []);
  });
});

test("a foreign Bot citation cannot request metadata or a body", async () => {
  let reads = 0;
  await withSettingsResponses({
    "/bots/other/library/doc": () => reads++, "/bots/planner/library/doc": () => reads++,
  }, async (browser, start) => {
    initializeConnection(await daemonBootstrap());
    await start(["en"]);
    const button = await waitForSettingsElement(browser, 'button[title*="Terms"]') as BrowserButton;
    await act(async () => button.click());
    await waitForText(() => browser.document.body.textContent, "This source has changed");
    expect(reads).toBe(0);
  }, citedReply(passage, "other"), 20);
});

test.each([
  ["invoice.pdf", "application/pdf"],
  ["agreement.docx", "application/vnd.openxmlformats-officedocument.wordprocessingml.document"],
])("Timeline saves a retained %s without a Library entry or inline preview", async (name, mediaType) => {
  const save = spyOn(commands, "downloadDaemonAttachment").mockResolvedValue({ status: "ok", data: {
    connectionGeneration: "0", status: 200, outcome: { kind: "success", value: name },
  } });
  try {
    await withSettingsResponses({}, async (browser, start) => {
      initializeConnection(await daemonBootstrap());
      await start(["en"]);
      const button = await waitForSettingsElement(browser, `button[title="View ${name}"]`) as BrowserButton;
      await act(async () => button.click());
      await waitForText(() => browser.document.body.textContent, "Save submitted content");
      await act(async () => [...browser.document.querySelectorAll("button")].find(b => b.textContent === "Save submitted content")!.click());
      expect(save).toHaveBeenCalledWith(scope, { path: "/bots/planner/attachments/retained", filename: name }, null);
    }, <AgentMessageAttachments scope={scope} botId="planner" connected reuseDisabled={false} onReuse={() => {}}
      message={{ id: 1, role: "user", text: "Read this.", attachments: [{ id: "retained", name, mediaType, available: true }] }} />, 20);
  } finally {
    save.mockRestore();
  }
});

for (const surface of ["Library", "Conversation"]) {
  test.each([
    { encoding: "GBK", bytes: [0xd6, 0xd0, 0xce, 0xc4], expected: "中文" },
    { encoding: "four-byte GB18030", bytes: [0x95, 0x32, 0x82, 0x36], expected: "𠀀" },
    { encoding: "UTF-8 also valid as GB18030", bytes: [0xc3, 0xa9], expected: "é" },
    { encoding: "UTF-8 with BOM", bytes: [0xef, 0xbb, 0xbf, 0xc3, 0xa9], expected: "é" },
    { encoding: "invalid UTF-8 after BOM", bytes: [0xef, 0xbb, 0xbf, 0x81], expected: undefined },
    { encoding: "truncated GB18030", bytes: [0x81], expected: undefined },
    { encoding: "blank text", bytes: [0x20, 0x0a], expected: undefined },
    { encoding: "embedded NUL", bytes: [0x61, 0, 0x62], expected: undefined },
    { encoding: "PDF signature", bytes: [...new TextEncoder().encode(" %PDF-1.7")], expected: undefined },
  ])(`${surface} previews original attachment bytes ($encoding)`, async ({ bytes, expected }) => {
    const preview = spyOn(commands, "previewDaemonAttachment").mockResolvedValue({ status: "ok", data: {
      connectionGeneration: "0", status: 200, outcome: { kind: "success", value: {
        contentType: "text/plain", bytes: [...bytes],
      } },
    } });
    try {
      const library = surface === "Library";
      await withSettingsResponses({
        "/bots/planner/library": libraryPage,
        "/bots/planner/library/doc": { bot_id: "planner", item: libraryFile },
      }, async (browser, start) => {
        initializeConnection(await daemonBootstrap());
        await start(["en"]);
        const title = library ? "notes.txt" : "View notes.txt";
        const button = await waitForSettingsElement(browser, `button[title="${title}"]`) as BrowserButton;
        await act(async () => button.click());
        if (expected === undefined) {
          await waitForText(() => browser.document.body.textContent, "Content unavailable");
          expect(browser.document.querySelector('[role="dialog"] pre')).toBeNull();
        } else {
          const content = await waitForSettingsElement(browser, '[role="dialog"] pre');
          expect(content.textContent).toBe(expected);
        }
      }, library ? <BotLibrary scope={scope} botId="planner" /> :
        <AgentMessageAttachments scope={scope} botId="planner" connected reuseDisabled={false} onReuse={() => {}}
          message={{ id: 1, role: "user", text: "Read this.", attachments: [
            { id: "asset", name: "notes.txt", mediaType: "text/plain", available: true },
          ] }} />, 20);
    } finally {
      preview.mockRestore();
    }
  });
}

test("Library keeps an original transfer across unrelated refreshes and cancels on revocation", async () => {
  const pending = Promise.withResolvers<void>();
  const cancel = spyOn(commands, "cancelDaemonRequest").mockResolvedValue({ status: "ok", data: null });
  const save = spyOn(commands, "downloadDaemonAttachment").mockImplementation(async () => {
    await pending.promise;
    return { status: "ok", data: { connectionGeneration: "0", status: 200, outcome: { kind: "success", value: "notes.txt" } } };
  });
  const preview = spyOn(commands, "previewDaemonAttachment").mockResolvedValue({ status: "ok", data: {
    connectionGeneration: "0", status: 200, outcome: { kind: "success", value: { contentType: "text/plain", bytes: [65] } },
  } });
  let removed = false;
  try {
    await withSettingsResponses({
      "/bots/planner/library": libraryPage,
      "/bots/planner/library/doc": () => removed ? new Response(null, { status: 404 }) : { bot_id: "planner", item: libraryFile },
    }, async (browser, start, client) => {
      initializeConnection(await daemonBootstrap());
      await start(["en"]);
      const text = () => browser.document.body.textContent;
      const click = (label: string) => act(async () => [...browser.document.querySelectorAll("button")].find(b => b.textContent === label)!.click());
      await waitForText(text, "notes.txt");
      await click("notes.txt");
      await waitForText(text, "Save original");
      await click("Save original");
      const id = save.mock.calls[0]![2];
      await act(async () => { await refreshBotLibraries(client, scope); });
      await waitForText(text, "Save original");
      expect(cancel.mock.calls.some(([request]) => request.cancellationId === id)).toBe(false);
      removed = true;
      await act(async () => { await refreshBotLibraries(client, scope); });
      await waitForText(text, "This source has changed");
      expect(cancel.mock.calls.some(([request]) => request.cancellationId === id)).toBe(true);
    }, <BotLibrary scope={scope} botId="planner" />, 20);
  } finally {
    pending.resolve(); save.mockRestore(); cancel.mockRestore(); preview.mockRestore();
  }
});

test("Library previews the native original and checks the document again before saving or opening", async () => {
  let item = libraryFile;
  const preview = spyOn(commands, "previewDaemonAttachment").mockResolvedValue({ status: "ok", data: {
    connectionGeneration: "0", status: 200, outcome: { kind: "success", value: {
      contentType: "text/plain; charset=utf-8", bytes: Array.from(new TextEncoder().encode("Paired contents")),
    } },
  } });
  const save = spyOn(commands, "downloadDaemonAttachment").mockResolvedValue({ status: "ok", data: {
    connectionGeneration: "0", status: 200, outcome: { kind: "success", value: "notes.txt" },
  } });
  const open = spyOn(commands, "openDaemonAttachment").mockResolvedValue({ status: "ok", data: {
    connectionGeneration: "0", status: 200, outcome: { kind: "success", value: null },
  } });
  try {
    await withSettingsResponses({
      "/bots/planner/library": libraryPage,
      "/bots/planner/library/doc": () => ({ bot_id: "planner", item }),
    }, async (browser, start) => {
      initializeConnection(await daemonBootstrap());
      await start(["en"]);
      const text = () => browser.document.body.textContent;
      const click = (label: string) => act(async () => [...browser.document.querySelectorAll("button")].find(button => button.textContent === label)!.click());
      await waitForText(text, "notes.txt");
      await click("notes.txt");
      await waitForText(text, "Paired contents");
      const path = "/bots/planner/attachments/asset";
      expect(preview).toHaveBeenCalledWith(scope, path, expect.any(String));
      await click("Save original");
      await waitForText(text, "File saved.");
      expect(save).toHaveBeenCalledWith(scope, { path, filename: "notes.txt" }, expect.any(String));
      await click("Open original");
      expect(open).toHaveBeenCalledWith(scope, path, expect.any(String));
      item = { ...item, document_revision: 2 };
      await click("Open original");
      await waitForText(text, "This source has changed");
      expect(text()).not.toContain("Paired contents");
      expect(open).toHaveBeenCalledTimes(1);
    }, <BotLibrary scope={scope} botId="planner" />, 20);
  } finally {
    preview.mockRestore(); save.mockRestore(); open.mockRestore();
  }
});

test("Library cancels native reads when navigating away and discards late original bytes", async () => {
  const pending = Promise.withResolvers<Awaited<ReturnType<typeof commands.previewDaemonAttachment>>>();
  const preview = spyOn(commands, "previewDaemonAttachment").mockReturnValue(pending.promise);
  try {
    await withSettingsResponses({
      "/bots/planner/library": libraryPage,
      "/bots/planner/library/doc": { bot_id: "planner", item: libraryFile },
      "/bots/writer/library": { ...libraryPage, bot_id: "writer", items: [] },
    }, async (browser, start) => {
      initializeConnection(await daemonBootstrap());
      const cancel = spyOn(commands, "cancelDaemonRequest").mockResolvedValue({ status: "ok", data: null });
      try {
        await start(["en"], <BotLibrary scope={scope} botId="planner" />);
        const button = await waitForSettingsElement(browser, 'button[title="notes.txt"]') as BrowserButton;
        await act(async () => button.click());
        await waitForText(() => preview.mock.calls[0]?.[1] ?? "", "attachments/asset");
        await start(["en"], <BotLibrary scope={scope} botId="writer" />);
        expect(cancel).toHaveBeenCalledWith({ ...scope, cancellationId: preview.mock.calls[0]![2] });
        await act(async () => pending.resolve({ status: "ok", data: { connectionGeneration: "0", status: 200,
          outcome: { kind: "success", value: { contentType: "text/plain", bytes: [111, 108, 100] } } } }));
        await waitForText(() => browser.document.body.textContent, "Library is empty");
        expect(browser.document.body.textContent).not.toContain("old");
      } finally {
        cancel.mockRestore();
      }
    }, null, 20);
  } finally {
    preview.mockRestore();
  }
});

test("Library confirms a single removal, restores a rejected item and reconciles a retry", async () => {
  const pending = Promise.withResolvers<Response>();
  let deletes = 0;
  await withSettingsResponses({
    "/bots/planner/library": () => deletes < 2 ? libraryPage : { ...libraryPage, items: [] },
    "DELETE /bots/planner/library/doc": () => ++deletes === 1 ? pending.promise : new Response(null, { status: 204 }),
  }, async (browser, start) => {
    initializeConnection(await daemonBootstrap());
    await start(["en"]);
    const text = () => browser.document.body.textContent;
    const click = async (selector: string) => {
      const button = await waitForSettingsElement(browser, selector) as BrowserButton;
      await act(async () => button.click());
    };
    const ask = () => click('button[aria-label="Remove notes.txt"]');
    const confirm = () => click('[data-slot="alert-dialog-action"]');
    await ask();
    await waitForText(text, "Remove from Library?");
    expect(deletes).toBe(0);
    await click('[data-slot="alert-dialog-cancel"]');
    expect(deletes).toBe(0);
    await ask();
    await confirm();
    expect(browser.document.querySelector('[data-slot="item-title"]')).toBeNull();
    await act(async () => pending.resolve(Response.json({ message: "private detail" }, { status: 500 })));
    await waitForText(text, "Couldn’t remove this item");
    expect(text()).not.toContain("private detail");
    await ask();
    await confirm();
    await waitForText(text, "Removed from Library.");
    expect(deletes).toBe(2);
    expect(browser.document.querySelector('[data-slot="item-title"]')).toBeNull();
  }, <BotLibrary scope={scope} botId="planner" />, 20);
});

test("Library browses by calendar day, filters, retries and keeps ranked search order across pages", async () => {
  const entry = (title: string, created_local: string, parse_status: string) => ({
    title, filename: title, document_id: title, created_at: Date.parse(created_local), created_local, parse_status,
    source_status: "available", kind: "file", origin: "library_upload",
  });
  const today = entry("Today.docx", "2026-03-15T00:01:00-04:00", "ready");
  const recent = entry("Report.xlsx", "2026-03-14T23:59:00-04:00", "running");
  const older = entry("Scan.pdf", "2026-03-07T23:59:00-05:00", "needs_ocr");
  const page = { bot_id: "planner", library_revision: 7, local_now: "2026-03-15T00:02:00-04:00", next_cursor: null };
  let fail = true;
  const searches: unknown[] = [];
  await withSettingsResponses({
    "/bots/planner/library": (_: RequestInit, params: URLSearchParams) => {
      if (params.get("filter") === "media") return { ...page, items: [] };
      if (params.get("filter") === "files") return { ...page, items: [recent] };
      if (fail) return Response.json({ message: "private diagnostic" }, { status: 500 });
      return { ...page, items: [older, today, recent, entry("Draft.pdf", "2026-03-12T10:00:00-04:00", "unsupported_pending"),
        entry("Data.csv", "2026-03-11T10:00:00-04:00", "failed"), { ...recent, title: "Notes.md", document_id: "link", source_status: "disconnected" }] };
    },
    "POST /bots/planner/library/search": (options: RequestInit) => {
      const search = JSON.parse(String(options.body));
      searches.push(search);
      return search.cursor ? { ...page, items: [older, recent] } : { ...page, items: [older, today], next_cursor: "next" };
    },
  }, async (browser, start) => {
    initializeConnection(await daemonBootstrap());
    await start(["en"]);
    const text = () => browser.document.body.textContent;
    const click = (label: string) => act(async () => [...browser.document.querySelectorAll("button")].find(button => button.textContent === label)!.click());
    const labels = (selector: string) => [...browser.document.querySelectorAll(selector)].map(element => element.textContent);
    await waitForText(text, "Couldn’t load the Library.");
    expect(text()).not.toContain("private diagnostic");
    fail = false;
    await click("Retry");
    await waitForText(text, today.title);
    expect(labels("h2")).toEqual(["Today", "Previous 7 Days", "Older"]);
    expect(labels('[data-slot="badge"]')).toEqual(["Ready", "Indexing", "Disconnected", "Not yet supported", "Failed", "OCR needed"]);
    await click("Media");
    await waitForText(text, "No matching items.");
    await click("Files");
    await waitForText(text, recent.title);
    const input = browser.document.querySelector<BrowserInput>('input[type="search"]')!;
    await act(async () => changeInput(browser, input, "one"));
    await act(async () => changeInput(browser, input, "  quarterly  "));
    expect(text()).toContain("Loading Library…");
    expect(text()).not.toContain(recent.title);
    await waitForText(text, "Load more");
    await click("Load more");
    await waitForText(text, recent.title);
    expect(labels("h2")).toEqual([]);
    expect(labels('[data-slot="item-title"]')).toEqual([older.title, today.title, recent.title]);
    expect(searches).toEqual([{ query: "quarterly", filter: "files" }, { query: "quarterly", filter: "files", cursor: "next" }]);
  }, <BotLibrary scope={scope} botId="planner" />, 20);
});

test("Library thumbnails use the native asset route and discard a late response after switching Bots", async () => {
  const late = Promise.withResolvers<void>();
  const preview = spyOn(commands, "previewDaemonAttachment").mockImplementation(async (_, path) => {
    if (path.includes("/first/")) await late.promise;
    return { status: "ok", data: { connectionGeneration: "0", status: 200,
      outcome: { kind: "success", value: { contentType: "image/png", bytes: [137, 80, 78, 71] } } } };
  });
  const page = (id: string) => ({ bot_id: id, library_revision: 1, local_now: "2026-04-01T10:00:00Z", next_cursor: null,
    items: [{ title: id === "first" ? "first.png" : "second.pdf", document_id: "same", document_revision: 1, asset_id: "asset", source_status: "available",
      kind: id === "first" ? "image" : "file", media_type: id === "first" ? "image/png" : "application/pdf",
      parse_status: "needs_ocr", created_at: 1, created_local: "2026-04-01T09:00:00Z" }] });
  try {
    await withSettingsResponses({ "/bots/first/library": page("first"), "/bots/second/library": page("second") }, async (browser, start) => {
      showAvatars();
      initializeConnection(await daemonBootstrap());
      await start(["en"], <BotLibrary scope={scope} botId="first" />);
      await waitForText(() => preview.mock.calls[0]?.[1] ?? "", "/first/");
      expect(preview).toHaveBeenCalledWith(scope, "/bots/first/attachments/asset/thumbnail", expect.any(String));
      await start(["en"], <BotLibrary scope={scope} botId="second" />);
      const image = await waitForSettingsElement(browser, 'img[src^="blob:"]');
      const url = image.getAttribute("src");
      await act(async () => late.resolve());
      expect(browser.document.body.textContent).not.toContain("first.png");
      expect(image.getAttribute("src")).toBe(url);
      expect(preview).toHaveBeenCalledTimes(2);
    }, null, 20);
  } finally {
    late.resolve();
    preview.mockRestore();
  }
});

test("Bot details stay open outside, move independently of navigation and restore focus after closing", async () => {
  const { closeBotDetails, setAppearanceMode } = await import("../src/lib/appUiStore.ts");
  const bot = { id: "planner", name: "Planner", duties: null, avatar: metheusAvatar };
  const daemon: LocalDaemonInfo = { baseUrl, paired: false, mode: "manual", managed: false };
  await withSettingsResponses({
    "/health": daemonHealth,
    "/bots": [bot],
    "/bots/planner": { bot, cursor: "0", hasEarlier: false, unsettled: [], work: [], provisional: [], items: [] },
    "/bots/planner/scheduled-tasks": { plans: [], failures: [] },
    "/settings": configuredSettings,
    "/bots/planner/library": { bot_id: bot.id, library_revision: 0, items: [], next_cursor: null, local_now: "2026-04-01T09:00:00Z" },
  }, async (browser, start) => {
    initializeConnection(await daemonBootstrap());
    await start(["en"]);
    const trigger = 'button[aria-label="Bot details"]';
    const toggle = await waitForSettingsElement(browser, trigger) as BrowserButton;
    expect(toggle.textContent).toBe("Planner");
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    expect(toggle.closest("h1")?.getAttribute("title")).toBe("Planner");
    await act(async () => setAppearanceMode("light"));
    const colors = avatarColors(toggle, 32);
    expect(colors).toContain(metheusAvatar.colors.flame);
    const selected = await waitForSettingsElement(browser, 'nav [aria-current="page"][aria-label="Planner"]');
    expect(avatarColors(selected, 52)).toEqual(colors);
    const details = browser.document.querySelector('[data-slot="sidebar"][data-side="right"]')!;
    expect(details.getAttribute("data-collapsible")).toBe("offcanvas");
    expect(details.querySelector("#scheduled-tasks")).toBeNull();
    await act(async () => toggle.click());
    const drawer = await waitForSettingsElement(browser, "#scheduled-tasks");
    expect(details.getAttribute("data-state")).toBe("expanded");
    expect(details.contains(drawer)).toBe(true);
    expect(avatarColors(drawer, 80)).toEqual(colors);
    expect(drawer.querySelector("[data-part][transform]")).toBeTruthy();
    expect(browser.document.querySelector(trigger)).toBeNull();
    expect(drawer.querySelector("h1")?.textContent).toBe("Planner");
    expect(drawer.querySelector('button[aria-label="Bot actions"]')).toBeNull();
    const tabs = [...drawer.querySelectorAll<BrowserButton>('[role="tab"]')];
    expect(tabs.map(tab => tab.textContent)).toEqual(["Overview", "Library", "Settings"]);
    expect(drawer.querySelector('[role="tab"][aria-selected="true"]')?.textContent).toBe("Overview");
    await act(async () => setAppearanceMode("dark"));
    expect(browser.document.documentElement.style.colorScheme).toBe("dark");
    expect(avatarColors(drawer, 80)).toEqual(colors);
    expect(browser.document.querySelectorAll('button[aria-label="Toggle Sidebar"]')).toHaveLength(0);
    const divider = browser.document.querySelector<BrowserElement>('[role="separator"][aria-label="Sidebar"]')!;
    expect(divider.childElementCount).toBe(0);
    expect(browser.document.querySelectorAll('[data-sidebar="header"] button[aria-label="Add"]')).toHaveLength(1);
    expect(browser.document.querySelector('[data-sidebar="footer"] button[aria-label="Add"]')).toBeNull();
    // Happy DOM has no layout. Give the resizable panels a measurable horizontal axis.
    for (const panel of browser.document.querySelectorAll("[data-panel]")) {
      Object.defineProperty(panel, "offsetWidth", { value: 512 });
    }
    await act(async () => { divider.focus(); divider.click(); });
    expect(drawer.isConnected).toBe(true);
    expect(browser.document.activeElement).toBe(divider);
    await act(async () => {
      divider.dispatchEvent(new browser.KeyboardEvent("keydown", { key: "b", ctrlKey: true, bubbles: true }));
    });
    expect(avatarColors(selected, 48)).toEqual(colors);
    expect(browser.document.querySelector('[data-sidebar="header"] button[aria-label="Add"]')).toBeNull();
    expect(browser.document.querySelectorAll('[data-sidebar="footer"] button[aria-label="Add"]')).toHaveLength(1);
    expect(browser.document.querySelector('[data-sidebar="footer"] button[aria-label="Toggle Sidebar"]')).toBeNull();
    await act(async () => {
      divider.dispatchEvent(new browser.KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    });
    expect(avatarColors(selected, 52)).toEqual(colors);
    expect(browser.document.querySelector('[data-sidebar="header"] button[aria-label="Add"]')).not.toBeNull();
    const expectRestored = () => {
      expect(browser.document.querySelector("#scheduled-tasks")).toBeNull();
      const restored = browser.document.querySelector<BrowserButton>(trigger)!;
      expect(browser.document.activeElement === restored).toBe(true);
      expect(avatarColors(restored, 32)).toEqual(colors);
      return restored;
    };
    expect(details.getAttribute("data-state")).toBe("expanded");
    expect(drawer.isConnected).toBe(true);
    // Happy DOM doesn't run CSS transitions. Keep the exit pending, then reverse it.
    const exit = Promise.withResolvers<void>();
    const popup = details.querySelector('[data-slot="sidebar-container"]')!;
    Object.defineProperty(popup, "getAnimations", { configurable: true, value: () => [{ finished: exit.promise }] });
    await act(async () => tabs[1]!.click());
    const libraryInput = await waitForSettingsElement(browser, 'input[aria-label="Search Library"]') as BrowserInput;
    await act(async () => libraryInput.focus());
    expect(browser.document.activeElement).toBe(libraryInput);
    const close = drawer.querySelector<BrowserButton>('button[aria-label="Close drawer"]')!;
    await act(async () => { close.focus(); close.click(); });
    expect(details.getAttribute("data-collapsible")).toBe("offcanvas");
    expect(drawer.closest("[inert]")).toBeTruthy();
    const reopen = browser.document.querySelector<BrowserButton>(trigger)!;
    await act(async () => reopen.click());
    await act(async () => exit.resolve());
    Reflect.deleteProperty(popup, "getAnimations");
    expect(drawer.isConnected).toBe(true);
    expect(drawer.closest("[inert]")).toBeNull();
    await act(async () => {
      browser.document.dispatchEvent(new browser.KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    await act(async () => expectRestored().click());
    await act(async () => closeBotDetails());
    expectRestored();
    await start(["en"]);
    const restored = await waitForSettingsElement(browser, 'nav [aria-current="page"][aria-label="Planner"]');
    expect(avatarColors(restored, 52)).toEqual(colors);
    expect(browser.document.querySelectorAll('[data-sidebar="header"] button[aria-label="Add"]')).toHaveLength(1);
  }, <TooltipProvider><AgentDesktop daemon={daemon} paired baseUrl={baseUrl} /></TooltipProvider>);
});

test("a failed delete keeps the Bot, then a lost DELETE response reconciles cleanup across Bot switches", async () => {
  const { setBotAction, selectBot } = await import("../src/lib/appUiStore.ts");
  const bot = { id: "removed", name: "Drafts", duties: null, allowAutonomousTaskCreation: false };
  const other = { ...bot, id: "other", name: "Survivor" };
  const snapshot = (bot: typeof other) => ({ bot, cursor: "0", hasEarlier: false, unsettled: [], work: [], provisional: [], items: [] });
  let committed = false;
  let attempts = 0;
  await withSettingsResponses({
    "/health": { ...daemonHealth, protocolVersion: 20 },
    "/settings": configuredSettings, "/spaces": [], "/bots": () => committed ? [other] : [bot, other],
    "/bots/removed": snapshot(bot), "/bots/other": snapshot(other),
    "/bot-deletions": () => committed ? [{ bot: bot.id, state: "cleaning" }] : [],
    "DELETE /bots/removed": () => {
      if (++attempts === 1) return Response.json({ code: "storage_failed" }, { status: 500 });
      committed = true;
      throw new Error("lost response");
    },
  }, async (browser, start) => {
    initializeConnection(await daemonBootstrap());
    await start(["en"]);
    await waitForSettingsElement(browser, 'h1[title="Drafts"]');
    await act(async () => setBotAction({ kind: "delete", bot }));
    try {
      const dialog = await waitForSettingsElement(browser, '[role="alertdialog"]');
      const confirm = [...dialog.querySelectorAll("button")].find(button => button.textContent?.includes("Delete Bot permanently"))!;
      await act(async () => confirm.click());
      const failure = await waitForSettingsElement(browser, '[role="alertdialog"] [role="alert"]');
      expect(failure.textContent).toContain("Deletion failed. The Bot is still available.");
      expect(browser.document.querySelector('h1[title="Drafts"]')).toBeTruthy();
      await act(async () => selectBot(baseUrl, other.id));
      await act(async () => confirm.click());
      await waitForSettingsElement(browser, 'h1[title="Survivor"]');
      const notice = await waitForSettingsElement(browser, 'main [data-slot="alert"][role="status"]');
      expect(notice.textContent).toContain("Cleanup is in progress");
      expect(notice.textContent).not.toContain("Drafts");
      expect(browser.document.querySelector('[role="alertdialog"]')).toBeNull();
      expect(attempts).toBe(2);
    } finally {
      await act(async () => setBotAction(undefined));
    }
  }, workspace(), 20);
});

test.each([["same connection", false], ["changed connection", true]] as const)("a 204 requires fresh cleanup evidence (%s)", async (_, switched) => {
  const { setBotAction } = await import("../src/lib/appUiStore.ts");
  const bot = { id: "drafts", name: "Drafts", duties: null, allowAutonomousTaskCreation: false };
  const stale = Promise.withResolvers<[]>();
  let committed = false;
  let checks = 0;
  await withSettingsResponses({
    "/health": { ...daemonHealth, protocolVersion: 20 },
    "/settings": configuredSettings, "/spaces": [], "/bots": () => committed ? [] : [bot],
    "/bots/drafts": { bot, cursor: "0", unsettled: [], work: [], provisional: [], items: [] },
    "/bot-deletions": () => {
      if (!committed) return stale.promise;
      if (++checks === 1) throw new Error("status unavailable");
      return [];
    },
    "DELETE /bots/drafts": async () => {
      committed = true;
      if (switched) initializeConnection({ ...await daemonBootstrap(), connectionGeneration: "1" });
      return new Response(null, { status: 204 });
    },
  }, async (browser, start) => {
    const bootstrap = await daemonBootstrap();
    initializeConnection(bootstrap);
    await start(["en"]);
    await waitForSettingsElement(browser, 'h1[title="Drafts"]');
    await act(async () => setBotAction({ kind: "delete", bot }));
    try {
      const dialog = await waitForSettingsElement(browser, '[role="alertdialog"]');
      const confirm = [...dialog.querySelectorAll("button")].find(button => button.textContent?.includes("Delete Bot permanently"))!;
      await act(async () => confirm.click());
      await act(async () => stale.resolve([]));
      expect(committed).toBeTrue();
      expect(browser.document.body.textContent).not.toContain("Permanent deletion complete");
      if (switched) {
        expect(checks).toBe(0);
        return;
      }
      const check = await waitForSettingsElement(browser, 'button[aria-label="Check deletion status"]') as BrowserButton;
      await act(async () => check.click());
      const done = await waitForSettingsElement(browser, 'main [role="status"] button[aria-label="Close"]');
      expect(done.closest('[role="status"]')?.textContent).toContain("Permanent deletion complete");
    } finally {
      initializeConnection(bootstrap);
      await act(async () => setBotAction(undefined));
    }
  }, workspace(), 20);
});

test("a reconnected desktop can retry a failed deletion even with no Bots left", async () => {
  let pending = true;
  await withSettingsResponses({
    "/health": { ...daemonHealth, protocolVersion: 20 },
    "/settings": configuredSettings, "/spaces": [], "/bots": [],
    "/bot-deletions": () => pending ? [{ bot: "gone", state: "failed" }] : [],
    "POST /bot-deletions/gone/retry": () => {
      pending = false;
      throw new Error("lost response");
    },
  }, async (browser, start) => {
    initializeConnection(await daemonBootstrap());
    await start(["en"]);
    const retry = await waitForSettingsElement(browser, 'main [role="alert"] button[aria-label="Retry cleanup"]') as BrowserButton;
    expect(retry.closest('[role="alert"]')?.textContent).toContain("Local data may remain");
    await act(async () => retry.click());
    const done = await waitForSettingsElement(browser, 'main [role="status"] button[aria-label="Close"]');
    expect(done.closest('[role="status"]')?.textContent).toContain("Permanent deletion complete");
    expect(pending).toBeFalse();
  }, workspace(), 20);
});

test("actionable notification destinations select the correct Bot and drawer", async () => {
  const { closeBotDetails, openBotDetails, queueNotificationTarget } = await import("../src/lib/appUiStore.ts");
  const chat = { id: "chat", name: "Chat Bot", duties: null };
  const reports = { id: "reports", name: "Reports Bot", duties: null };
  const snapshot = (bot: typeof chat) => ({ bot, cursor: "0", hasEarlier: false, unsettled: [], work: [], provisional: [], items: [] });
  const daemon: LocalDaemonInfo = { baseUrl, paired: false, mode: "manual", managed: false };
  await withSettingsResponses({
    "/health": daemonHealth,
    "/bots": [chat, reports],
    "/bots/chat": snapshot(chat),
    "/bots/reports": snapshot(reports),
    "/bots/reports/scheduled-tasks": { plans: [], failures: [{
      task: "old-plan", run: "failed-run", taskName: "Build reports", problem: { code: "scheduled_action_failed", message: "Operator diagnostic" },
      deletedOneTimePlan: true, failedAt: 0, settingsShortcut: null,
    }] },
    "/settings": configuredSettings,
  }, async (browser, start) => {
    const activation = { bot: reports.id, destination: "scheduled_tasks", requestId: null } as const;
    initializeConnection(await daemonBootstrap());
    await start(["en"]);
    await waitForSettingsElement(browser, 'h1[title="Chat Bot"]');
    await act(async () => queueNotificationTarget({ ...scope, connectionGeneration: "999" }, activation));
    expect(browser.document.querySelector("#scheduled-tasks")).toBeNull();
    try {
      await act(async () => queueNotificationTarget(scope, activation));
      const failure = await waitForSettingsElement(browser, "#scheduled-tasks h4");
      expect(failure.textContent).toBe("Build reports");
      expect(browser.document.querySelector("h1")?.textContent).toBe("Reports Bot");
      await act(async () => openBotDetails(reports.id, "settings"));
      expect(browser.document.querySelector("#bot-autonomous-tasks")).toBeTruthy();
      await act(async () => queueNotificationTarget(scope, activation));
      expect((await waitForSettingsElement(browser, "#scheduled-tasks h4")).textContent).toBe("Build reports");
      await act(async () => queueNotificationTarget(scope, { ...activation, bot: chat.id, destination: "conversation" }));
      await waitForSettingsElement(browser, 'h1[title="Chat Bot"]');
      expect(browser.document.querySelector("#scheduled-tasks")).toBeNull();
    } finally {
      await act(async () => closeBotDetails());
    }
  }, <TooltipProvider><AgentDesktop daemon={daemon} paired baseUrl={baseUrl} /></TooltipProvider>);
});

test("Settings sections render localized chrome alongside saved rules", async () => {
  await withSettingsResponses({
    "/settings": { active: null, storedCredentials: { openai: false, anthropic: false }, writable: true } satisfies AgentSettings,
    "/settings/providers": { configurations: [], currentId: null } satisfies ProviderConfigurations,
    "/settings/bot-permissions": {
      mode: "automatic_review", alwaysAsk: ["Ask before sending email"], allowWithoutAsking: [],
    } satisfies BotPermissionSettings,
  }, async (browser, start) => {
    await start(["zh-TW"]);
    await waitForSettingsElement(browser, "textarea");
    expect(browser.document.querySelector("#settings-providers")?.textContent).toBe("模型供應商設定");
    expect(browser.document.querySelector("form")?.getAttribute("aria-label")).toBe("Bot 權限");
    expect(browser.document.querySelector('label[for="rules-always-ask"]')?.textContent).toBe("一律詢問");
    expect(browser.document.querySelector("textarea")?.value).toBe("Ask before sending email");
  }, <><ProviderSettings scope={scope} /><BotPermissions scope={scope} /></>);
});

test("activating a Provider Configuration updates another Agent Settings subscriber", async () => {
  const { useAgentSettings } = await import("../src/lib/providerSettings.ts");
  function ActiveProvider() {
    const { data } = useAgentSettings(scope);
    return <output data-active-model={data?.active?.model}>{data?.active?.model ?? "No active provider"}</output>;
  }

  const configuration = {
    id: "custom", revision: 0, name: "Fixture", baseUrl: "https://models.example/v1",
    model: "custom-model", authentication: "none", hasApiKey: false,
  } satisfies ProviderConfigurations["configurations"][number];
  const initialSettings = {
    active: { provider: "openai", model: "original-model", source: "saved" },
    storedCredentials: { openai: true, anthropic: false }, writable: true,
  } satisfies AgentSettings;
  const configurations = { configurations: [configuration], currentId: null };
  const responses: Record<string, unknown> = {
    "/settings": initialSettings,
    "/settings/providers": configurations,
    "POST /settings/providers/custom/activate": { ...configurations, currentId: "custom" },
  };

  await withSettingsResponses(responses, async (browser, start) => {
    await start(["en"]);
    const activate = await waitForSettingsElement(browser, 'button[aria-label="Set as current (Fixture)"]');
    expect(browser.document.querySelector("output")?.textContent).toBe("original-model");

    responses["/settings"] = {
      ...initialSettings, active: { provider: "custom", model: "custom-model", name: "Fixture", source: "saved" },
    } satisfies AgentSettings;
    await act(async () => (activate as BrowserElement).click());
    await waitForSettingsElement(browser, 'output[data-active-model="custom-model"]');
    expect(browser.document.querySelector("output")?.textContent).toBe("custom-model");
  }, <><ActiveProvider /><ProviderSettings scope={scope} /></>);
});

const diagnostic = "English diagnostic from the Agent Daemon";

function expectFieldProblem(browser: Window, control: Element, message: string) {
  expect(control.getAttribute("aria-invalid")).toBe("true");
  const descriptions = control.getAttribute("aria-describedby")?.split(" ") ?? [];
  expect(descriptions.map(id => browser.document.getElementById(id)?.textContent).join(" ")).toContain(message);
  expect(browser.document.body.textContent).not.toContain(diagnostic);
}

test.each([
  ["vault_host_invalid", "allowedHosts", 'textarea[name="allowedHosts"]', "ホスト名を入力してください"],
  ["vault_field_required", "fields.token.value", 'input[name="field:token"]', "この項目の値を入力してください"],
  ["vault_field_name_duplicate", "fields.1.name", 'input[placeholder="例 verification_code"]', "異なる項目名を入力してください"],
])("Vault Credential problems show %s at the relevant field", async (code, field, selector, message) => {
  await withSettingsResponses({
    "/settings/credential-vault": [],
    "POST /settings/credential-vault": Response.json({ code, field, message: diagnostic }, { status: 400 }),
  }, async (browser, start) => {
    await start(["ja"]);
    const add = await waitForSettingsElement(browser, 'section button:not([disabled])');
    await act(async () => (add as BrowserElement).click());
    const form = browser.document.querySelector('[role="dialog"] form')!;
    form.querySelector<BrowserInput>('input[name="name"]')!.value = "Test account";
    form.querySelector<BrowserTextarea>('textarea[name="allowedHosts"]')!.value = "work.example";
    form.querySelector<BrowserInput>('input[name="field:token"]')!.value = "fixture-token";
    await act(async () => form.dispatchEvent(new browser.Event("submit", { bubbles: true, cancelable: true })));
    const control = await waitForSettingsElement(browser, `${selector}[aria-invalid="true"]`);
    expectFieldProblem(browser, control as unknown as Element, message);
  }, <CredentialVault scope={scope} />);
});

test("a Credential Request shows rejected host bindings beside the host field", async () => {
  await withSettingsResponses({
    "/settings/credential-vault": [],
    "POST /credential-requests/host-bindings": Response.json({
      code: "vault_host_invalid", field: "allowedHosts", message: diagnostic,
    }, { status: 400 }),
  }, async (browser, start) => {
    await start(["ja"]);
    const control = await waitForSettingsElement(browser, 'textarea[aria-invalid="true"]');
    expectFieldProblem(browser, control as unknown as Element, "ホスト名を入力してください");
  }, <CredentialRequestCard scope={scope} disabled={false} request={{
    id: "capture", bot: "bot", kind: "custom", status: "pending", persistence: "vault",
    label: "Reports", reason: "Read reports", fields: [], allowedHosts: ["*.com"],
  }} />);
});

test("a Credential Request can retry checking hosts and shows unreadable response errors",  async () => {
  const preview = "POST /credential-requests/host-bindings";
  const responses: Record<string, unknown> = {
    "/settings/credential-vault": [],
    [preview]: new Response(diagnostic, { status: 502 }),
    "POST /bots/bot/credential-requests/capture": new Response(diagnostic, { status: 502 }),
  };
  await withSettingsResponses(responses, async (browser, start) => {
    await start(["en"]);
    const hosts = await waitForSettingsElement(browser, 'textarea[aria-invalid="true"]');
    expectFieldProblem(browser, hosts as unknown as Element, "The address did not return a valid Agent Daemon response.");
    const retry = [...browser.document.querySelectorAll("button")].find(button => button.textContent === "Try again")!;
    responses[preview] = ["api.example.test"];
    await act(async () => retry.click());
    const submit = await waitForSettingsElement(browser, 'button[type="submit"]:not([disabled])');
    await act(async () => (submit as BrowserElement).click());
    const notice = await waitForSettingsElement(browser, '[role="alert"]');
    expect(notice.textContent).toContain("The address did not return a valid Agent Daemon response.");
    expect(notice.querySelector("button")).toBeNull();
    expect(browser.document.body.textContent).not.toContain(diagnostic);
  }, <CredentialRequestCard scope={scope} disabled={false} request={{
    id: "capture", bot: "bot", kind: "custom", status: "pending", persistence: "ephemeral",
    label: "Reports", reason: "Read reports", fields: [], allowedHosts: ["api.example.test"],
  }} />);
});

test("an incomplete Credential Request preserves entered values and identifies the missing field", async () => {
  await withSettingsResponses({ "/settings/credential-vault": [] }, async (browser, start) => {
    await start(["ja"]);
    const form = browser.document.querySelector("form")!;
    const username = form.querySelector<BrowserInput>('input[name="username"]')!;
    const password = form.querySelector<BrowserInput>('input[name="password"]')!;
    username.value = "Analyst";
    await act(async () => form.dispatchEvent(new browser.Event("submit", { bubbles: true, cancelable: true })));
    expect(username.value).toBe("Analyst");
    expectFieldProblem(browser, password as unknown as Element, "この項目の値を入力してください");
  }, <CredentialRequestCard scope={scope} disabled={false} request={{
    id: "capture", bot: "bot", kind: "login", status: "pending", persistence: "ephemeral",
    label: "Reports", reason: "Read reports", allowedHosts: [], fields: [
      { name: "username", label: "Username", secret: false }, { name: "password", label: "Password", secret: true },
    ],
  }} />);
});

test("a Credential Request explains why a Vault Credential needs a host binding", async () => {
  await withSettingsResponses({ "/settings/credential-vault": [] }, async (browser, start) => {
    await start(["en"]);
    const hosts = browser.document.querySelector("textarea")!;
    await act(async () => { hosts.focus(); hosts.blur(); });
    expectFieldProblem(browser, hosts as unknown as Element, "Add at least one host binding");
  }, <CredentialRequestCard scope={scope} disabled={false} request={{
    id: "capture", bot: "bot", kind: "login", status: "pending", persistence: "vault",
    label: "Reports", reason: "Read reports", allowedHosts: [], fields: [],
  }} />);
});

test("a Bot Permissions rejection identifies the rule list to correct", async () => {
  await withSettingsResponses({
    "/settings/bot-permissions": { mode: "automatic_review", alwaysAsk: [], allowWithoutAsking: [] },
    "PUT /settings/bot-permissions": Response.json({
      code: "permission_rules_invalid", field: "allowWithoutAsking", message: diagnostic,
    }, { status: 400 }),
  }, async (browser, start) => {
    await start(["ja"]);
    const runAll = await waitForSettingsElement(browser, 'form button[aria-pressed="false"]');
    await act(async () => (runAll as BrowserElement).click());
    const submit = await waitForSettingsElement(browser, 'button[type="submit"]:not([disabled])');
    await act(async () => (submit as BrowserElement).click());
    const field = await waitForSettingsElement(browser, '#rules-allow[aria-invalid="true"]');
    expectFieldProblem(browser, field as unknown as Element, "空白行は削除してください");
  }, <BotPermissions scope={scope} />);
});

test("a rejected Vault save tells the user which cleared secret to re-enter", async () => {
  const credential: VaultCredential = {
    handle: "vault:login", name: "Work account", description: null, kind: "login", revision: 1,
    allowedHosts: ["work.example"], requireApprovalOnUse: false, allowInQuery: false,
    fields: [{ name: "password", label: "Password", secret: true, hasValue: true }],
    createdAt: "2026-10-23T13:14:15Z", updatedAt: "2026-10-23T13:14:15Z", lastUsedAt: null,
  };
  await withSettingsResponses({
    "/settings/credential-vault": [credential],
    "PATCH /settings/credential-vault/vault%3Alogin": Response.json({ code: "vault_host_invalid", field: "allowedHosts", message: diagnostic }, { status: 400 }),
  }, async (browser, start) => {
    await start(["en"]);
    const edit = await waitForSettingsElement(browser, 'button[aria-label="Edit Work account"]');
    await act(async () => (edit as BrowserElement).click());
    const form = browser.document.querySelector('[role="dialog"] form')!;
    const password = form.querySelector<BrowserInput>('input[name="field:password"]')!;
    password.value = "replacement-fixture";
    const submit = () => act(async () => form.dispatchEvent(new browser.Event("submit", { bubbles: true, cancelable: true })));
    await submit();
    await waitForSettingsElement(browser, 'textarea[name="allowedHosts"][aria-invalid="true"]');
    expect(password.value).toBe("");
    await submit();
    expectFieldProblem(browser, password as unknown as Element, "Enter a value for this field.");
  }, <CredentialVault scope={scope} />);
});

test("a custom field error cannot hide a newer Vault revision conflict", async () => {
  const credential: VaultCredential = {
    handle: "vault:login", name: "Work account", description: null, kind: "login", revision: 1,
    allowedHosts: ["work.example"], requireApprovalOnUse: false, allowInQuery: false, fields: [],
    createdAt: "2026-10-23T13:14:15Z", updatedAt: "2026-10-23T13:14:15Z", lastUsedAt: null,
  };
  await withSettingsResponses({
    "/settings/credential-vault": [credential],
    "PATCH /settings/credential-vault/vault%3Alogin": Response.json({ code: "vault_revision_conflict", message: diagnostic }, { status: 409 }),
  }, async (browser, start) => {
    await start(["en"]);
    const edit = await waitForSettingsElement(browser, 'button[aria-label="Edit Work account"]');
    await act(async () => (edit as BrowserElement).click());
    const form = browser.document.querySelector('[role="dialog"] form')!;
    const field = form.querySelector<BrowserInput>('input[placeholder="e.g. verification_code"]')!;
    await act(async () => {
      field.value = "username";
      field.dispatchEvent(new browser.Event("input", { bubbles: true }));
    });
    const addField = [...form.querySelectorAll("button")].find(button => button.textContent?.trim() === "Add field")!;
    await act(async () => addField.click());
    expectFieldProblem(browser, field as unknown as Element, "Enter a different field name");
    await act(async () => form.dispatchEvent(new browser.Event("submit", { bubbles: true, cancelable: true })));
    // The field error is already an alert, so wait for the conflict itself.
    await waitForText(() => form.textContent ?? "", "This Vault Credential has changed.");
    expect([...form.querySelectorAll("button")].some(button => button.textContent === "Reload")).toBe(true);
  }, <CredentialVault scope={scope} />);
});

test("the saved Credential Request host remedy opens Credential Vault settings", async () => {
  await withDesktop(async (browser, start) => {
    await start(["ja"], <ProblemDisplay problem={{ code: "credential_request_selection_hosts_invalid" }} />);
    const link = await waitForSettingsElement(browser, 'a[href="#/settings/credential-vault"]');
    expect(link.textContent).toBe("認証情報保管庫の設定を開く");
    await act(async () => (link as BrowserElement).click());
    expect(browser.location.hash).toBe("#/settings/credential-vault");
  });
});
