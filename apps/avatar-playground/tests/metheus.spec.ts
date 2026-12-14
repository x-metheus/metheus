import { readFileSync } from "node:fs";
import { expect, test, type Locator, type Page } from "@playwright/test";

const reference = readFileSync(new URL("../../../docs/assets/metheus-front-reference.svg", import.meta.url), "utf8");
const sizes = [16, 24, 32, 48, 96];

// Measure parts in the head's coordinate system, independent of tilt and compression.
async function face(image: Locator) {
  return image.evaluate(svg => {
    const part = (id: string) => svg.querySelector<SVGGElement>(`[data-part="${id}"]`)!;
    const head = part("head").getCTM()!;
    function local(id: string) {
      const node = part(id);
      const matrix = head.inverse().multiply(node.getCTM()!);
      const box = node.getBBox();
      const { x, y } = new DOMPoint(box.x + box.width / 2, box.y + box.height / 2).matrixTransform(matrix);
      return { x, y, width: matrix.a * box.width, height: matrix.d * box.height,
        opacity: Number(getComputedStyle(node).opacity) };
    }
    return { eye: local("left-eye"), mouth: local("mouth"), flame: local("flame"),
      roll: Math.atan2(head.b, head.a) * 180 / Math.PI, scale: Math.hypot(head.a, head.b),
      stretch: Math.hypot(head.c, head.d) / Math.hypot(head.a, head.b),
      center: new DOMPoint(512, 512).matrixTransform(head).y / (svg as SVGSVGElement).height.baseVal.value };
  });
}

async function advance(page: Page, frames: number) {
  await page.getByRole("button", { name: "Next frame", exact: true }).evaluate((button, count) => {
    for (let i = 0; i < count; i++) (button as HTMLButtonElement).click();
  }, frames);
}

test("work scans and blinks while the flame breathes, speech opens the mouth and attention holds", async ({ page }) => {
  await page.goto("/");
  await page.getByRole("button", { name: "Metheus", exact: true }).click();
  const image = page.getByRole("img", { name: "Metheus preview" });
  const state = page.getByRole("combobox", { name: "State", exact: true });
  async function samples(count: number) {
    const poses = [];
    for (let i = 0; i < count; i++) {
      await advance(page, 3);
      poses.push(await face(image));
    }
    return poses;
  }
  const range = (values: number[]) => Math.max(...values) - Math.min(...values);
  await state.selectOption("working");
  const work = await samples(70);
  expect(range(work.map(p => p.eye.x))).toBeGreaterThan(25);
  expect(range(work.map(p => p.eye.height))).toBeGreaterThan(40);
  expect(range(work.map(p => p.flame.height))).toBeGreaterThan(5);
  expect(range(work.map(p => p.roll))).toBeGreaterThan(1);
  await state.selectOption("replying");
  await advance(page, 24);
  const speech = await samples(25);
  expect(range(speech.map(p => p.mouth.height))).toBeGreaterThan(15);
  await state.selectOption("attention");
  await advance(page, 30);
  for (const pose of await samples(5)) expect(pose.eye.x).toBeCloseTo(404);
});

test("Done compresses, turns once at large sizes and rebounds, with a compact hop in chat", async ({ page }) => {
  await page.goto("/");
  await page.getByRole("button", { name: "Metheus", exact: true }).click();
  await page.getByRole("combobox", { name: "State", exact: true }).selectOption("idle");
  await page.getByRole("button", { name: "Done", exact: true }).click();
  const large = page.getByRole("img", { name: "Metheus at 96 px" });
  const chat = page.getByRole("img", { name: "Metheus at 32 px" });
  await advance(page, 11);
  expect((await face(large)).stretch).toBeLessThan(0.8);
  await advance(page, 7);
  expect((await face(large)).roll).toBeGreaterThan(30);
  await advance(page, 8);
  for (const size of sizes) {
    const pose = await face(page.getByRole("img", { name: `Metheus at ${size} px` }));
    expect(pose.center).toBeLessThan(0.45);
    expect(pose.eye.x).toBeGreaterThan(370);
    expect(pose.eye.y).toBeCloseTo(630);
    if (size >= 96) expect(Math.abs(pose.roll)).toBeGreaterThan(145);
    else expect(Math.abs(pose.roll)).toBeLessThan(15);
  }
  await advance(page, 8);
  expect((await face(large)).roll).toBeLessThan(-30);
  await advance(page, 7);
  expect((await face(large)).stretch).toBeLessThan(0.85);
  await advance(page, 8);
  expect((await face(large)).stretch).toBeGreaterThan(1.02);
  await advance(page, 25);
  for (const image of [large, chat]) expect((await face(image)).roll).toBeCloseTo(0);
});

