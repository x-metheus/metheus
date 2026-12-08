import { expect, spyOn, test } from "bun:test";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Window, type HTMLButtonElement as BrowserButton } from "happy-dom";
import { act, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { ToolActivity } from "../src/components/AgentConversation.tsx";
import { ScheduledTasks, scheduledTasksKey } from "../src/components/ScheduledTasks.tsx";
import type { ScheduledRunFailure, ScheduledTask, ScheduledTasksList, ScheduleRecurrence, ToolProgress } from "../src/lib/agentDaemon.ts";
import { closeSettings, useAppUi } from "../src/lib/appUiStore.ts";
import { DisplayLanguageProvider, useDisplayLanguage } from "../src/lib/i18n/displayLanguage.tsx";
import { decodeProblem } from "../src/lib/problems.ts";
import { installNativeFixture } from "./helpers/native-daemon.ts";
import { waitForText } from "./helpers/waitForText.ts";

const baseUrl = "https://daemon.example";
const botId = "fixture-bot";

function ChooseJapanese() {
  const { setPreference } = useDisplayLanguage();
  return <button onClick={() => setPreference("ja")}>日本語</button>;
}

const scope = { expectedOrigin: baseUrl, connectionGeneration: "0" };

async function withPanel(tasks: ScheduledTask[] | ScheduledTasksList | undefined, run: (browser: Window) => Promise<void>, content?: ReactNode, language = "en") {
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
  if (tasks) query.setQueryData(scheduledTasksKey(baseUrl, botId), Array.isArray(tasks) ? { plans: tasks, failures: [] } : tasks);
  const root = createRoot(element as unknown as HTMLElement);
  try {
    await act(async () => root.render(
      <QueryClientProvider client={query}>
        <DisplayLanguageProvider preferredLanguages={[language]}>
          <ChooseJapanese />
          {content ?? <ScheduledTasks scope={scope} botId={botId} close={() => {}} />}
        </DisplayLanguageProvider>
      </QueryClientProvider>,
    ));
    await run(browser);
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
    expect(panel.querySelector("h2")?.textContent).toBe("Scheduled Tasks");
    expect(panel.textContent).toContain("No scheduled tasks.");

    await act(async () => browser.document.querySelector("button")!.click());
    expect(panel.querySelector("h2")?.textContent).toBe("スケジュールタスク");
    expect(panel.querySelector("button")?.getAttribute("aria-label")).toBe("スケジュールタスクを閉じる");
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
  id: "fixture-task", name: "Review reports", instructions: "Read the reports", nextOccurrence: null, running: false,
};

test("a missing webhook renders a localized problem with an action to reload Scheduled Tasks", async () => {
  const restoreNative = installNativeFixture({
    protocol: { version: 6 },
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

test("Conversation activity localizes failed Actions and interrupted Runs", async () => {
  const diagnostic = "An operator diagnostic";
  const failed: ToolProgress = {
    id: "failed-action", kind: "scheduled_task", name: "Review reports", status: "failed", subagent: true,
    problem: { code: "scheduled_action_invalid_findings", message: diagnostic },
    retry: { desktop: false, outcomeUnknown: false },
  };
  const interrupted: ToolProgress = {
    id: "interrupted-run", kind: "scheduled_task", name: "Check deliveries", status: "interrupted",
    problem: { code: "scheduled_run_interrupted", message: diagnostic },
  };
  await withPanel(undefined, async browser => {
    const failure = browser.document.getElementById("tool-failed-action")!;
    const interruption = browser.document.getElementById("tool-interrupted-run")!;
    expect(failure.querySelector("button")?.textContent).toBe("Retry");
    expect(interruption.querySelector("button")).toBeNull();

    await act(async () => browser.document.querySelector("button")!.click());
    expect(failure.textContent).toContain("スケジュールタスク「Review reports」");
    expect(failure.textContent).toContain("Bot の報告が所定の形式に合っていません。");
    expect(interruption.textContent).toContain("スケジュールタスク「Check deliveries」");
    expect(interruption.textContent).toContain("実行が完了する前に Agent Daemon が再起動しました。");
    expect(browser.document.body.textContent).not.toContain(diagnostic);
  }, <>
    <ToolActivity tool={failed} disabled={false} retry={async () => {}} />
    <ToolActivity tool={interrupted} disabled={false} retry={async () => {}} />
  </>);
});

test.each([
  { code: "scheduled_action_failed", opensProviders: false, text: "The Scheduled Task could not complete." },
  { code: "scheduled_action_provider_setup_required", opensProviders: true, text: "Check the model provider settings and credentials." },
])("$code still renders existing Conversation activity", async ({ code, opensProviders, text }) => {
  const problem = decodeProblem({ code, message: "Private operator diagnostic" });
  expect(problem).toBeDefined();
  const failed: ToolProgress = {
    id: "failed-action", kind: "scheduled_task", name: "Review reports", status: "failed", subagent: true,
    problem: problem!, retry: { desktop: false, outcomeUnknown: false },
  };
  await withPanel(undefined, async browser => {
    const activity = browser.document.getElementById("tool-failed-action")!;
    expect(activity.textContent).toContain(text);
    expect(activity.textContent).not.toContain("Private operator diagnostic");
    expect(Boolean(activity.querySelector('a[href="#/settings/providers"]'))).toBe(opensProviders);
    expect(activity.querySelector("button")?.textContent).toBe("Retry");
  }, <ToolActivity tool={failed} disabled={false} retry={async () => {}} />);
});

test("the Scheduled Action Retry dialog describes the task in the current Display Language", async () => {
  const failed: ToolProgress = {
    id: "failed-action", kind: "scheduled_task", name: "Review reports", status: "failed", subagent: true,
    retry: { desktop: false, outcomeUnknown: false },
  };
  await withPanel(undefined, async browser => {
    await act(async () => browser.document.querySelector<BrowserButton>("#tool-failed-action button")!.click());
    const dialog = browser.document.querySelector('[role="alertdialog"]')!;
    expect(dialog.textContent).toContain("This retries the Scheduled Task’s Action using the instructions in effect when it failed.");

    await act(async () => browser.document.querySelector("button")!.click());
    expect(dialog.textContent).toContain("失敗した時点の指示で、スケジュールタスクの処理をやり直します。");
  }, <ToolActivity tool={failed} disabled={false} retry={async () => {}} />);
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
