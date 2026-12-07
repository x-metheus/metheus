import { expect, spyOn, test } from "bun:test";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Window, type HTMLButtonElement as BrowserButton, type HTMLInputElement as BrowserInput } from "happy-dom";
import { act, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { ProblemDisplay } from "../src/components/ProblemDisplay.tsx";
import { ProviderSettings } from "../src/components/settings/ProviderSettings.tsx";
import { agentDaemon, DaemonError, type ProviderConfiguration } from "../src/lib/agentDaemon.ts";
import type { ProblemBody } from "../src/lib/generated/problems.ts";
import { DisplayLanguageProvider } from "../src/lib/i18n/displayLanguage.tsx";

const baseUrl = "https://daemon.example";
const diagnostic = "English operator diagnostic";
const configuration: ProviderConfiguration = {
  name: "Fixture provider", id: "custom", baseUrl: "https://models.example/v1",
  authentication: "apiKey", hasApiKey: true, model: "model", revision: 0,
};

async function withDesktop(run: (browser: Window) => Promise<void>, language = "en", content?: ReactNode) {
  const browser = new Window({ url: "http://127.0.0.1:7322" });
  const globals = {
    window: browser, document: browser.document, localStorage: browser.localStorage,
    HTMLElement: browser.HTMLElement, Element: browser.Element, Node: browser.Node,
    MutationObserver: browser.MutationObserver, ResizeObserver: browser.ResizeObserver,
    requestAnimationFrame: browser.requestAnimationFrame.bind(browser),
    cancelAnimationFrame: browser.cancelAnimationFrame.bind(browser),
    getComputedStyle: browser.getComputedStyle.bind(browser),
    IS_REACT_ACT_ENVIRONMENT: true,
  };
  const previous = Object.fromEntries(Object.keys(globals).map(key => [key, Reflect.get(globalThis, key)]));
  Object.assign(globalThis, globals);
  const client = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false, gcTime: Infinity } } });
  client.setQueryData(["agent-settings", baseUrl], {
    writable: true, active: { provider: "openai", model: "model" }, storedCredentials: { openai: true },
  });
  client.setQueryData(["provider-configurations", baseUrl], { configurations: [configuration], currentId: null });
  const element = browser.document.createElement("div");
  browser.document.body.append(element);
  const root = createRoot(element as unknown as HTMLElement);
  try {
    await act(async () => root.render(
      <QueryClientProvider client={client}>
        <DisplayLanguageProvider preferredLanguages={[language]}>{content ?? <ProviderSettings baseUrl={baseUrl} />}</DisplayLanguageProvider>
      </QueryClientProvider>,
    ));
    await run(browser);
  } finally {
    await act(async () => root.unmount());
    client.clear();
    Object.assign(globalThis, previous);
    await browser.close();
  }
}

function daemonError(problem: ProblemBody, status = 400) {
  return new DaemonError(status, diagnostic, problem.code, problem);
}

async function click(browser: Window, selector: string) {
  await act(async () => browser.document.querySelector<BrowserButton>(selector)!.click());
}

function expectFieldError(browser: Window, id: string, message: string) {
  const input = browser.document.querySelector<BrowserInput>(`#${id}`)!;
  const description = input.getAttribute("aria-describedby")?.split(" ")
    .map(id => browser.document.getElementById(id)?.textContent).join(" ");
  expect(description).toContain(message);
  expect(input.getAttribute("aria-invalid")).toBe("true");
  expect(browser.document.body.textContent).not.toContain(diagnostic);
}

test.each([
  ["provider_api_key_invalid", "apiKey", "builtin-key", "API キーには、スペースを除く印字可能な ASCII 文字"],
  ["provider_model_invalid", "model", "builtin-model", "制御文字を含まないモデル ID"],
] as const)("shows %s beside the input in the Display Language", async (code, field, id, message) => {
  const save = spyOn(agentDaemon, "saveSettings").mockRejectedValue(daemonError({ code, field, message: diagnostic }));
  try {
    await withDesktop(async browser => {
      await click(browser, '[aria-label="「OpenAI」を編集"]');
      await click(browser, 'button[type="submit"]');
      expectFieldError(browser, id, message);
    }, "ja");
  } finally {
    save.mockRestore();
  }
});

test("connects a discovery rejection to the custom provider's API key", async () => {
  const listed = Promise.withResolvers<void>();
  const discover = spyOn(agentDaemon, "providerModels").mockImplementation(async () => {
    listed.resolve();
    throw daemonError({ code: "provider_api_key_rejected", field: "apiKey", message: diagnostic }, 502);
  });
  try {
    await withDesktop(async browser => {
      await click(browser, '[aria-label="Edit Fixture provider"]');
      await act(async () => listed.promise);
      expectFieldError(browser, "custom-key", "The provider rejected the API key.");
    });
  } finally {
    discover.mockRestore();
  }
});

