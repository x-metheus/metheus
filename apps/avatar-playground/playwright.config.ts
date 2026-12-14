import { existsSync } from "node:fs";
import { defineConfig } from "@playwright/test";

const port = Number(process.env.AVATAR_TEST_PORT ?? 14471);
const baseURL = `http://127.0.0.1:${port}`;

export default defineConfig({
  testDir: "tests",
  use: {
    baseURL,
    launchOptions: {
      executablePath: process.env.CHROMIUM_PATH ?? (existsSync("/usr/bin/chromium") ? "/usr/bin/chromium" : undefined),
    },
  },
  webServer: {
    command: `bun run build && bun run vite preview --host 127.0.0.1 --port ${port} --strictPort`,
    url: baseURL,
  },
});
