import { fileURLToPath } from "node:url";

import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

// The client is built from its source, so a clean checkout needs no extra step.
// Only these two entries resolve: the server client cannot be imported here.
const client = (file: string) => fileURLToPath(new URL(`../../packages/client/src/${file}`, import.meta.url));

export default defineConfig({
  plugins: [react()],
  resolve: {
    alias: [
      { find: /^@zipthink\/client$/, replacement: client("index.ts") },
      { find: /^@zipthink\/client\/browser$/, replacement: client("browser.ts") },
    ],
  },
  server: { fs: { allow: [".", client(""), "../../contracts"] } },
  test: {
    environment: "jsdom",
    // The browser tests in e2e/ belong to Playwright.
    include: ["test/**/*.test.{ts,tsx}"],
  },
});
