import { Window } from "happy-dom";
import { act } from "react";
import { install } from "./native-shell.ts";

// A startup needs fresh module state because the app retains its connection for its lifetime.
self.onmessage = async ({ data: error }) => {
  const browser = new Window({ url: "http://127.0.0.1:7322" });
  const container = browser.document.createElement("div");
  container.id = "root";
  browser.document.body.append(container);
  const { shell } = install({ error, preferredLanguages: ["ja"], protocolVersion: 6 });
  Object.assign(globalThis, {
    window: browser, document: browser.document, localStorage: browser.localStorage,
    HTMLElement: browser.HTMLElement, Element: browser.Element, Node: browser.Node,
    IS_REACT_ACT_ENVIRONMENT: true, __METHEUS_SHELL__: shell,
  });
  const { startApp } = await import("../../src/app.tsx");
  await act(async () => startApp());
  const notice = browser.document.querySelector('[role="alert"]');
  const details = notice?.querySelector("details");
  const summary = details?.querySelector("summary");
  const initial = { message: notice?.textContent, expanded: details?.open, summary: summary?.textContent };
  await act(async () => summary?.click());
  postMessage({ initial, expanded: details?.open, detail: details?.querySelector("blockquote")?.textContent });
};
