import { expect, test } from "@playwright/test";

test("Moods keeps the inspector selection through every still pose and background", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  await page.goto("/");
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  const select = (name: string) => page.getByRole("combobox", { name, exact: true });
  await button("Moods").click();
  const preview = page.getByRole("img", { name: "Moods preview" });
  await select("Palette").selectOption("lagoon");
  await select("Face").selectOption("cushion");
  await select("Eyes").selectOption("almond");
  await select("Mouth").selectOption("grin");
  await expect(button("Play")).toBeDisabled();
  const states = await select("State").getByRole("option").allTextContents();
  expect(states).toHaveLength(14);
  const stills = new Set<string>();
  for (const pose of states) {
    await select("State").selectOption(pose);
    stills.add(await preview.innerHTML());
  }
  expect(stills.size).toBe(states.length);
  await expect(select("Face")).toHaveValue("cushion");
  await expect(select("Eyes")).toHaveValue("almond");
  await expect(select("Mouth")).toHaveValue("grin");
  for (const theme of ["Light", "Dark"]) {
    await button(theme).click();
    for (const size of [16, 24, 32, 48, 96]) {
      const icon = page.getByRole("img", { name: `Moods at ${size} px` });
      await select("State").selectOption("waiting");
      const waiting = await icon.screenshot();
      await select("State").selectOption("attention");
      expect(await icon.screenshot()).not.toEqual(waiting);
      await expect(icon).toHaveCSS("width", `${size}px`);
      await expect(icon).toHaveCSS("height", `${size}px`);
    }
  }
  const held = await preview.innerHTML();
  await button("Hide preview").click();
  await expect(preview).toHaveCount(0);
  await button("Show preview").click();
  expect(await preview.innerHTML()).toBe(held);
});

test("Moods takes a new request from the current completion pose on the paused timeline", async ({ page }) => {
  await page.goto("/");
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  await button("Moods").click();
  const state = page.getByRole("combobox", { name: "State" });
  const preview = page.getByRole("img", { name: "Moods preview" });
  await state.selectOption("idle");
  const rest = await preview.innerHTML();
  await button("Done").click();
  for (let frame = 0; frame < 8; frame++) await button("Next frame").click();
  const gesture = await preview.innerHTML();
  expect(gesture).not.toEqual(rest);
  await state.selectOption("attention");
  expect(await preview.innerHTML()).toBe(gesture);
  await button("Next frame").click();
  expect(await preview.innerHTML()).not.toEqual(gesture);
  await button("Previous frame").click();
  expect(await preview.innerHTML()).toBe(gesture);
});
