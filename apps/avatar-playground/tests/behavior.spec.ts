import { expect, test } from "@playwright/test";

test("pointer simulations affect only the canvas and stop when attention takes over", async ({ page }) => {
  await page.goto("/");
  const preview = page.getByRole("img", { name: "Pixelbot preview" });
  const comparison = page.getByRole("img", { name: "Pixelbot at 96 px" });
  const pose = () => preview.evaluate(svg => svg.innerHTML);
  const baseline = await pose();
  const edge = { position: { x: 224, y: 128 } };
  await preview.hover(edge);
  expect(await pose()).toEqual(baseline);
  for (const name of ["Track pointer", "Hover", "Press"]) {
    const toggle = page.getByRole("button", { name, exact: true });
    await expect(toggle).toHaveAttribute("aria-pressed", "false");
    await toggle.click();
  }
  await preview.hover(edge);
  const looking = await pose();
  expect(looking).not.toEqual(baseline);
  await preview.hover();
  const hovering = await pose();
  expect(hovering).not.toEqual(looking);
  expect(hovering).not.toEqual(baseline);
  await page.mouse.down();
  expect(await pose()).not.toEqual(hovering);
  expect(await comparison.evaluate(svg => svg.innerHTML)).toEqual(baseline);
  await page.getByRole("combobox", { name: "State" }).selectOption("attention");
  const attention = await pose();
  await page.mouse.up();
  await preview.hover(edge);
  expect(await pose()).toEqual(attention);
  expect(attention).toEqual(await comparison.evaluate(svg => svg.innerHTML));
});

test("the inspector compares behavior on one appearance and preserves the recording", async ({ page }) => {
  await page.goto("/");
  const preview = page.getByRole("img", { name: "Pixelbot preview" });
  const small = page.getByRole("img", { name: "Pixelbot at 32 px" });
  const choice = (name: string) => page.getByRole("combobox", { name, exact: true });
  const movement = page.getByRole("group", { name: "Spontaneous movement" });
  const button = (name: string) => movement.getByRole("button", { name, exact: true });
  const appearance = () => preview.locator("path").evaluateAll(paths => paths.map(path => path.outerHTML));
  const pose = () => preview.evaluate(svg => svg.innerHTML);
  const timeline = page.getByRole("slider", { name: "Motion timeline" });
  const original = await pose();
  const artwork = await appearance();
  await choice("Personality").selectOption("playful");
  expect(await appearance()).toEqual(artwork);
  expect(await pose()).not.toEqual(original);
  await choice("Personality").selectOption("calm");
  expect(await pose()).toEqual(original);
  const seed = page.getByLabel("Behavior seed");
  await seed.fill("orbit");
  expect(await pose()).not.toEqual(original);
  await seed.fill("preview");
  expect(await pose()).toEqual(original);
  await choice("Emotion").selectOption("concerned");
  expect(await pose()).not.toEqual(original);
  await choice("Emotion").selectOption("auto");
  expect(await pose()).toEqual(original);
  for (const name of ["Blink", "Gaze", "Breathing"]) {
    const toggle = button(name);
    await expect(toggle).toHaveAttribute("aria-pressed", "true");
    await toggle.click();
    await expect(toggle).toHaveAttribute("aria-pressed", "false");
  }
  expect(await pose()).not.toEqual(original);
  expect(await pose()).toEqual(await small.evaluate(svg => svg.innerHTML));
  await timeline.press("End");
  await expect(choice("State")).toHaveValue("idle");
  await timeline.press("Home");
  for (const name of ["Blink", "Gaze", "Breathing"]) await button(name).click();
  expect(await pose()).toEqual(original);
});
