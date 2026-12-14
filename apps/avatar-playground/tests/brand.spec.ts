import { expect, test } from "@playwright/test";

test("the side logo is a separate brand preview and keeps its theme colors", async ({ page }) => {
  await page.goto("/");
  const brand = page.getByRole("region", { name: "Metheus logo" });
  const logo = brand.locator("svg");
  await expect(logo).toHaveAttribute("viewBox", "88 88 848 848");
  await expect(page.getByRole("navigation", { name: "Characters" }).getByText(/logo/i)).toHaveCount(0);
  const colors = () => logo.evaluate(svg => [...svg.querySelectorAll("path, circle")].map(node => getComputedStyle(node).fill));
  const light = await colors();
  await page.getByRole("button", { name: "Dark", exact: true }).click();
  const dark = await colors();
  expect(light[0]).toBe("rgb(255, 51, 1)");
  expect(dark[0]).toBe(light[0]);
  expect(dark[1]).not.toBe(light[1]);
  expect(dark[2]).not.toBe(light[2]);
});

test("entrance springs back to still, replays, and yields to focus without resetting the character", async ({ page }) => {
  await page.clock.install({ time: new Date("2026-01-01T00:00:00Z") });
  await page.goto("/");
  const brand = page.getByRole("region", { name: "Metheus logo" });
  const logo = brand.locator("svg");
  const play = (name: string) => brand.getByRole("button", { name }).click();
  const mark = () => logo.evaluate(node => node.innerHTML);
  await page.getByRole("button", { name: "Metheus", exact: true }).click();
  const preview = page.getByRole("img", { name: "Metheus preview" });
  const character = () => preview.evaluate(node => node.innerHTML);
  const tilt = () => logo.evaluate(svg => {
    const matrix = svg.querySelector<SVGPathElement>('path[fill="currentColor"]')!.getCTM()!;
    return Math.atan2(matrix.b, matrix.a) * 180 / Math.PI;
  });
  const timeline = page.getByRole("slider", { name: "Motion timeline" });
  await page.clock.pauseAt(new Date("2026-01-01T00:00:10Z"));
  const still = await mark();
  await page.getByRole("button", { name: "Replay", exact: true }).click();
  await page.clock.runFor(400);
  const working = await character();
  expect(await mark()).toBe(still);
  await play("Entrance");
  await expect(logo).toBeInViewport();
  await page.clock.runFor(128);
  const pressed = await mark();
  const anticipation = await tilt();
  expect(anticipation).toBeGreaterThan(5);
  expect(await character()).not.toBe(working);
  // The flame tip and base sit close to opposite edges in the original canvas.
  await page.clock.runFor(208);
  expect(await tilt()).toBeLessThan(-5);
  const inside = await logo.evaluate(svg => {
    const bounds = svg.getBoundingClientRect();
    const body = svg.querySelector('path[fill="currentColor"]') as SVGPathElement;
    const transform = body.getScreenCTM()!;
    const length = body.getTotalLength();
    for (let i = 0; i < length; i += 2) {
      const { x, y } = body.getPointAtLength(i).matrixTransform(transform);
      if (x < bounds.left || x > bounds.right || y < bounds.top || y > bounds.bottom) return false;
    }
    return true;
  });
  expect(inside).toBe(true);
  await page.clock.runFor(432);
  expect(await mark()).toBe(still);
  await play("Entrance");
  await page.clock.runFor(128);
  expect(await mark()).toBe(pressed);
  await play("Focus");
  expect(await mark()).toBe(pressed);
  await page.clock.runFor(256);
  const focus = await tilt();
  expect(focus).toBeGreaterThan(1);
  expect(focus).toBeLessThan(anticipation);
  await page.clock.runFor(320);
  expect(await mark()).toBe(still);
  expect(Number(await timeline.getAttribute("aria-valuenow"))).toBeGreaterThan(1600);
});

test("only the flame pulses while connecting and still or reduced motion restores the mark", async ({ page }) => {
  await page.clock.install({ time: new Date("2026-01-01T00:00:00Z") });
  await page.goto("/");
  const brand = page.getByRole("region", { name: "Metheus logo" });
  const logo = brand.locator("svg");
  const mark = () => logo.evaluate(node => node.innerHTML);
  const still = await mark();
  await page.clock.pauseAt(new Date("2026-01-01T00:00:10Z"));
  const bounds = () => logo.evaluate(svg => [...svg.querySelectorAll("path, circle")].map(shape => shape.getBoundingClientRect().toJSON()));
  const before = await bounds();
  await brand.getByRole("button", { name: "Connecting" }).click();
  await expect(logo).toBeInViewport();
  await page.clock.runFor(1200);
  const opacities = () => logo.evaluate(svg => [...svg.querySelectorAll("path, circle")].map(shape => {
    let opacity = 1;
    for (let part: Element | null = shape; part && part !== svg; part = part.parentElement) {
      opacity *= Number(getComputedStyle(part).opacity);
    }
    return opacity;
  }));
  await expect.poll(opacities).toEqual([expect.closeTo(0.56, 2), 1, 1]);
  expect(await bounds()).toEqual(before);
  await page.getByRole("combobox", { name: "State", exact: true }).selectOption("replying");
  await page.clock.runFor(2400);
  expect(await opacities()).toEqual([expect.closeTo(0.56, 2), 1, 1]);
  await brand.getByRole("button", { name: "Still" }).click();
  expect(await mark()).toBe(still);
  await page.emulateMedia({ reducedMotion: "reduce" });
  for (const name of ["Connecting", "Entrance", "Focus"]) {
    await brand.getByRole("button", { name }).click();
    await page.clock.runFor(240);
    expect(await mark()).toBe(still);
  }
});
