import { expect, test } from "bun:test";
import { Window, type HTMLElement as BrowserElement } from "happy-dom";
import { act } from "react";
import { createRoot } from "react-dom/client";
import { GeneralSettings } from "../src/components/settings/GeneralSettings.tsx";
import { AppearanceProvider } from "../src/lib/appearance.tsx";
import { DisplayLanguageProvider } from "../src/lib/i18n/displayLanguage.tsx";
import type { LocalDaemonController } from "../src/lib/localDaemon.ts";

const unexpectedDaemonCall = async () => { throw new Error("Unexpected Agent Daemon call"); };
const local: LocalDaemonController = {
  autostart: false, ready: false, attached: false, checking: false, pairing: false, error: "",
  check: unexpectedDaemonCall, pairLocal: unexpectedDaemonCall, setAutostart: unexpectedDaemonCall,
};

async function withGeneralSettings(run: (browser: Window, start: (languages: string[]) => Promise<void>) => Promise<void>) {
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
  async function start(languages: string[]) {
    await act(async () => root?.unmount());
    const nextRoot = createRoot(element as unknown as HTMLElement);
    root = nextRoot;
    await act(async () => nextRoot.render(
      <DisplayLanguageProvider preferredLanguages={languages}>
        <AppearanceProvider><GeneralSettings local={local} /></AppearanceProvider>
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
