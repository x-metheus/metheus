import { test } from "bun:test";

async function exerciseAbout(entry: string) {
  const worker = new Worker(new URL("./helpers/about.ts", import.meta.url));
  try {
    await new Promise<void>((resolve, reject) => {
      worker.onmessage = ({ data }) => data.error ? reject(new Error(data.error)) : resolve();
      worker.onerror = event => reject(event.error ?? new Error(event.message));
      worker.postMessage(entry);
    });
  } finally {
    worker.terminate();
  }
}

test("onboarding opens About with the desktop App version", async () => {
  await exerciseAbout("onboarding");
});

test("the waiting-for-daemon page opens About while the daemon is unavailable", async () => {
  await exerciseAbout("waiting");
});

test("the protocol block page copies desktop diagnostics and opens About", async () => {
  await exerciseAbout("protocol");
});

test("remote About copies diagnostics with a temporary provider opt-in and opens only App logs", async () => {
  await exerciseAbout("settings");
});

test("local About offers both log folders and shows the Agent Daemon version", async () => {
  await exerciseAbout("local");
});

test("About ignores a delayed version and copy from a previous pairing at the same origin", async () => {
  await exerciseAbout("switch");
});

test("the macOS About menu event opens About without a workspace", async () => {
  await exerciseAbout("menu");
});

test("About shows checking, downloading, and ready while a manual check runs", async () => {
  await exerciseAbout("update");
});
