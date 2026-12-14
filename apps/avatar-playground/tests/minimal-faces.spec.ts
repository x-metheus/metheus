import { expect, test, type Locator } from "@playwright/test";

// Inspect rasterized artwork on the same pixel grid as the desktop size samples.
async function pixels(icon: Locator) {
  return icon.evaluate(async svg => {
    const image = new Image();
    image.src = `data:image/svg+xml,${encodeURIComponent(svg.outerHTML)}`;
    await image.decode();
    const canvas = document.createElement("canvas");
    const size = image.width;
    canvas.width = canvas.height = size;
    const context = canvas.getContext("2d")!;
    context.drawImage(image, 0, 0);
    const rgba = context.getImageData(0, 0, size, size).data;
    let left = 0, right = 0, mouth = 0;
    for (let i = 0; i < size * size; i++) {
      if (rgba[4 * i + 3] < 200 || rgba[4 * i + 1] > 155) continue;
      if (Math.floor(i / size) + 0.5 >= size * 0.62) mouth++;
      else if (i % size < size / 2) left++;
      else right++;
    }
    return { left, right, mouth, corner: rgba[3], image: canvas.toDataURL() };
  });
}

for (const name of ["Gaze", "Gaze 3D", "Initial Face"]) {
  test(`${name} has legible desktop previews, independent controls and reduced motion`, async ({ page }) => {
    await page.emulateMedia({ reducedMotion: "reduce" });
    await page.goto("/");
    const button = (name: string) => page.getByRole("button", { name, exact: true });
    const characters = page.getByRole("navigation", { name: "Characters" });
    if (name === "Initial Face") await characters.getByRole("button", { name: "Gaze 3D" }).click();
    await characters.getByRole("button", { name, exact: true }).click();
    const preview = page.getByRole("img", { name: `${name} preview` });
    const state = page.getByRole("combobox", { name: "State", exact: true });
    await expect(button("Play")).toBeDisabled();
    const poses = new Set<string>();
    for (const pose of await state.getByRole("option").allTextContents()) {
      await state.selectOption(pose);
      poses.add((await pixels(preview)).image);
    }
    expect(poses.size).toBe(14);
    const icons = [16, 24, 32, 48, 96].map(size => page.getByRole("img", { name: `${name} at ${size} px` }));
    const samples = () => Promise.all(icons.map(pixels));
    for (const theme of ["Light", "Dark"]) {
      await button(theme).click();
      await state.selectOption("idle");
      const idle = await samples();
      await state.selectOption("waiting");
      const waiting = await samples();
      await state.selectOption("attention");
      const attention = await samples();
      await state.selectOption("replying");
      const replying = await samples();
      for (const [i, sample] of idle.entries()) {
        expect(sample.corner).toBe(0);
        expect(Math.min(sample.left, sample.right)).toBeGreaterThan(0);
        expect(sample.mouth > 0).toBe(name === "Initial Face");
        expect(replying[i]!.mouth).toBeGreaterThan(0);
        expect(attention[i]!.image).not.toEqual(waiting[i]!.image);
      }
    }
    await state.selectOption("idle");
    for (const axis of ["Eyes", "Spacing", name === "Initial Face" ? "Initial" : "Shape"]) {
      const control = page.getByRole("combobox", { name: axis, exact: true });
      const appearances = new Set<string>();
      for (let index = 0; index < 3; index++) {
        await control.selectOption({ index });
        appearances.add((await pixels(icons[0]!)).image);
      }
      expect(appearances.size).toBe(3);
    }
    await page.emulateMedia({ reducedMotion: "no-preference" });
    await button("Done").click();
    for (let i = 0; i < 7; i++) await button("Next frame").click();
    const midGesture = await pixels(preview);
    await state.selectOption("replying");
    expect((await pixels(preview)).image).toBe(midGesture.image);
    await page.getByRole("slider", { name: "Motion timeline" }).press("End");
    expect((await pixels(preview)).image).not.toBe(midGesture.image);
    await button("Hide preview").click();
    await expect(preview).toHaveCount(0);
    await button("Show preview").click();
    await expect(preview).toBeVisible();
  });
}