test.each([
  ["provider_api_key_must_be_omitted", "apiKey", "custom-key", "Leave the API key blank"],
  ["provider_model_not_listed", "model", "custom-model", "The provider did not list this model."],
] as const)("shows %s beside the custom provider input", async (code, field, id, message) => {
  const listed = Promise.withResolvers<void>();
  const reloaded = Promise.withResolvers<void>();
  const discover = spyOn(agentDaemon, "providerModels").mockImplementationOnce(async () => {
    listed.resolve();
    return { models: [configuration.model] };
  }).mockImplementationOnce(async () => {
    reloaded.resolve();
    return { models: ["replacement-model"] };
  });
  const save = spyOn(agentDaemon, "saveProviderConfiguration").mockRejectedValue(daemonError({ code, field, message: diagnostic }));
  try {
    await withDesktop(async browser => {
      await click(browser, '[aria-label="Edit Fixture provider"]');
      await act(async () => listed.promise);
      await click(browser, 'button[type="submit"]');
      expectFieldError(browser, id, message);
      if (code === "provider_model_not_listed") {
        const reload = [...browser.document.querySelectorAll<BrowserButton>("button")].find(button => button.textContent === "Reload")!;
        await act(async () => reload.click());
        await act(async () => reloaded.promise);
        expect(browser.document.body.textContent).not.toContain(message);
        expect(browser.document.querySelector<BrowserButton>('button[type="submit"]')!.disabled).toBe(true);
      }
    });
  } finally {
    save.mockRestore();
    discover.mockRestore();
  }
});

test("renders Bot not found from the selected catalog and opens Provider settings when setup is required", async () => {
  const missing: ProblemBody = { code: "bot_not_found", message: diagnostic };
  const notices = <>
    <ProblemDisplay problem={missing} />
    <ProblemDisplay problem={{ code: "provider_unconfigured" }} />
  </>;
  await withDesktop(async browser => {
    expect(browser.document.body.textContent).toContain("找不到這個 Bot。");
    expect(browser.document.body.textContent).not.toContain(diagnostic);
    const settings = browser.document.querySelector<BrowserButton>("a")!;
    expect(settings.textContent).toBe("開啟模型供應商設定");
    await act(async () => settings.click());
    expect(browser.location.hash).toBe("#/settings/providers");
  }, "zh-Hant", notices);
});

test.each([
  ["request_invalid", "Agent Daemon はこのリクエストを読み取れませんでした。", "再試行"],
  ["request_json_content_type_required", "このリクエストを JSON 形式で送信してください。", undefined],
  ["request_body_too_large", "送信する内容を減らしてください。", undefined],
  ["request_pairing_secret_failed", "ペアリングに必要な認証情報を作成できませんでした。", "再試行"],
  ["storage_failed", "Agent Daemon はデータを読み込み、または保存できませんでした。", "再試行"],
  ["storage_writer_unavailable", "Agent Daemon は変更を確認できませんでした。", "再読み込み"],
] as const)("renders %s with its remedy in the Display Language", async (code, text, action) => {
  const invoked = spyOn({ run() {} }, "run");
  const problem = { code, message: diagnostic } satisfies ProblemBody;
  await withDesktop(async browser => {
    expect(browser.document.body.textContent).toContain(text);
    expect(browser.document.body.textContent).not.toContain(diagnostic);
    const button = browser.document.querySelector<BrowserButton>("button");
    expect(button?.textContent).toBe(action);
    if (button) {
      await act(async () => button.click());
      expect(invoked).toHaveBeenCalledTimes(1);
    }
  }, "ja", <ProblemDisplay problem={problem} actions={{ retry: invoked, reload: invoked }} />);
});

test("asks for confirmation in the Display Language before switching providers", async () => {
  const code = "provider_switch_confirmation_required";
  const save = spyOn(agentDaemon, "saveSettings").mockRejectedValueOnce(daemonError({ code, message: diagnostic }, 409));
  try {
    await withDesktop(async browser => {
      await click(browser, '[aria-label="「OpenAI」を編集"]');
      await click(browser, 'button[type="submit"]');
      const alert = browser.document.querySelector('[role="alertdialog"]')!;
      const description = browser.document.getElementById(alert.getAttribute("aria-describedby")!)!;
      expect(description.textContent).toContain("この Agent Daemon で作業中の Bot が中断される場合があります。");
      expect(description.textContent).not.toContain(diagnostic);
      expect(save).toHaveBeenCalledTimes(1);
      expect(save.mock.calls[0]?.[1]).toBe(false);
    }, "ja");
  } finally {
    save.mockRestore();
  }
});

test("renders the model-list limit and keeps external details collapsed", async () => {
  const problem: ProblemBody = {
    code: "provider_model_list_too_large", params: { max_mib: 8 }, message: diagnostic, output: "External detail",
  };
  await withDesktop(async browser => {
    expect(browser.document.body.textContent).toContain("モデル一覧が 8 MiB を超えています。");
    expect(browser.document.body.textContent).not.toContain(diagnostic);
    const details = browser.document.querySelector("details")!;
    expect(details.open).toBe(false);
    await click(browser, "summary");
    expect(details.open).toBe(true);
    expect(details.textContent).toContain("External detail");
  }, "ja", <ProblemDisplay problem={problem} />);
});
