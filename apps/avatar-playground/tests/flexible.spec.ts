import { expect, test, type Locator } from "@playwright/test";

// Compare the actual pixels contributed by each feature on the desktop grid.
async function facialContrast(icon: Locator) {
  return icon.evaluate(async svg => {
    const canvas = document.createElement("canvas");
    const size = canvas.width = canvas.height = svg.getBoundingClientRect().width;
    const ctx = canvas.getContext("2d", { willReadFrequently: true })!;
    const background = getComputedStyle(svg.closest("[data-background]")!).backgroundColor;
    async function render(node: Element) {
      const image = new Image();
      image.src = `data:image/svg+xml,${encodeURIComponent(node.outerHTML)}`;
      await image.decode();
      ctx.fillStyle = background;
      ctx.fillRect(0, 0, size, size);
      ctx.drawImage(image, 0, 0);
      const pixels = ctx.getImageData(0, 0, size, size).data;
      return Array.from({ length: size * size }, (_, i) =>
        0.2126 * pixels[4 * i]! + 0.7152 * pixels[4 * i + 1]! + 0.0722 * pixels[4 * i + 2]!);
    }
    const full = await render(svg);
    const contrast = [];
    for (const part of ["left-eye", "right-eye", "mouth"]) {
      const copy = svg.cloneNode(true) as Element;
      copy.querySelector(`[data-part="${part}"]`)!.remove();
      const without = await render(copy);
      contrast.push(Math.max(...full.map((value, i) => Math.abs(value - without[i]!))));
    }
    return Math.min(...contrast);
  });
}

for (const [name, axes] of Object.entries({
  Clay: ["Contour", "Pattern", "Mouth"],
  Critters: ["Body", "Ears", "Mouth"],
  Thumbs: ["Outline", "Build", "Eyes"],
})) {
  test(`${name} exposes custom parts, legible stills and interruptible motion`, async ({ page }) => {
    await page.emulateMedia({ reducedMotion: "reduce" });
    await page.goto("/");
    const button = (name: string) => page.getByRole("button", { name, exact: true });
    const select = (name: string) => page.getByRole("combobox", { name, exact: true });
    await button(name).click();
    const preview = page.getByRole("img", { name: `${name} preview` });
    const icons = [16, 24, 32, 48, 96].map(size => page.getByRole("img", { name: `${name} at ${size} px` }));
    const state = select("State");
    await expect(button("Play")).toBeDisabled();
    const poses = new Set<string>();
    for (const pose of await state.getByRole("option").allTextContents()) {
      await state.selectOption(pose);
      poses.add(await preview.innerHTML());
    }
    expect(poses.size).toBe(14);
    for (const theme of ["Light", "Dark"]) {
      await button(theme).click();
      for (const pose of ["waiting", "attention", "replying"]) {
        await state.selectOption(pose);
        const contrast = await Promise.all(icons.map(facialContrast));
        expect(Math.min(...contrast), `${name} ${theme} ${pose} ${contrast}`).toBeGreaterThan(40);
      }
    }
    await state.selectOption("idle");
    const smile = await preview.innerHTML();
    await select("Emotion").selectOption("concerned");
    expect(await preview.innerHTML()).not.toBe(smile);
    await select("Emotion").selectOption("auto");
    for (const axis of axes) {
      const images = new Set<string>();
      for (const index of [0, 1, 2]) {
        await select(axis).selectOption({ index });
        images.add((await icons[0]!.screenshot()).toString("base64"));
      }
      expect(images.size).toBe(3);
    }
    await page.emulateMedia({ reducedMotion: "no-preference" });
    await button("Done").click();
    for (let i = 0; i < 7; i++) await button("Next frame").click();
    const airborne = await preview.innerHTML();
    await state.selectOption("working");
    expect(await preview.innerHTML()).toBe(airborne);
    await page.getByRole("slider", { name: "Motion timeline" }).press("End");
    expect(await preview.innerHTML()).not.toBe(airborne);
    await button("Hide preview").click();
    await expect(preview).toHaveCount(0);
  });
}
