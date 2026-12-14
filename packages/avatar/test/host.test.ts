import { expect, test } from "bun:test";
import { withOfflineHost } from "./offline";

test("a minimal React host can mount, resize, unmount and remount Pixelbot offline", async () => {
  await withOfflineHost(async page => {
    const avatar = page.getByRole("img", { name: "Preview" });
    await page.evaluate("show(96)");
    await avatar.waitFor({ timeout: 2000 });
    const pixels = await avatar.evaluate(async element => {
      const image = new Image();
      image.src = `data:image/svg+xml,${encodeURIComponent(element.outerHTML)}`;
      await image.decode();
      const canvas = document.createElement("canvas");
      const ctx = canvas.getContext("2d")!;
      ctx.drawImage(image, 0, 0);
      const points = [[0, 0], [48, 16], [28, 36], [68, 36], [44, 68]] as const;
      return points.map(([x, y]) =>
        Array.from(ctx.getImageData(x, y, 1, 1).data));
    });
    const mint = [134, 239, 172, 255];
    expect(pixels).toEqual([[0, 0, 0, 0], [21, 47, 56, 255], mint, mint, mint]);
    await page.evaluate("show(32)");
    await page.waitForFunction(() => document.querySelector("svg")?.clientWidth === 32);
    expect(await avatar.boundingBox()).toMatchObject({ width: 32, height: 32 });
    const before = await avatar.screenshot();
    await page.evaluate('show(53, { pose: "idle" })');
    await page.waitForFunction(() => document.querySelector("svg")?.clientWidth === 53);
    expect(await avatar.boundingBox()).toMatchObject({ width: 53, height: 53 });
    await page.evaluate("hide()");
    expect(await avatar.count()).toBe(0);
    await page.evaluate("show(32)");
    expect(await avatar.screenshot()).toEqual(before);
  });
}, 15000);
