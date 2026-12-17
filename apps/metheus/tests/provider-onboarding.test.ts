import { test } from "bun:test";

async function exerciseOnboarding(scenario: string, storage?: [string, string][], searchOrder?: string[]) {
  // A fresh WebView (and in-memory UI store) for each run.
  const worker = new Worker(new URL("./helpers/provider-onboarding.ts", import.meta.url));
  try {
    return await new Promise<[string, string][] | undefined>((resolve, reject) => {
      worker.onmessage = ({ data }) => data.error ? reject(new Error(data.error)) : resolve(data.storage);
      worker.onerror = event => reject(event.error ?? new Error(event.message));
      worker.postMessage({ scenario, storage, searchOrder });
    });
  } finally {
    worker.terminate();
  }
}

test("pairing and saving an inline provider unlocks Bot creation in the same window", async () => {
  await exerciseOnboarding("save");
});

test.each(["provider", "bot"])("back-to-back submits send one %s write while its request is pending", async resource => {
  await exerciseOnboarding(`${resource}-double-submit`);
});

test("creating a Bot can reroll, discard and retry a previewed Metheus avatar", async () => {
  await exerciseOnboarding("bot-avatar-retry");
});

test("localized avatar controls support keyboard navigation and changing a single part", async () => {
  await exerciseOnboarding("bot-avatar-parts");
});

test("inline rename validates, cancels and retries without overwriting live avatar changes", async () => {
  await exerciseOnboarding("bot-avatar-edit");
});

test("deleting a Bot leaves another Bot's notification drawer open", async () => {
  await exerciseOnboarding("bot-delete-notification");
});

test("the Bot drawer switches through Library and Settings, saves the task allowance and confirms deletion", async () => {
  await exerciseOnboarding("bot-settings");
});

test("the drawer previews and discards avatar drafts and retries an avatar-only save", async () => {
  await exerciseOnboarding("bot-avatar-drawer");
});

test("an older compatible daemon offers an update and still accepts name-only creation", async () => {
  await exerciseOnboarding("bot-old-peer");
});

test.each([
  "messages apps links", "messages links apps", "links messages apps",
  "links apps messages", "apps messages links", "apps links messages",
])("global search keeps groups in order for %s and navigates before Spaces arrive", async order => {
  await exerciseOnboarding("bot-sidebar-search-pending-navigation", undefined, order.split(" "));
});

test("global search cancels both old queries and ignores late results", async () => {
  await exerciseOnboarding("bot-sidebar-search-replaced-navigation");
});

test("global search groups Bots, connectors and links before scrollable history across Spaces", async () => {
  await exerciseOnboarding("bot-sidebar-search-navigation");
});

test("sideways swipes advance one Space per gesture across pins, lists and empty Spaces", async () => {
  await exerciseOnboarding("bot-sidebar-swipe-navigation");
});

test.each(["macos", "ctrl"])("delayed Bot hints on %s track both widths, status marks and the visible order", async platform => {
  await exerciseOnboarding(`bot-sidebar-${platform}-hints-navigation`);
});

test.each(["macos", "ctrl"])("Space arrows on %s leave the composer and open Bot in place and update Bot shortcuts", async platform => {
  await exerciseOnboarding(`bot-sidebar-${platform}-navigation`);
});

test("Bot shortcuts respect composition, menus, dialogs and controlled Screen focus", async () => {
  await exerciseOnboarding("bot-sidebar-guards");
});

test("a pending details rename prevents a second submission from navigation", async () => {
  await exerciseOnboarding("bot-sidebar-details-exclusive");
});

test("a settings failure stays actionable after a notification opens the overview", async () => {
  await exerciseOnboarding("bot-sidebar-details-setting-failure");
});

test("a failed details save survives switching Bots and can be retried on the original Bot", async () => {
  await exerciseOnboarding("bot-sidebar-details-switch");
});

