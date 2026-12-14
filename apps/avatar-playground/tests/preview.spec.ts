import { expect, test, type Locator } from "@playwright/test";

// Rasterize on the same pixel grid regardless of fractional layout offsets or host background.
async function appearance(avatar: Locator) {
  return avatar.evaluate(async element => {
    const image = new Image();
    image.src = `data:image/svg+xml,${encodeURIComponent(element.outerHTML)}`;
    await image.decode();
    const canvas = document.createElement("canvas");
    canvas.width = image.width;
    canvas.height = image.height;
    canvas.getContext("2d")!.drawImage(image, 0, 0);
    return canvas.toDataURL();
  });
}

test("Preview renders Pixelbot at actual desktop sizes and keeps working offline", async ({ page, context, baseURL }) => {
  const failures: string[] = [];
  page.on("pageerror", error => failures.push(error.message));
  page.on("request", request => {
    if (new URL(request.url()).origin !== baseURL) failures.push(request.url());
  });
  await page.goto("/");
  const preview = page.getByRole("img", { name: "Pixelbot preview" });
  await expect(preview).toHaveCSS("width", "256px");
  await expect(page.getByRole("heading", { name: "Inspector" })).toBeVisible();
  await expect(page.getByText("96 px", { exact: true })).toBeInViewport({ ratio: 1 });
  for (const size of [16, 24, 32, 48, 96]) {
    const icon = page.getByRole("img", { name: `Pixelbot at ${size} px` });
    await expect(icon).toHaveCSS("width", `${size}px`);
    await expect(icon).toHaveCSS("height", `${size}px`);
  }
  await context.setOffline(true);
  const canvas = page.getByRole("region", { name: "Canvas" });
  for (const [theme, color] of [["Dark", "rgb(23, 23, 23)"], ["Light", "rgb(255, 255, 255)"]]) {
    await page.getByRole("button", { name: theme, exact: true }).click();
    await expect(canvas).toHaveCSS("background-color", color);
  }
  await page.getByRole("button", { name: "Checkerboard" }).click();
  await expect(canvas).toHaveCSS("background-image", /gradient/);
  await page.getByRole("slider", { name: "Preview size" }).press("ArrowRight");
  await expect(preview).toHaveCSS("width", "257px");
  await page.getByRole("button", { name: "Hide preview" }).click();
  await expect(preview).toHaveCount(0);
  await page.getByRole("button", { name: "Show preview" }).click();
  await expect(preview).toHaveCSS("width", "257px");
  expect(failures).toEqual([]);
});

test("Preview reproduces the same selection after reload and keeps locked parts on reroll", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  await page.goto("/");
  const seed = page.getByLabel("Identity seed");
  const choice = (name: string) => page.getByRole("combobox", { name, exact: true });
  const preview = page.getByRole("img", { name: "Pixelbot preview" });
  await seed.fill("orbit");
  await expect(choice("Palette")).toHaveValue("peach");
  await expect(choice("Cheeks")).toHaveValue("bars");
  await choice("Eyes").selectOption("arch");
  await choice("Palette").selectOption("ice");
  const lockEyes = page.getByRole("button", { name: "Lock Eyes" });
  await lockEyes.click();
  const before = await appearance(preview);
  await page.reload();
  await expect(seed).toHaveValue("orbit");
  await expect(lockEyes).toHaveAttribute("aria-pressed", "true");
  expect(await appearance(preview)).toEqual(before);
  for (const theme of ["Dark", "Light"]) {
    await page.getByRole("button", { name: theme, exact: true }).click();
    await page.getByRole("slider", { name: "Preview size" }).press("Home");
    await expect(preview).toHaveCSS("width", "16px");
    await expect(choice("Palette")).toHaveValue("ice");
    await expect(choice("Eyes")).toHaveValue("arch");
    expect(await appearance(preview)).toEqual(await appearance(page.getByRole("img", { name: "Pixelbot at 16 px" })));
    await page.getByRole("button", { name: "Reset size" }).click();
  }
  await seed.fill("orbit-2");
  await expect(choice("Eyes")).toHaveValue("arch");
  await expect(choice("Palette")).not.toHaveValue("ice");
  await page.getByRole("button", { name: "Reroll unlocked" }).click();
  await expect(seed).not.toHaveValue("orbit-2");
  await expect(choice("Eyes")).toHaveValue("arch");
  await lockEyes.click();
  await seed.fill("orbit");
  await expect(choice("Eyes")).toHaveValue("spark");
});

test("Inspector explains rejected edits and keeps the last readable preview", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  await page.goto("/");
  const preview = page.getByRole("img", { name: "Pixelbot preview" });
  const mouth = page.getByRole("combobox", { name: "Mouth" });
  const alert = page.getByRole("alert");
  await page.getByRole("combobox", { name: "Cheeks" }).selectOption("bars");
  const before = await appearance(preview);
  await mouth.selectOption("grin");
  await expect(alert).toContainText(/grin.*bars/i);
  await expect(mouth).toHaveValue("smile");
  expect(await appearance(preview)).toEqual(before);
  const light = page.getByLabel("Light color");
  await light.fill("#152f38");
  await expect(alert).toContainText(/contrast.*light.*panel/i);
  await expect(light).toHaveValue("#86efac");
  expect(await appearance(preview)).toEqual(before);
  await light.fill("#ffffff");
  await expect(alert).toHaveCount(0);
  expect(await appearance(preview)).not.toEqual(before);
  await page.getByRole("button", { name: "Lock Palette" }).click();
  await page.getByRole("button", { name: "Reroll unlocked" }).click();
  await expect(light).toHaveValue("#ffffff");
  await expect(page.getByRole("combobox", { name: "Palette" })).toHaveValue("mint");
});
