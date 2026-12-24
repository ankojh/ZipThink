import { execFileSync } from "node:child_process";
import { mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

import { render, screen } from "@testing-library/react";
import { expect, test } from "vitest";

import { App } from "../src/App";

test("test_a01_2: one heading, and no server key in the bundle", () => {
  render(<App />);
  const headings = screen.getAllByRole("heading", { level: 1 });
  expect(headings.map((heading) => heading.textContent)).toEqual(["ZipThink"]);

  const key = "sk-ant-synthetic-a01-2-must-not-ship";
  const out = mkdtempSync(join(tmpdir(), "zipthink-web-"));
  try {
    execFileSync("npm", ["run", "build", "--", "--outDir", out, "--emptyOutDir"], {
      env: { ...process.env, NODE_ENV: "production", ANTHROPIC_API_KEY: key },
      stdio: "pipe",
    });
    const files = readdirSync(out, { recursive: true, withFileTypes: true })
      .filter((entry) => entry.isFile())
      .map((entry) => join(entry.parentPath, entry.name));
    expect(files.some((file) => file.endsWith(".js"))).toBe(true);
    expect(files.filter((file) => readFileSync(file).includes(key))).toEqual([]);
  } finally {
    rmSync(out, { recursive: true, force: true });
  }
}, 60_000);