test("a pending details dismissal cannot close a newer notification for the same Bot", async () => {
  await exerciseOnboarding("bot-sidebar-details-notification");
});

test("remote removal of the selected Bot closes its settings on fallback", async () => {
  await exerciseOnboarding("bot-sidebar-details-removed");
});

test.each(["ctrl", "macos"])("%s space shortcuts work from the desktop Library tab", async platform => {
  await exerciseOnboarding(`bot-sidebar-${platform}-details-navigation`);
});

test("an open details sidebar takes focus from the composer when it becomes modal", async () => {
  await exerciseOnboarding("bot-sidebar-details-modal");
});

test("Bot details preserve an active rename across both sidebar breakpoints without saving", async () => {
  await exerciseOnboarding("bot-sidebar-details-resize");
});

test("Escape cancels only the active rename inside the Bot details sheet", async () => {
  await exerciseOnboarding("bot-sidebar-details-escape");
});

test("Bot shortcuts work with the narrow sidebar closed and dismiss the open sheet", async () => {
  await exerciseOnboarding("bot-sidebar-narrow");
});

test.each(["macos", "ctrl", "old-peer"])("physical Bot shortcuts from the composer open the pending credential request on %s", async platform => {
  await exerciseOnboarding(`bot-sidebar-${platform}-digits`);
});

test("without a provider the plus menu creates a Space but both New Bot actions stay disabled", async () => {
  await exerciseOnboarding("bot-sidebar-no-provider");
});

test("bot_list_changed refreshes a pending first list even when the stale reads finish last", async () => {
  await exerciseOnboarding("bot-sidebar-pending");
});

test("deleting the open Bot falls back to pins, the current Space, the full list, then the first Bot prompt", async () => {
  await exerciseOnboarding("bot-sidebar-space-delete");
});

test("a scheduled notification waits for a new Bot on daemons without Spaces", async () => {
  await exerciseOnboarding("bot-sidebar-old-peer-task-notification");
});

test("notifications reveal an unpinned Bot’s Space once and keep the intended destination", async () => {
  await exerciseOnboarding("bot-sidebar-space-notification");
});

test("a notification refetches a pending first Bot list that predates the target", async () => {
  await exerciseOnboarding("bot-sidebar-space-notification-pending");
});

test("a notification follows a replacement list request started by catch-up", async () => {
  await exerciseOnboarding("bot-sidebar-space-notification-replaced");
});

test("a notification waiting for a Bot expires on browsing or a completed refetch without it", async () => {
  await exerciseOnboarding("bot-sidebar-space-notification-cancel");
});

test("Space dot menus create and rename without selecting on open and restore focus", async () => {
  await exerciseOnboarding("bot-sidebar-space-menu");
});

test("deleting a Space confirms for hidden pins and focuses a neighbor or Settings", async () => {
  await exerciseOnboarding("bot-sidebar-space-remove");
});

test("Space dots prioritize attention over unread and ignore pins and work alone", async () => {
  await exerciseOnboarding("bot-sidebar-space-marks");
});

test("workspace refreshes reveal Bots when their Spaces arrive last and when Bots arrive last", async () => {
  await exerciseOnboarding("bot-sidebar-space-sync");
});

test("the collapsed menu creates in the active Space and restores that Space after restart", async () => {
  const storage = await exerciseOnboarding("bot-sidebar-spaces");
  await exerciseOnboarding("bot-sidebar-spaces-restart", storage);
});

test("Move to creates and checks Spaces without switching the Conversation, current Space or pin", async () => {
  await exerciseOnboarding("bot-sidebar-move");
});

test("a dot names its Space and accepts a pin without switching Spaces or opening a Bot", async () => {
  await exerciseOnboarding("bot-sidebar-dot");
});

test("only a primary drag starts, survives a rename and ends when its Bot is deleted", async () => {
  await exerciseOnboarding("bot-sidebar-cancel");
});

test("a failed Bot drop discards only the pending placement and refetches the latest list", async () => {
  await exerciseOnboarding("bot-sidebar-drop");
});

