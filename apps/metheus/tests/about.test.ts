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

test("the protocol block page opens About with the App version", async () => {
  await exerciseAbout("protocol");
});

test("the Desktop Settings About section opens the root About dialog", async () => {
  await exerciseAbout("settings");
});

test("the macOS About menu event opens About without a workspace", async () => {
  await exerciseAbout("menu");
});

test("About shows checking, downloading, and ready while a manual check runs", async () => {
  await exerciseAbout("update");
});

test("the update banner opens release notes, installs the ready version, and saves Later", async () => {
  await exerciseAbout("banner");
});

test("the saved Later preference hides that version at startup and About still offers install", async () => {
  await exerciseAbout("banner-restored");
});

test("an install error remains visible when the invalid cache removes the banner", async () => {
  await exerciseAbout("banner-invalidated");
});

test("About keeps an install error visible after a cache state event", async () => {
  await exerciseAbout("about-install-error");
});
