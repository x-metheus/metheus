import { expect, test } from "bun:test";
import { Window } from "happy-dom";
import {
  getAutomaticUpdateChecks, restoreAutomaticUpdateChecksPreference, setAutomaticUpdateChecks,
} from "../src/lib/appUiStore.ts";

async function withDesktopStorage(run: () => void) {
  const browser = new Window();
  const previousStorage = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.assign(globalThis, { localStorage: browser.localStorage });
  try {
    restoreAutomaticUpdateChecksPreference();
    run();
  } finally {
    if (previousStorage) Object.defineProperty(globalThis, "localStorage", previousStorage);
    else Reflect.deleteProperty(globalThis, "localStorage");
    restoreAutomaticUpdateChecksPreference();
    await browser.close();
  }
}

test("automatic update checks are on when no desktop preference has been saved", async () => {
  await withDesktopStorage(() => expect(getAutomaticUpdateChecks()).toBe(true));
});

test("disabling automatic update checks persists to the next desktop session", async () => {
  await withDesktopStorage(() => {
    setAutomaticUpdateChecks(false);
    expect(getAutomaticUpdateChecks()).toBe(false);

    const saved = localStorage;
    Reflect.deleteProperty(globalThis, "localStorage");
    restoreAutomaticUpdateChecksPreference();
    expect(getAutomaticUpdateChecks()).toBe(true);

    Object.assign(globalThis, { localStorage: saved });
    restoreAutomaticUpdateChecksPreference();
    expect(getAutomaticUpdateChecks()).toBe(false);
  });
});
