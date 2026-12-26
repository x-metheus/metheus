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

test("the protocol block hides the ready banner, keeps recovery notices, and offers diagnostics and About", async () => {
  await exerciseAbout("protocol");
});

test("the protocol block report stays usable when a recheck changes the daemon protocol during a copy", async () => {
  await exerciseAbout("report-protocol-refresh");
});

test.each(["ready", "lost", "app-too-old", "switch", "rejected", "timeout"])(
  "the protocol block recovers a paired Agent Daemon (%s)",
  outcome => exerciseAbout(`daemon-recovery-${outcome}`),
);

test.each([
  "unpaired", "unsupported", "idle", "downloading", "self_update_disabled", "self_update_unsupported_platform",
  "self_update_managed", "self_update_not_writable", "self_update_unconfigured",
])("the protocol block offers manual Agent Daemon recovery (%s)", reason => exerciseAbout(`daemon-recovery-${reason}`));

test("remote About copies diagnostics, reports problems with a temporary provider opt-in, and opens only App logs", async () => {
  await exerciseAbout("settings");
});

test("About installs the ready Agent Daemon update after confirmation", async () => {
  await exerciseAbout("daemon-update-about");
});

test("the Agent Daemon banner installs the ready update after confirmation", async () => {
  await exerciseAbout("daemon-update-banner");
});

test("Later hides the daemon banner while About still offers the update, and a newer version brings the banner back", async () => {
  await exerciseAbout("daemon-update-later");
});

test("the desktop that owns a Managed Agent Daemon shows only its running version", async () => {
  await exerciseAbout("daemon-update-owner");
});

test.each([
  "self_update_disabled", "self_update_unsupported_platform", "self_update_managed", "self_update_not_writable", "self_update_unconfigured",
])("About shows manual Agent Daemon instructions (%s)", reason => exerciseAbout(`daemon-update-${reason}`));

test("Agent Desktop waits for a new pairing's own compatibility probe at the same origin", async () => {
  await exerciseAbout("readiness-generation");
});

test("a delayed daemon update response cannot offer an update on a new pairing at the same origin", async () => {
  await exerciseAbout("daemon-update-switch");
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

test("the About switch persists the automatic setting without disabling manual checks", async () => {
  await exerciseAbout("update");
});

test("desktop startup sends the saved off preference before opening About", async () => {
  await exerciseAbout("updates-off");
});

test("the combined banner installs the App only after the target Agent Daemon is running on the same instance", async () => {
  await exerciseAbout("combined-update-ready");
});

test("the combined install finishes when the new daemon rejects the current App protocol", async () => {
  await exerciseAbout("combined-update-app-too-old");
});

test("the combined install verifies the restart when the daemon POST never responds", async () => {
  await exerciseAbout("combined-update-no-response");
});

test("the combined install requires confirmation if the restarted daemon uses a different protocol", async () => {
  await exerciseAbout("combined-update-incompatible");
});

test.each(["rejected", "timeout", "switch"])("the combined install stops before installing the App (%s)", outcome =>
  exerciseAbout(`combined-update-${outcome}`),
);

test("retrying a failed App install after a combined update does not reinstall the daemon", async () => {
  await exerciseAbout("combined-update-app-failure");
});

test("Later hides the combined banner until either ready version changes", async () => {
  await exerciseAbout("combined-update-later");
});

test.each(["app", "daemon"])("the combined confirmation closes when its %s target changes", target =>
  exerciseAbout(`combined-update-${target}-changed`),
);

test("the update banner opens release notes, installs the ready version, and saves Later", async () => {
  await exerciseAbout("banner");
});

test("a different update protocol prioritizes upgrade instructions and warns again before installing", async () => {
  await exerciseAbout("banner-remote-mismatch");
});

test("About shows remote upgrade instructions and requires confirmation before installing", async () => {
  await exerciseAbout("about-remote-mismatch");
});

test.each(["banner-remote-compatible", "banner-remote-missing", "banner-local"])("the banner keeps its usual actions (%s)", exerciseAbout);

test.each(["protocol-update-mismatch", "protocol-update-older", "protocol-update-compatible", "protocol-update-missing", "protocol-update-check"])(
  "the protocol block compares the update protocol against daemon health (%s)", exerciseAbout,
);

test.each(["mid-session-update-matching", "mid-session-update-mismatch"])(
  "the protocol block checks fresh daemon health after a mid-session upgrade (%s)", exerciseAbout,
);

test.each(["mid-session-health-unreachable", "mid-session-health-unreachable-matching"])(
  "the protocol block installs the verified cached update using the known protocol when health is offline (%s)", exerciseAbout,
);

test("the saved Later preference hides that version at startup and About still offers install", async () => {
  await exerciseAbout("banner-restored");
});

test("an install error remains visible when the invalid cache removes the banner", async () => {
  await exerciseAbout("banner-invalidated");
});

test("About keeps an install error visible after a cache state event", async () => {
  await exerciseAbout("about-install-error");
});

test("a failed update shows the coded lifecycle error and still retries the cached package", async () => {
  await exerciseAbout("failed-update-lifecycle-error");
});

test("an applied update shows the coded lifecycle error until dismissed", async () => {
  await exerciseAbout("applied-update-lifecycle-error");
});

test("the recovery banner retries the failed cached version after Later", async () => {
  await exerciseAbout("update-retry");
});

test("Retry uses the failed cached release for the remote warning and confirms before installing", async () => {
  await exerciseAbout("update-retry-remote");
});

test("Retry does not use the warning or package from a newer cached release", async () => {
  await exerciseAbout("update-retry-replaced");
});

test("Start clears the manual recovery notice and reconnects to the local Agent Daemon", async () => {
  await exerciseAbout("update-daemon-start");
});

test("Dismiss clears the manual recovery notice without starting the Agent Daemon", async () => {
  await exerciseAbout("update-daemon-dismiss");
});
