import { expect, spyOn, test } from "bun:test";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Window, type HTMLAnchorElement as BrowserLink, type HTMLButtonElement as BrowserButton, type HTMLInputElement as BrowserInput } from "happy-dom";
import { act, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { ProblemDisplay } from "../src/components/ProblemDisplay.tsx";
import { ProviderSettings } from "../src/components/settings/ProviderSettings.tsx";
import { agentDaemon, DaemonError, type ProviderConfiguration } from "../src/lib/agentDaemon.ts";
import { daemonQueries } from "../src/lib/daemonQueries.ts";
import type { ProblemBody } from "../src/lib/generated/bindings.ts";
import { DisplayLanguageProvider } from "../src/lib/i18n/displayLanguage.tsx";
import type { DisplayProblem } from "../src/lib/i18n/problems/types.ts";
import { isRetryableInfrastructure, renderProblem } from "../src/lib/problems.ts";
import { waitForText } from "./helpers/waitForText.ts";

const scope = { expectedOrigin: "https://daemon.example", connectionGeneration: "0" };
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
  client.setQueryData(daemonQueries.settings(scope).queryKey, {
    writable: true, active: { provider: "openai", model: "model", source: "saved" }, storedCredentials: { openai: true, anthropic: false },
  });
  client.setQueryData(daemonQueries.providerConfigurations(scope).queryKey, { configurations: [configuration], currentId: null });
  const element = browser.document.createElement("div");
  browser.document.body.append(element);
  const root = createRoot(element as unknown as HTMLElement);
  try {
    await act(async () => root.render(
      <QueryClientProvider client={client}>
        <DisplayLanguageProvider preferredLanguages={[language]}>{content ?? <ProviderSettings scope={scope} />}</DisplayLanguageProvider>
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
  return new DaemonError(status, problem);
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
      await waitForText(() => browser.document.body.textContent, message);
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
      await waitForText(() => browser.document.body.textContent, message);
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

type UnparameterizedProblem = Exclude<DisplayProblem, { params: unknown }>;

const recoveryCodes = {
  "Open Provider settings": [
    "provider_unconfigured", "turn_provider_authentication_failed",
  ],
  "Open Credential Vault settings": [
    "credential_request_selection_hosts_invalid", "tool_vault_credential_missing",
  ],
  "Try again": [
    "provider_discovery_failed", "turn_provider_rate_limited", "turn_provider_unavailable",
    "turn_stream_truncated", "turn_daemon_interrupted",
    "shell_command_failed", "shell_pairing_code_unavailable", "shell_local_daemon_unverified",
    "shell_local_daemon_config_invalid", "shell_local_daemon_port_required", "shell_local_daemon_missing",
    "shell_local_daemon_start_failed", "shell_local_autostart_failed", "shell_local_login_autostart_failed", "shell_daemon_unreachable",
    "shell_daemon_response_invalid", "shell_daemon_certificate_untrusted", "shell_browser_open_failed",
    "shell_download_save_failed", "shell_image_download_failed",
    "shell_update_check_failed", "shell_update_install_failed", "shell_mcp_callback_failed",
    "mcp_authorization_attempt_not_found", "mcp_callback_address_invalid", "mcp_callback_invalid",
    "mcp_authorization_busy", "mcp_authorization_start_failed", "mcp_authorization_denied",
    "mcp_authorization_failed", "mcp_authorization_expired", "mcp_authorization_identity_changed",
    "mcp_authorized_endpoint_unavailable", "request_invalid", "request_pairing_secret_failed", "storage_failed",
    "desktop_not_agent_daemon", "desktop_card_response_unconfirmed",
    "webhook_pending_full", "webhook_ingress_busy", "webhook_body_timeout",
  ],
  "Reload": [
    "provider_configuration_changed", "provider_configuration_not_found", "provider_revision_invalid", "provider_model_not_listed",
    "shell_keychain_unavailable", "vault_credential_not_found", "vault_revision_conflict",
    "card_not_found", "card_closed", "card_field_unknown", "question_response_mismatch",
    "mcp_app_not_found", "mcp_connection_not_found", "mcp_official_settings_managed", "mcp_authorization_target_changed",
    "storage_writer_unavailable", "event_cursor_invalid", "device_not_found", "scheduled_task_not_found", "webhook_not_found",
  ],
  "Pair again": [
    "shell_pairing_save_failed", "shell_pairing_code_invalid", "shell_local_daemon_changed",
    "pairing_code_rejected", "device_pairing_required",
  ],
} satisfies Record<string, UnparameterizedProblem["code"][]>;

for (const [label, codes] of Object.entries(recoveryCodes)) {
  test.each(codes)(`%s offers ${label}`, async code => {
    const chosen: string[] = [];
    const actions = {
      retry: () => { chosen.push("Try again"); },
      reload: () => { chosen.push("Reload"); },
      pairAgain: () => { chosen.push("Pair again"); },
    };
    const problem = { code } as UnparameterizedProblem;
    await withDesktop(async browser => {
      const controls = browser.document.querySelectorAll<BrowserLink | BrowserButton>("a[href], button");
      expect(controls).toHaveLength(1);
      const [control] = controls;
      expect(control?.textContent).toBe(label);
      await act(async () => control!.click());
      if (label === "Open Provider settings") {
        expect(browser.location.hash).toBe("#/settings/providers");
      } else if (label === "Open Credential Vault settings") {
        expect(browser.location.hash).toBe("#/settings/credential-vault");
      } else {
        expect(chosen).toEqual([label]);
      }
    }, "en", <ProblemDisplay problem={problem} actions={actions} />);
  });
}

test("infrastructure failures keep retry eligibility and their primary action", () => {
  const policies = {
    turn_provider_authentication_failed: "openProviders",
    turn_provider_rate_limited: "retry",
    turn_provider_unavailable: "retry",
    turn_stream_truncated: "retry",
    turn_daemon_interrupted: "retry",
  } as const;
  for (const [code, action] of Object.entries(policies)) {
    const problem = { code } as UnparameterizedProblem;
    expect(isRetryableInfrastructure(problem)).toBe(true);
    expect(renderProblem("en", problem).action).toBe(action);
  }
  expect(isRetryableInfrastructure({ code: "provider_discovery_failed" })).toBe(false);
  expect(isRetryableInfrastructure({ code: "turn_context_after_tools" })).toBe(false);
});

test("asks for confirmation in the Display Language before switching providers", async () => {
  const code = "provider_switch_confirmation_required";
  const save = spyOn(agentDaemon, "saveSettings").mockRejectedValueOnce(daemonError({ code, message: diagnostic }, 409));
  try {
    await withDesktop(async browser => {
      await click(browser, '[aria-label="「OpenAI」を編集"]');
      await click(browser, 'button[type="submit"]');
      await waitForText(() => browser.document.body.textContent, "この Agent Daemon で作業中の Bot が中断される場合があります。");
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
