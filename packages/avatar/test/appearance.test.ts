import { expect, test } from "bun:test";
import { pixelbot } from "../src/styles/pixelbot";
import { withOfflineHost } from "./offline";

test("the offline component draws each choice distinctly even at sidebar size", async () => {
  await withOfflineHost(async page => {
    await page.emulateMedia({ reducedMotion: "reduce" });
    const preview = page.getByRole("img", { name: "Preview" });
    async function draw(size: number, choices: object, detail?: string) {
      await page.evaluate(`show(${size}, undefined, ${JSON.stringify(choices)}, ${JSON.stringify(detail)})`);
      await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
      return (await preview.screenshot()).toString("base64");
    }
    for (const size of [16, 96]) {
      for (const [axis, { choices }] of Object.entries(pixelbot.variants)) {
        const images = new Set<string>();
        for (const choice of choices) images.add(await draw(size, { variants: { [axis]: choice } }));
        expect(images.size).toBe(choices.length);
      }
    }
    const compact = await draw(24, { seed: "orbit" });
    expect(await draw(24, { seed: "orbit" }, "full")).not.toBe(compact);
    expect(await draw(24, { seed: "orbit" }, "compact")).toBe(compact);
    const palettes = new Set<string>();
    for (const palette of Object.keys(pixelbot.palettes)) palettes.add(await draw(32, { palette }));
    expect(palettes.size).toBe(Object.keys(pixelbot.palettes).length);
  });
}, 15000);