test("pin and unpin keep the open Conversation and show one avatar with status in both sidebar widths", async () => {
  await exerciseOnboarding("bot-sidebar-pins");
});

test("right-click and keyboard menus preserve the open Conversation and drawer and return focus", async () => {
  await exerciseOnboarding("bot-sidebar-menu");
});

test("the sidebar confirms deletion, returns focus to a neighbor and keeps the current Bot open", async () => {
  await exerciseOnboarding("bot-sidebar-delete");
});

test("inline sidebar rename cancels on blur, validates and retries with Enter on protocol 16", async () => {
  await exerciseOnboarding("bot-sidebar-old-peer");
});

test("a remote move or deletion cancels inline editing without opening a dialog", async () => {
  await exerciseOnboarding("bot-sidebar-rename-remote");
});

test("the workspace finishes a pending rename while the mobile sidebar is closed", async () => {
  await exerciseOnboarding("bot-sidebar-rename-resize");
});

test("a submitted rename that fails while collapsed can be retried inline after expanding", async () => {
  await exerciseOnboarding("bot-sidebar-rename-collapse");
});

test("the collapsed Bot menu omits Rename for mouse and keyboard and restores it on expansion", async () => {
  await exerciseOnboarding("bot-sidebar-collapsed-menu");
});

test("only Bot replies can be marked unread, and a closed Bot keeps the mark across restart", async () => {
  const storage = await exerciseOnboarding("bot-sidebar-unread");
  await exerciseOnboarding("bot-sidebar-restart", storage);
});

test("the open Bot keeps a manual unread mark until read, reopened or a newer message is visible", async () => {
  await exerciseOnboarding("bot-sidebar-open");
});

test("marking read preserves credential, approval, answer and failure marks", async () => {
  await exerciseOnboarding("bot-sidebar-attention");
});

test("Bot previews track unread replies, pending actions and collapsed indicators without opening background streams", async () => {
  await exerciseOnboarding("bot-previews");
});

test("Bot Avatars survive live renames and remain visible alongside credential alerts in the sidebar", async () => {
  await exerciseOnboarding("bot-avatars");
});

test("the Bot list catches up on missed avatar edits when workspace sync reconnects", async () => {
  await exerciseOnboarding("bot-avatar-sync");
});

test("late snapshots cannot replace confirmed Bot avatars across sync or connection changes", async () => {
  await exerciseOnboarding("bot-avatar-races");
});

test("a failed initial settings fetch shows Retry and then loads the provider form", async () => {
  await exerciseOnboarding("retry");
});

test("Disconnect returns to pairing while initial settings are loading", async () => {
  await exerciseOnboarding("loading-disconnect");
});

test("Disconnect returns to pairing after initial settings fail", async () => {
  await exerciseOnboarding("error-disconnect");
});

test.each(["local", "remote"])("inline provider switching and custom model discovery work for a %s daemon", async location => {
  await exerciseOnboarding(`${location}-custom`);
});

test("a read-only remote daemon offers Re-check and Continue into the guarded workspace", async () => {
  await exerciseOnboarding("read-only");
});

test("Skip opens a queued Device Notification in the guarded workspace and expires on re-pairing or relaunch", async () => {
  const storage = await exerciseOnboarding("skip");
  await exerciseOnboarding("relaunch", storage);
});

test("an environment-configured provider bypasses the setup form", async () => {
  await exerciseOnboarding("auto-skip");
});

test.each(["request", "event", "poll"])("a provider removal detected by %s guards the focused Conversation and preserves its draft", async source => {
  await exerciseOnboarding(`provider-removal-${source}`);
});

test("a settings refetch failure preserves the confirmed no-provider guards", async () => {
  await exerciseOnboarding("provider-refetch-error");
});

test("retry clears the remote-switch login startup warning without leaving the workspace", async () => {
  await exerciseOnboarding("login-autostart-retry");
});
