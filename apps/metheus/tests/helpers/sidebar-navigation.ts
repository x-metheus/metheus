import assert from "node:assert/strict";
import type { HTMLButtonElement, HTMLTextAreaElement, Window } from "happy-dom";
import { act } from "react";

type Shortcut = (code: string, options?: KeyboardEventInit, type?: string) => Promise<boolean>;

export async function checkHints(browser: Window, shortcut: Shortcut, macos: boolean, collapse: () => Promise<void>) {
  const { document } = browser;
  const hints = () => [...document.querySelectorAll("nav [data-bot-id]")].map(button => [
    button.getAttribute("data-bot-id"), button.querySelector("kbd")?.textContent, button.querySelector("[data-bot-status]")?.getAttribute("data-bot-status"),
  ]);
  const press = () => shortcut(macos ? "MetaLeft" : "ControlLeft", { key: macos ? "Meta" : "Control" });
  const release = () => shortcut(macos ? "MetaLeft" : "ControlLeft", { key: macos ? "Meta" : "Control", ctrlKey: false, metaKey: false }, "keyup");
  const pause = () => act(async () => Bun.sleep(350));
  await press();
  assert.equal(document.querySelector("nav kbd"), null);
  await shortcut("KeyC", { key: "c" });
  await pause();
  assert.equal(document.querySelector("nav kbd"), null);
  await release();
  await press();
  await pause();
  assert.deepEqual(hints(), [["notified", "1", "approval"], ["other", "2", undefined]]);
  await release();
  assert.deepEqual(hints(), [["notified", undefined, "approval"], ["other", undefined, "approval"]]);
  await collapse();
  await press();
  await pause();
  assert.deepEqual(hints(), [["notified", "1", "approval"], ["other", "2", "approval"]]);
  await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="Work"]')!.click());
  assert.deepEqual(hints().map(([id, number]) => [id, number]), [
    ["notified", "1"], ["work-0", "2"], ["work-1", "3"], ["work-2", "4"], ["work-3", "5"],
    ["work-4", "6"], ["work-5", "7"], ["work-6", "8"], ["work-7", "9"], ["work-8", undefined],
  ]);
  await act(async () => browser.dispatchEvent(new browser.Event("blur")));
  assert.equal(document.querySelector("nav kbd"), null);
  await press();
  await pause();
  assert.ok(document.querySelector("nav kbd"));
  await act(async () => browser.dispatchEvent(new browser.PointerEvent("pointermove")));
  assert.equal(document.querySelector("nav kbd"), null);
  await shortcut("Digit2");
  assert.ok(document.querySelector('h1[title="Work 0"]'));
}

export async function checkNavigation({ document }: Window, shortcut: Shortcut) {
  const composer = document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
  composer.focus();
  const arrow = { altKey: true };
  assert.equal(await shortcut("ArrowRight"), false);
  assert.equal(await shortcut("ArrowRight", { ...arrow, shiftKey: true }), false);
  assert.equal(await shortcut("ArrowRight", { ...arrow, isComposing: true }), false);
  assert.ok(document.querySelector('[aria-label="Home"][aria-pressed="true"]'));
  assert.equal(await shortcut("ArrowRight", arrow), true);
  assert.ok(document.querySelector('[aria-label="Work"][aria-pressed="true"]'));
  assert.ok(document.querySelector('h1[title="Notification Bot"]'));
  assert.equal(document.activeElement, composer);
  assert.equal(await shortcut("Digit9"), true);
  assert.ok(document.querySelector('h1[title="Work 7"]'));
  await shortcut("ArrowLeft", arrow);
  await shortcut("ArrowLeft", arrow);
  assert.ok(document.querySelector('[aria-label="Home"][aria-pressed="true"]'));
  await shortcut("Digit2");
  assert.ok(document.querySelector('h1[title="Other Bot"]'));
  await shortcut("Digit1");
  assert.ok(document.querySelector('h1[title="Notification Bot"]'));
}
