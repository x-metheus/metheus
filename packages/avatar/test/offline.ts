import { chromium, type Page } from "playwright";
import { build } from "vite";
import type { AvatarEvent } from "../src";

export function attachmentSequence(): AvatarEvent[] {
  return [
    { at: 0, frame: { pose: "idle", cue: { kind: "done", id: "land" } } },
    { at: 1000, frame: { pose: "idle", cue: { kind: "done", id: "jump" } } },
    { at: 1250, frame: { pose: "working" } },
    { at: 1330, frame: { pose: "replying" } },
    { at: 1410, frame: { pose: "attention" } },
    { at: 1490, frame: { pose: "waiting" } },
    { at: 1570, frame: { pose: "blocked" } },
  ];
}

/** Inject the consumer into a blank browser with no server, stylesheet or network. */
export async function withOfflineHost(exercise: (page: Page) => Promise<void>) {
  const bundle = await build({
    configFile: false,
    logLevel: "error",
    oxc: { jsx: { development: false } },
    define: { "process.env.NODE_ENV": JSON.stringify("production") },
    build: { write: false, lib: { entry: `${import.meta.dir}/host.tsx`, name: "Host", formats: ["iife"] } },
  });
  const [result] = Array.isArray(bundle) ? bundle : [bundle];
  if (!("output" in result)) throw new Error("Expected a single browser bundle");
  const executablePath = process.env.CHROMIUM_PATH ?? Bun.which("chromium");
  const browser = await chromium.launch(executablePath ? { executablePath } : {});
  try {
    const page = await browser.newPage({ offline: true });
    const failures: string[] = [];
    page.on("request", request => failures.push(request.url()));
    page.on("pageerror", error => failures.push(error.message));
    await page.addScriptTag({ content: result.output[0].code });
    await exercise(page);
    if (failures.length) throw new Error(failures.join("\n"));
  } finally {
    await browser.close();
  }
}
