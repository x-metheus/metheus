import { expect, test } from "@playwright/test";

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
