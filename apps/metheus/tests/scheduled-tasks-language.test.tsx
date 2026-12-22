import { expect, spyOn, test } from "bun:test";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Window, type HTMLButtonElement as BrowserButton } from "happy-dom";
import { act, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { BotDetails } from "../src/components/BotDetails.tsx";
import { createBotEdits } from "../src/components/BotEditor.tsx";
import { SidebarProvider } from "../src/components/ui/sidebar.tsx";
import { ScheduledTasks } from "../src/components/ScheduledTasks.tsx";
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
    IntersectionObserver: browser.IntersectionObserver, matchMedia: browser.matchMedia.bind(browser),
    requestAnimationFrame: browser.requestAnimationFrame.bind(browser),
    cancelAnimationFrame: browser.cancelAnimationFrame.bind(browser),
    ImageData: class { constructor(readonly data: Uint8ClampedArray) {} },
    IS_REACT_ACT_ENVIRONMENT: true,
  };
  const previous = Object.fromEntries(Object.keys(globals).map(key => [key, Reflect.get(globalThis, key)]));
  Object.assign(globalThis, globals);
  const query = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, enabled: tasks !== undefined } } });
  if (tasks) query.setQueryData(daemonQueries.scheduledTasks(scope, botId).queryKey, Array.isArray(tasks) ? { plans: tasks, failures: [] } : tasks);
  const root = createRoot(element as unknown as HTMLElement);
  const edits = createBotEdits();
  try {
    const render = async (id: string, connection: typeof scope) => act(async () => root.render(
      <QueryClientProvider client={query}>
        <DisplayLanguageProvider preferredLanguages={[language]}>
          <ChooseJapanese />
          {content ?? <SidebarProvider>
            <BotDetails key={id} edits={edits} openDetails={() => {}} details={{ botId: id, tab: "overview" }} scope={connection} bot={{ id, name: id, duties: null, allowAutonomousTaskCreation: true }}
              save={async () => {}} reload={() => {}} />
          </SidebarProvider>}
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


test("the open Scheduled Tasks panel updates its text and accessible names when Display Language changes", async () => {
  await withPanel([], async browser => {
    const panel = browser.document.querySelector("aside")!;
    expect(panel.querySelector("#scheduled-tasks-title")?.textContent).toBe("Scheduled Tasks");
    expect(panel.textContent).toContain("No scheduled tasks.");

    await act(async () => browser.document.querySelector("button")!.click());
    expect(panel.querySelector("#scheduled-tasks-title")?.textContent).toBe("スケジュールタスク");
    expect(panel.querySelector('button[aria-label="サイドパネルを閉じる"]')).toBeTruthy();
    expect(panel.querySelector('button[aria-label="アバターを編集"]')).toBeTruthy();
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
      const old = browser.document.querySelector("li")!;
      expect(old.textContent).toContain("The one-time plan was removed.");
      expect(old.textContent).toContain("A required Vault Credential or field is missing.");
      const shortcut = old.querySelector<BrowserButton>("button")!;
      await act(async () => shortcut.click());
      expect(browser.document.querySelector("output")?.textContent).toBe("credential-vault");
      await act(async () => closeSettings());
      const dismiss = old.querySelector<BrowserButton>("button[aria-label]")!;
      await act(async () => dismiss.click());
      await waitForText(() => browser.document.querySelector("li time")?.getAttribute("datetime") ?? "", "2026-04-01T00:00:01.000Z");
      expect(browser.document.querySelectorAll("li")).toHaveLength(1);
      expect(fetcher.mock.calls.map(([input, options]) => [input, options?.method ?? "GET"])).toEqual([
        [`${baseUrl}/bots/${botId}/scheduled-tasks/failures/old-run`, "DELETE"],
        [`${baseUrl}/bots/${botId}/scheduled-tasks`, "GET"],
      ]);
    }, <><ScheduledTasks scope={scope} botId={botId} /><SettingsSection /></>);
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
