import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

export default defineConfig({
  plugins: [react()],
  test: {
    environment: "jsdom",
    // The browser tests in e2e/ belong to Playwright.
    include: ["test/**/*.test.{ts,tsx}"],
  },
});
