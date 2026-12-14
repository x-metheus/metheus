import { expect, test } from "@playwright/test";

for (const style of ["Cats", "Dogs"]) {
  test(`${style} keeps the chosen coat and eyes through still poses, themes and tail edits`, async ({ page }) => {
    await page.emulateMedia({ reducedMotion: "reduce" });
    await page.goto("/");
    const button = (name: string) => page.getByRole("button", { name, exact: true });
    const select = (name: string) => page.getByRole("combobox", { name, exact: true });
    await button(style).click();
    const preview = page.getByRole("img", { name: `${style} preview` });
    await expect(button("Play")).toBeDisabled();
    await select("Palette").selectOption({ index: 1 });
    const palette = await select("Palette").inputValue();
    await select("Eyes").selectOption("oval");
    for (const axis of ["Ears", "Pattern", "Tail"]) {
      const shapes = new Set<string>();
      for (const choice of await select(axis).getByRole("option").allTextContents()) {
        await select(axis).selectOption({ label: choice });
        shapes.add((await preview.screenshot()).toString("base64"));
      }
      expect(shapes.size).toBeGreaterThanOrEqual(3);
    }
    const state = select("State");
    const poses = new Set<string>();
    for (const pose of await state.getByRole("option").allTextContents()) {
      await state.selectOption(pose);
      poses.add(await preview.innerHTML());
    }
    expect(poses.size).toBe(14);
    await state.selectOption("working");
    await select("Emotion").selectOption("happy");
    const happy = await preview.screenshot();
    await select("Emotion").selectOption("concerned");
    expect(await preview.screenshot()).not.toEqual(happy);
    await select("Emotion").selectOption("auto");
    const sizes = [16, 24, 32, 48, 96].map(size => page.getByRole("img", { name: `${style} at ${size} px` }));
    for (const theme of ["Light", "Dark"]) {
      await button(theme).click();
      await state.selectOption("waiting");
      const waiting = await Promise.all(sizes.map(icon => icon.screenshot()));
      await state.selectOption("attention");
      for (const [i, icon] of sizes.entries()) expect(await icon.screenshot()).not.toEqual(waiting[i]);
    }
    await expect(select("Palette")).toHaveValue(palette);
    await expect(select("Eyes")).toHaveValue("oval");
    const held = await preview.innerHTML();
    await button("Hide preview").click();
    await expect(preview).toHaveCount(0);
    await button("Show preview").click();
    expect(await preview.innerHTML()).toBe(held);
  });

  test(`${style} crouches, rebounds and turns to the user from mid-jump`, async ({ page }) => {
    await page.goto("/");
    const button = (name: string) => page.getByRole("button", { name, exact: true });
    await button(style).click();
    const preview = page.getByRole("img", { name: `${style} preview` });
    const state = page.getByRole("combobox", { name: "State" });
    await state.selectOption("idle");
    const head = preview.locator('[data-part="head"]');
    const height = () => head.evaluate(node => node.getBoundingClientRect().top - node.closest("svg")!.getBoundingClientRect().top);
    const rest = await height();
    await button("Done").click();
    for (let i = 0; i < 8; i++) await button("Next frame").click();
    expect(await height()).toBeGreaterThan(rest);
    for (let i = 0; i < 9; i++) await button("Next frame").click();
    expect(await height()).toBeLessThan(rest);
    const airborne = await preview.innerHTML();
    await state.selectOption("attention");
    expect(await preview.innerHTML()).toBe(airborne);
    await button("Next frame").click();
    expect(await preview.innerHTML()).not.toBe(airborne);
    await button("Previous frame").click();
    expect(await preview.innerHTML()).toBe(airborne);
  });
}