test("work interrupts the turn from its visible angle and velocity", async ({ page }) => {
  await page.goto("/");
  await page.getByRole("button", { name: "Metheus", exact: true }).click();
  const state = page.getByRole("combobox", { name: "State", exact: true });
  await state.selectOption("idle");
  await page.getByRole("button", { name: "Done", exact: true }).click();
  const image = page.getByRole("img", { name: "Metheus preview" });
  await advance(page, 28);
  const before = await face(image);
  expect(before.roll).toBeLessThan(-90);
  await state.selectOption("working");
  expect((await face(image)).roll).toBeCloseTo(before.roll);
  await advance(page, 1);
  const next = await face(image);
  expect(next.roll).toBeGreaterThan(before.roll);
  expect(next.roll - before.roll).toBeLessThan(35);
  await advance(page, 22);
  const back = await face(image);
  expect(back.roll).toBeGreaterThan(0);
  expect(back.roll).toBeLessThan(15);
  expect(back.mouth.opacity).toBeGreaterThan(0.99);
});

test("all sustained poses stay readable with motion reduced, including focused work and a direct request", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  await page.goto("/");
  await page.getByRole("button", { name: "Metheus", exact: true }).click();
  const image = page.getByRole("img", { name: "Metheus preview" });
  const poses = new Map<string, Awaited<ReturnType<typeof face>>>();
  const state = page.getByRole("combobox", { name: "State", exact: true });
  for (const pose of await state.locator("option").allTextContents()) {
    await state.selectOption(pose);
    poses.set(pose, await face(image));
    if (pose === "working") {
      const small = await face(page.getByRole("img", { name: "Metheus at 16 px" }));
      expect(small.mouth.width * small.scale).toBeGreaterThanOrEqual(2);
      expect(small.mouth.height * small.scale).toBeGreaterThan(0.65);
    }
  }
  const work = poses.get("working")!;
  expect(work.eye.width).toBeCloseTo(work.eye.height);
  expect(work.mouth.opacity).toBe(1);
  expect(work.mouth.width).toBeGreaterThan(3 * work.mouth.height);
  expect(poses.get("replying")!.mouth.height).toBeGreaterThan(work.mouth.height);
  expect(poses.get("idle")!.mouth.opacity).toBe(0);
  expect(poses.get("waiting")!.eye.x).toBeLessThan(370);
  expect(poses.get("attention")!.eye.x).toBeCloseTo(404);
  expect(poses.get("attention")!.scale).toBeGreaterThan(poses.get("waiting")!.scale);
  expect(new Set([...poses.values()].map(p => JSON.stringify(p))).size).toBe(14);
});

test("Metheus keeps the approved silhouette, eyes and orange flame on transparent light and dark canvases", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  await page.goto("/");
  await page.getByRole("button", { name: "Metheus", exact: true }).click();
  await page.getByRole("combobox", { name: "State", exact: true }).selectOption("idle");
  await expect(page.getByRole("button", { name: "Done", exact: true })).toBeDisabled();
  await expect(page.getByRole("combobox", { name: "Palette" })).toBeDisabled();
  await expect(page.getByText("Palette", { exact: true })).toHaveCSS("opacity", "0.5");
  await expect(page.getByLabel("Flame color")).toBeDisabled();
  for (const theme of ["Light", "Dark"]) {
    await page.getByRole("button", { name: theme, exact: true }).click();
    await page.getByLabel("Identity seed").fill(theme);
    for (const size of [256, ...sizes]) {
      const image = page.getByRole("img", { name: size === 256 ? "Metheus preview" : `Metheus at ${size} px` });
      await expect(image).toHaveCSS("width", `${size}px`);
      const difference = await image.evaluate(async (element, { reference, theme, size }) => {
        const actual = element.cloneNode(true) as SVGSVGElement;
        const paths = element.querySelectorAll("path");
        actual.querySelectorAll("path").forEach((path, i) => path.setAttribute("fill", getComputedStyle(paths[i]).fill));
        const expected = new DOMParser().parseFromString(reference, "image/svg+xml").documentElement;
        expected.querySelector("rect")!.remove();
        if (theme === "Dark") {
          expected.querySelector("path")!.setAttribute("fill", "#FFFFFF");
          expected.querySelectorAll("circle").forEach(eye => eye.setAttribute("fill", "#000000"));
        }
        async function pixels(svg: Element) {
          svg.setAttribute("width", String(size));
          svg.setAttribute("height", String(size));
          const image = new Image();
          image.src = `data:image/svg+xml,${encodeURIComponent(svg.outerHTML)}`;
          await image.decode();
          const canvas = document.createElement("canvas");
          canvas.width = canvas.height = size;
          const ctx = canvas.getContext("2d")!;
          ctx.drawImage(image, 0, 0);
          return ctx.getImageData(0, 0, size, size).data;
        }
        const a = await pixels(actual), b = await pixels(expected);
        return a.reduce((sum, value, i) => sum + Math.abs(value - b[i]), 0) / 255;
      }, { reference, theme, size });
      // Circle primitives and equivalent arc paths can differ slightly on antialiased edges.
      expect(difference, `${theme} ${size}px`).toBeLessThan(size / 4);
    }
  }
});
