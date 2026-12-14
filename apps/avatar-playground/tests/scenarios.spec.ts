import { expect, test } from "@playwright/test";
import { avatarScenarios } from "../../../packages/avatar/src/replay";

test("loop the selected interval, pause when hidden and resume from the same playhead", async ({ page }) => {
  await page.clock.install({ time: new Date(2026, 0, 1) });
  await page.goto("/");
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  const timeline = page.getByRole("slider", { name: "Motion timeline" });
  await button("Motion").click();
  await page.clock.pauseAt(new Date(2026, 0, 1, 0, 1));
  await button("Loop range").click();
  await button("working at 700 ms").click();
  await button("Set loop start").click();
  await button("replying at 1800 ms").click();
  await button("Set loop end").click();
  await button("Replay").click();
  await page.clock.runFor(1450);
  await button("Pause").click();
  const time = Number(await timeline.inputValue());
  expect(time).toBeGreaterThan(1000);
  expect(time).toBeLessThanOrEqual(1050);
  await button("Preview").click();
  await button("Play").click();
  await button("Hide preview").click();
  await page.clock.runFor(500);
  await expect(timeline).toHaveValue(String(time));
  await expect(button("Play")).toBeDisabled();
  await button("Show preview").click();
  await button("Motion").click();
  await expect(button("Loop range")).toHaveAttribute("aria-pressed", "true");
  await button("Loop range").click();
  await button("Replay").click();
  await expect(timeline).toHaveValue("0");
  await page.getByRole("combobox", { name: "Scenario" }).selectOption({ label: "Rapid changes · 80 ms" });
  await expect(page.getByRole("img", { name: "Pixelbot preview" })).toBeInViewport();
  await page.clock.runFor(520);
  await expect(page.getByRole("combobox", { name: "State" })).toHaveValue("blocked");
  await page.clock.runFor(80);
  await expect(page.getByRole("combobox", { name: "State" })).toHaveValue("unknown");
});

test("Motion replays all eight recordings, exposes event boundaries and preserves the inspected pose", async ({ page }) => {
  await page.goto("/");
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  const timeline = page.getByRole("slider", { name: "Motion timeline" });
  const pose = () => page.getByRole("img", { name: "Sprouts preview" }).innerHTML();
  await button("Sprouts").click();
  await button("Inspect parts").click();
  await button("Trails").click();
  await button("Body only").click();
  const speed = page.getByRole("combobox", { name: "Playback speed" });
  await speed.selectOption("0.25");
  await button("Motion").click();
  const scenarios = page.getByRole("combobox", { name: "Scenario" });
  await expect(scenarios.getByRole("option")).toHaveCount(8);
  for (const { name, duration, events } of avatarScenarios) {
    await scenarios.selectOption({ label: name });
    await expect(timeline).toHaveAttribute("max", String(duration));
    await expect(timeline).toHaveAttribute("aria-valuenow", "0");
    for (const { at, frame } of events) {
      await button(`${frame.cue?.kind ?? frame.pose} at ${at} ms`).click();
      await expect(timeline).toHaveAttribute("aria-valuenow", String(at));
      await expect(page.getByRole("combobox", { name: "State" })).toHaveValue(frame.pose);
    }
    await button("Next frame").click();
    const end = await pose();
    await button("Replay").click();
    await expect(button("Pause")).toBeVisible();
    await timeline.press("End");
    await page.getByRole("group", { name: "Scenario events" }).getByRole("button").last().click();
    await button("Next frame").click();
    expect(await pose()).toEqual(end);
  }
  await expect(page.locator('[data-guide="Trails"]').first()).toHaveAttribute("points", /\S+ \S+/);
  const before = await pose();
  await button("Preview").click();
  await expect(speed).toHaveValue("0.25");
  await expect(button("Body only")).toHaveAttribute("aria-pressed", "true");
  expect(await pose()).toEqual(before);
});
