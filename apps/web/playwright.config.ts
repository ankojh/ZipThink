import { defineConfig, devices } from "@playwright/test";

export default defineConfig({
  testDir: "e2e",
  globalSetup: "./e2e/build.ts",
  forbidOnly: !!process.env.CI,
  workers: 1,
  reporter: "list",
  timeout: 60_000,
  use: { ...devices["Desktop Chrome"] },
});
