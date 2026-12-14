import { expect, test } from "@playwright/test";

test("each selectable style keeps its designed palettes distinct at every desktop size", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  await page.goto("/");
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  await button("Gallery").click();
  await button("All Palettes").click();
  await button("All sizes").click();
  const characters = page.getByRole("navigation", { name: "Characters" });
  const gallery = page.getByRole("region", { name: "All Palettes" });
  for (const name of ["Cats", "Clay", "Critters", "Dogs", "Gaze", "Gaze 3D", "Initial Face", "Moods",
    "Pixelbot", "Sprouts", "Thumbs", "Voxel Art", "Voxel Bot", "Metheus"]) {
    await characters.getByRole("button", { name, exact: true }).click();
    const count = await page.getByRole("combobox", { name: "Palette" }).getByRole("option").count();
    if (name === "Metheus") expect(count).toBe(1);
    else expect(count).toBeGreaterThanOrEqual(8);
    const samples = await gallery.getByRole("img").evaluateAll(images => images.map(svg => ({
      size: svg.getBoundingClientRect().width,
      colors: [...svg.querySelectorAll("path, circle")].map(part => getComputedStyle(part).fill).join(" "),
    })));
    for (const size of [16, 24, 32, 48, 96]) {
      const colors = samples.filter(sample => sample.size === size).map(sample => sample.colors);
      expect(new Set(colors).size, `${name} at ${size} px`).toBe(count);
    }
  }
});

test("All Palettes holds the shape and action fixed while All States holds its colors", async ({ page }) => {
  await page.goto("/");
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  const select = (name: string) => page.getByRole("combobox", { name, exact: true });
  await button("Sprouts").click();
  await select("Flowers").selectOption("tulips");
  await select("State").selectOption("idle");
  await button("Done").click();
  await button("Gallery").click();
  await button("All Palettes").click();
  const palettes = page.getByRole("region", { name: "All Palettes" }).getByRole("img");
  await expect(palettes).toHaveCount(await select("Palette").getByRole("option").count());
  const shapes = () => palettes.evaluateAll(images => images.map(image =>
    image.innerHTML.replace(/(fill|stroke)="[^"]+"/g, "")));
  const initial = await shapes();
  for (let i = 0; i < 10; i++) await button("Next frame").click();
  const moving = await shapes();
  expect(new Set(moving).size).toBe(1);
  expect(moving[0]).not.toEqual(initial[0]);
  expect(new Set(await palettes.evaluateAll(images => images.map(image => image.innerHTML))).size).toBe(moving.length);
  await button("All States").click();
  await expect(palettes).toHaveCount(0);
  const states = page.getByRole("region", { name: "All States" }).getByRole("img");
  await expect(states).toHaveCount(14);
  const colors = await states.evaluateAll(images => images.map(image =>
    [...image.querySelectorAll("[fill]")].map(node => node.getAttribute("fill")).join(" ")));
  expect(new Set(colors).size).toBe(1);
  await button("24 px").click();
  for (const theme of ["Light", "Dark", "Grayscale"]) {
    await button(theme).click();
    const snapshot = (pose: string) => page.getByRole("img", { name: `${pose} at 24 px` }).screenshot();
    expect(await snapshot("waiting")).not.toEqual(await snapshot("attention"));
    expect(await snapshot("blocked")).not.toEqual(await snapshot("unknown"));
  }
  await expect(select("Flowers")).toHaveValue("tulips");
  await button("All Palettes").click();
  await button("96 px").click();
  expect(await shapes()).toEqual(moving);
});

test("leaving a moving Gallery releases its frame work, even with inspection and a looping recording", async ({ page }) => {
  await page.goto("/");
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  const running = () => page.evaluate(async () => {
    const tick = window.requestAnimationFrame;
    let scheduled = false;
    try {
      window.requestAnimationFrame = callback => { scheduled = true; return tick(callback); };
      for (let i = 0; i < 6; i++) {
        if (i === 3) scheduled = false;
        await new Promise(tick);
      }
      return scheduled;
    } finally {
      window.requestAnimationFrame = tick;
    }
  });
  await button("Motion").click();
  await button("Inspect parts").click();
  await button("Trails").click();
  await button("Loop range").click();
  await button("Play").click();
  for (let i = 0; i < 2; i++) {
    await button("Gallery").click();
    await button("All Styles").click();
    await expect.poll(running).toBe(true);
    await button("All States").click();
    await expect.poll(running).toBe(false);
    await button("Motion").click();
    await expect.poll(running).toBe(true);
  }
  await button("Hide preview").click();
  await expect.poll(running).toBe(false);
});

test("Gallery compares the registered characters at actual sizes and preserves the inspected identity", async ({ page }) => {
  await page.goto("/");
  const button = (name: string) => page.getByRole("button", { name, exact: true });
  const seed = page.getByLabel("Identity seed");
  await seed.fill("orbit");
  const choices = await page.getByRole("navigation", { name: "Characters" }).getByRole("button").allTextContents();
  await button("Lock Eyes").click();
  await button("Next frame").click();
  const preview = page.getByRole("img", { name: "Pixelbot preview" });
  const before = await preview.innerHTML();
  await button("Gallery").click();
  await expect(preview).toHaveCount(0);
  const gallery = page.getByRole("region", { name: "All Styles" });
  await expect(gallery.getByRole("img")).toHaveCount(choices.length);
  for (const name of choices) {
    await expect(gallery.getByRole("img", { name: `${name} at 96 px`, exact: true })).toHaveCSS("width", "96px");
  }
  const current = gallery.getByRole("img", { name: "Pixelbot at 96 px" });
  expect(await current.innerHTML()).toEqual(before);
  await button("All sizes").click();
  for (const size of [16, 24, 32, 48, 96]) {
    await expect(gallery.getByRole("img", { name: `Pixelbot at ${size} px` })).toHaveCSS("width", `${size}px`);
  }
  await button("Grayscale").click();
  await expect(current).toHaveCSS("filter", "grayscale(1)");
  await button("Dark").click();
  await expect(current).toHaveCSS("filter", "none");
  await button("Motion").click();
  await expect(gallery).toHaveCount(0);
  await expect(seed).toHaveValue("orbit");
  await expect(button("Lock Eyes")).toHaveAttribute("aria-pressed", "true");
  expect(await preview.innerHTML()).toEqual(before);
});
