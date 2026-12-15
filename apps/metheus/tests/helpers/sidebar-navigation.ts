import assert from "node:assert/strict";
import type { HTMLButtonElement, HTMLTextAreaElement, IKeyboardEventInit, Window } from "happy-dom";
import { act } from "react";

export function sidebarShortcut(browser: Window, macos: boolean) {
  const modifier = macos ? { metaKey: true } : { ctrlKey: true };
  return async (code: string, options: IKeyboardEventInit = {}, type = "keydown") => {
    const event = new browser.KeyboardEvent(type, { bubbles: true, cancelable: true, key: code, code, ...modifier, ...options });
    await act(async () => browser.document.activeElement!.dispatchEvent(event));
    return event.defaultPrevented;
  };
}

type Shortcut = ReturnType<typeof sidebarShortcut>;

export async function checkDigits(browser: Window, shortcut: Shortcut, macos: boolean) {
  const { document } = browser;
  document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!.focus();
  assert.equal(await shortcut("Digit2", { ctrlKey: macos, metaKey: !macos }), false);
  assert.equal(await shortcut("Digit2", { shiftKey: true }), false);
  assert.equal(await shortcut("Digit2", { altKey: true }), false);
  assert.equal(await shortcut("Digit2", { ctrlKey: true, metaKey: true }), false);
  assert.equal(await shortcut("Numpad2", { key: "2" }), false);
  assert.equal(await shortcut("Digit0"), false);
  assert.equal(await shortcut("Digit9"), false);
  assert.equal(await shortcut("ArrowRight", { altKey: true }), false);
  const list = document.querySelector('[data-sidebar="content"]')!;
  await act(async () => list.dispatchEvent(new browser.WheelEvent("wheel", { deltaX: 120, bubbles: true, cancelable: true })));
  assert.ok(document.querySelector('h1[title="Other Bot"]'));
  assert.ok(document.querySelector('nav [data-bot-id="notified"]'));
  assert.equal(await shortcut("Digit2", { key: "é" }), true);
}

export async function checkFocusGuards(browser: Window, shortcut: Shortcut) {
  const { document } = browser;
  const composer = document.querySelector<HTMLTextAreaElement>('textarea[aria-label="Message"]')!;
  composer.focus();
  assert.equal(await shortcut("Digit2", { isComposing: true }), false);
  composer.dispatchEvent(new browser.Event("compositionstart", { bubbles: true }));
  assert.equal(await shortcut("Digit2"), false);
  composer.dispatchEvent(new browser.Event("compositionend", { bubbles: true }));
  // noVNC owns a focusable canvas inside the controlled Screen's application region.
  const screen = document.createElement("div");
  screen.role = "application";
  const canvas = document.createElement("canvas");
  canvas.tabIndex = 0;
  screen.append(canvas);
  document.body.append(screen);
  canvas.focus();
  assert.equal(await shortcut("Digit2"), false);
  screen.remove();
  composer.focus();
  assert.equal(await shortcut("Digit1"), true);
}

export async function checkSwipes(browser: Window, collapse: () => Promise<void>) {
  const { document } = browser;
  const space = () => document.querySelector('[data-sidebar="footer"] [aria-pressed="true"]')?.getAttribute("aria-label");
  const list = '[data-sidebar="content"]';
  const pin = 'nav [data-bot-id="notified"]';
  let time = 1000;
  async function wheel(deltaX: number, deltaY = 0, target = list, gap = 16, deltaMode = 0) {
    const event = new browser.WheelEvent("wheel", { bubbles: true, cancelable: true, deltaX, deltaY, deltaMode });
    Object.defineProperty(event, "timeStamp", { value: time += gap });
    await act(async () => document.querySelector(target)!.dispatchEvent(event));
    return event.defaultPrevented;
  }
  for (let n = 0; n < 10; n++) assert.equal(await wheel(15, 36), false);
  assert.equal(space(), "Home");
  assert.equal(await wheel(-120, 0, pin, 300), true);
  assert.equal(space(), "Home");
  await wheel(15, 2, pin, 300);
  assert.equal(space(), "Home");
  for (const delta of [23, 35, 43, 48, 32, 22, 15, 16, 12, 9, 7, 6, 4, 3, 2, 1]) {
    assert.equal(await wheel(delta, 2, pin), true);
  }
  for (let n = 0; n < 100; n++) await wheel(1);
  assert.equal(space(), "Work");
  assert.equal(document.querySelectorAll("nav [data-bot-id]").length, 10);
  for (const delta of [3, 12, 24, 38]) await wheel(delta, 0, 'nav [data-bot-id="work-0"]');
  await wheel(40);
  assert.equal(space(), "Empty");
  await wheel(120, 0, list, 300);
  assert.equal(space(), "Empty");
  for (const delta of [65, 42, 23, 15, 11, 5, 2, 1, -3, -7, -14, -22, -30]) await wheel(delta);
  assert.equal(space(), "Work");
  await wheel(120, 0, list, 300);
  assert.equal(await wheel(-6, 0, 'nav button[aria-label="New Bot"]', 300, 1), true);
  assert.equal(space(), "Work");
  await wheel(-1, 0, list, 300, 2);
  assert.equal(space(), "Home");
  const dots = '[data-sidebar="footer"] [role="group"]';
  assert.equal(await wheel(90, 0, dots), true);
  assert.equal(document.querySelector(dots)!.scrollLeft, 90);
  await collapse();
  assert.equal(await wheel(80, 0, dots), true);
  assert.equal(document.querySelector(dots)!.scrollTop, 80);
  assert.equal(space(), "Home");
  assert.ok(document.querySelector('h1[title="Notification Bot"]'));
}

export async function checkHints(browser: Window, shortcut: Shortcut, macos: boolean, collapse: () => Promise<void>) {
  const { document } = browser;
  const hints = () => [...document.querySelectorAll("nav [data-bot-id]")].map(button => [
    button.getAttribute("data-bot-id"), button.querySelector("kbd")?.textContent, button.querySelector("[data-bot-status]")?.getAttribute("data-bot-status"),
  ]);
  const press = (repeat = false) => shortcut(macos ? "MetaLeft" : "ControlLeft", { key: macos ? "Meta" : "Control", repeat });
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
  await press(true);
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
