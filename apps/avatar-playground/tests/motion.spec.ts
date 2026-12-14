import { expect, test } from "@playwright/test";

test("inspection follows the visible Sprouts joints without changing playback or the comparison", async ({ page }) => {
  await page.goto("/");
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  await button("Sprouts").click();
  const preview = page.getByRole("img", { name: "Sprouts preview" });
  const timeline = page.getByRole("slider", { name: "Motion timeline" });
  const overlay = page.locator("[data-inspection]");
  await expect(overlay).toHaveCount(0);
  const original = await preview.innerHTML();
  await button("Inspect parts").click();
  for (const name of ["Hierarchy", "Pivots", "Anchors", "Bounds", "Clipping", "Trails"]) {
    await button(name).click();
    await expect(overlay.locator(`[data-guide="${name}"]`).first()).toBeAttached();
  }
  await expect(timeline).toHaveAttribute("aria-valuenow", "0");
  expect(await preview.innerHTML()).toEqual(original);
  const isolate = page.getByRole("combobox", { name: "Isolate part" });
  await isolate.selectOption("stem");
  await expect(preview.locator('[data-part="pot"]')).toBeHidden();
  await expect(preview.locator('[data-part="stem"]')).toBeVisible();
  await expect(page.getByRole("img", { name: "Sprouts at 96 px" }).locator('[data-part="pot"]')).toBeVisible();
  await button("Next frame").click();
  await expect(overlay.locator('[data-guide="Trails"]').first()).toHaveAttribute("points", /\S+ \S+/);
  await isolate.selectOption("");
  await timeline.press("Home");
  for (const pose of ["replying", "working", "attention", "waiting", "blocked"]) {
    for (let i = 0; i < 5; i++) await button("Next frame").click();
    await page.getByRole("combobox", { name: "State" }).selectOption(pose);
    const separation = await preview.evaluate(svg => {
      const point = (id: string, x: number, y: number) => new DOMPoint(x, y).matrixTransform(
        svg.querySelector<SVGGElement>(`[data-part="${id}"]`)!.getCTM()!);
      const rim = point("pot", 50, 46), root = point("stem", 0, 0);
      return Math.hypot(rim.x - root.x, rim.y - root.y);
    });
    expect(separation).toBeLessThan(0.001);
  }
  const paused = await preview.innerHTML();
  await button("Inspect parts").click();
  await expect(overlay).toHaveCount(0);
  expect(await preview.innerHTML()).toEqual(paused);
  for (let i = 0; i < 3; i++) {
    await button("Previous frame").click();
    await button("Next frame").click();
    expect(await preview.innerHTML()).toEqual(paused);
  }
});

test("scrub, isolate and interrupt the same recording", async ({ page }) => {
  await page.goto("/");
  const preview = page.getByRole("img", { name: "Pixelbot preview" });
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  const timeline = page.getByRole("slider", { name: "Motion timeline" });
  const speed = page.getByRole("combobox", { name: "Playback speed" });
  const state = page.getByRole("combobox", { name: "State" });
  const artwork = () => preview.evaluate(svg => svg.innerHTML);
  await expect(timeline).toHaveAttribute("aria-valuenow", "0");
  await button("Next frame").click();
  const first = await artwork();
  await button("Previous frame").click();
  expect(await artwork()).not.toEqual(first);
  await button("Next frame").click();
  expect(await artwork()).toEqual(first);
  for (const rate of ["0.1", "0.25", "0.5", "1", "2"]) await speed.selectOption(rate);
  await button("Replay").click();
  await expect(state).toHaveValue("working");
  await state.selectOption("attention");
  await expect(state).toHaveValue("attention");
  await button("Pause").click();
  const paused = await artwork();
  await timeline.press("Home");
  await expect(state).toHaveValue("queued");
  await timeline.press("End");
  await expect(state).toHaveValue("attention");
  expect(await artwork()).not.toEqual(paused);
  await button("Face only").click();
  const face = await artwork();
  await button("Body only").click();
  expect(await artwork()).not.toEqual(face);
  await button("Static").click();
  await expect(button("Play")).toBeDisabled();
  await state.selectOption("waiting");
  const still = await artwork();
  await state.selectOption("blocked");
  expect(await artwork()).not.toEqual(still);
  await button("Full").click();
  await button("Done").click();
  await button("Play").click();
  await expect(timeline).not.toHaveAttribute("aria-valuenow", "0");
  await button("Pause").click();
  await expect(state).toHaveValue("blocked");
  await expect(preview.locator('[data-part="panel"]')).not.toHaveAttribute("transform");
});
