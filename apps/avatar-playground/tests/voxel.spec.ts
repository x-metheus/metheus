import { expect, test } from "@playwright/test";

for (const [name, axes] of [
  ["Voxel Art", ["Hair", "Outfit", "Eyes"]],
  ["Voxel Bot", ["Head", "Antenna", "Panel", "Body"]],
] as const) {
  test(`${name} shows the chosen blocks through still poses, interruptions and remounts`, async ({ page }) => {
    await page.emulateMedia({ reducedMotion: "reduce" });
    await page.goto("/");
    const button = (name: string) => page.getByRole("button", { name, exact: true });
    const select = (name: string) => page.getByRole("combobox", { name, exact: true });
    await button(name).click();
    const preview = page.getByRole("img", { name: `${name} preview` });
    const state = select("State");
    await expect(button("Done")).toBeDisabled();
    for (const axis of axes) {
      const before = await preview.screenshot();
      await select(axis).selectOption({ index: 1 });
      expect(await preview.screenshot()).not.toEqual(before);
    }
    const poses = new Set<string>();
    for (const pose of await state.getByRole("option").allTextContents()) {
      await state.selectOption(pose);
      poses.add(await preview.innerHTML());
    }
    expect(poses.size).toBe(14);
    await state.selectOption("working");
    const focused = await preview.innerHTML();
    await select("Emotion").selectOption("concerned");
    expect(await preview.innerHTML()).not.toBe(focused);
    await select("Emotion").selectOption("auto");
    const sizes = [16, 24, 32, 48, 96];
    for (const theme of ["Light", "Dark"]) {
      await button(theme).click();
      const icons = sizes.map(size => page.getByRole("img", { name: `${name} at ${size} px` }));
      await state.selectOption("waiting");
      const waiting = await Promise.all(icons.map(icon => icon.screenshot()));
      await state.selectOption("attention");
      for (const [i, icon] of icons.entries()) {
        await expect(icon).toHaveCSS("width", `${sizes[i]}px`);
        await expect(icon).toHaveCSS("height", `${sizes[i]}px`);
        expect(await icon.screenshot()).not.toEqual(waiting[i]);
      }
    }
    await state.selectOption("idle");
    await page.emulateMedia({ reducedMotion: "no-preference" });
    await button("Done").click();
    for (let i = 0; i < 8; i++) await button("Next frame").click();
    const gesture = await preview.innerHTML();
    await state.selectOption("replying");
    expect(await preview.innerHTML()).toBe(gesture);
    await button("Next frame").click();
    const reply = await preview.innerHTML();
    expect(reply).not.toBe(gesture);
    await button("Hide preview").click();
    await expect(preview).toHaveCount(0);
    await button("Show preview").click();
    expect(await preview.innerHTML()).toBe(reply);
  });
}
