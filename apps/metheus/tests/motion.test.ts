import { expect, test } from "bun:test";
import type { ConversationFrame } from "../src/lib/agentDaemon.ts";
import { ConversationActivity } from "../src/lib/conversationActivity.ts";
import { applyConversationFrame, createConversationFeed, selectConversationTimeline } from "../src/lib/conversationSession.ts";
import { resolveMotion, savedMotion } from "../src/lib/motion.ts";
import { conversationSnapshot } from "./helpers/conversation-snapshot-wire.ts";

test("ChatWait updates never initiate or replay a message entrance", () => {
  const feed = createConversationFeed();
  const activity = new ConversationActivity(feed);
  function receive(frame: ConversationFrame) {
    if (applyConversationFrame(feed, frame, undefined, activity)) activity.observe(frame);
  }
  const message = { kind: "message", message: { role: "user", id: 4, text: "Follow up" }, position: "1", settled: false } as const;
  receive({ event: "chat_wait", data: conversationSnapshot.chatWait });
  receive({ id: "1", event: "item", data: message });
  expect(activity.caughtUp).toBe(false);
  receive({ event: "caught_up", data: null });
  receive({ event: "chat_wait", data: null });
  receive({ event: "chat_wait", data: conversationSnapshot.chatWait });
  expect(activity.caughtUp).toBe(true);
  expect(selectConversationTimeline(feed, "page", activity.arrivals)).toEqual([{ kind: "message", message: message.message }]);
});

test("desktop CSS and Motion transitions share durations, curves and spring parameters", async () => {
  const { motionTokens } = await import("../src/lib/motionTokens.ts");
  const css = await Bun.file(new URL("../src/index.css", import.meta.url)).text();
  for (const [name, seconds] of Object.entries(motionTokens.duration)) {
    expect(css).toContain(`--motion-${name}: ${seconds * 1000}ms;`);
  }
  for (const [name, curve] of Object.entries(motionTokens.ease)) {
    expect(css).toContain(`--motion-${name}: cubic-bezier(${curve.join(", ")});`);
  }
  for (const [name, value] of Object.entries(motionTokens.spring)) {
    if (name !== "type") expect(css).toContain(`--motion-spring-${name}: ${value};`);
  }
});

test("only a missing Motion choice inherits disabled Bot avatars as Reduced", () => {
  expect(savedMotion(null, "false")).toBe("reduced");
  expect(savedMotion(null, "true")).toBe("full");
  expect(savedMotion(null, null)).toBe("full");
  expect(savedMotion("invalid", "false")).toBe("full");
  for (const level of ["full", "reduced", "off"] as const) {
    expect(savedMotion(level, "false")).toBe(level);
  }
});

test.each([
  ["full", "full", "reduced"],
  ["reduced", "reduced", "reduced"],
  ["off", "off", "off"],
] as const)("Motion %s respects the stricter of the setting and OS", (setting, normal, reduced) => {
  expect(resolveMotion(setting, false)).toBe(normal);
  expect(resolveMotion(setting, true)).toBe(reduced);
});
