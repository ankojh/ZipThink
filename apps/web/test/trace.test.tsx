import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";

import { App } from "../src/App";
import type { SourceRange, Trace } from "../src/traces/types";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const WARNING = "warning: cache entry ignored";
const ERROR = "error: API_BASE_URL is not set";
const MARKUP = '<img src="x" onerror="window.__ran=1">';
// Characters of two, three and four bytes stand before every marked place.
const TEXT = `étape 一 🚀 ${MARKUP}\n${WARNING}\n${WARNING}\n${ERROR}\n`;

const bytes = (text: string) => new TextEncoder().encode(text).length;

/** The range of one copy of `part`, as the server counts it. */
function range(source: string, part: string, from = 0) {
  const start = bytes(TEXT.slice(0, TEXT.indexOf(part, from)));
  return { source, start, end: start + bytes(part) };
}

const RANGES = [
  range("c1.s1", WARNING, TEXT.indexOf(WARNING) + 1),
  range("c1.s2", WARNING),
  range("c1.s3", ERROR),
];
const ROLES: SourceRange["role"][] = ["replaced", "kept", "evidence"];

const TRACE: Trace = {
  trace_id: "trc_ci",
  run_id: "run_ci",
  task_id: "task_ci",
  session_id: null,
  caller_outcome: null,
  evaluator_result: null,
  endpoint: "v1.messages",
  created_at_unix_ms: 0,
  route: null,
  transport: { delivery: "completed", reason_code: "completed_transport" },
  success: "unknown",
  timing: { first_content_ms: null, total_ms: 40 },
  attempt_count: 0,
  cost: {
    known_nanousd: null,
    estimated_nanousd: null,
    unresolved_attempts: 0,
    unresolved_bound_nanousd: null,
    pending_attempts: 0,
    ledger_conflicts: 0,
  },
  capture: { request: "captured", sent: "captured", decision: "not_captured", response: "expired" },
  changes: {
    sent: "reduced",
    reason: "input_reduced",
    notes: [],
    token_method: "bytes",
    original_size: 200,
    sent_size: 150,
    changes: [
      {
        id: "c1",
        operation: "repeat",
        restored: false,
        sources: RANGES.map((item, at) => ({
          id: item.source,
          role: ROLES[at]!,
          block: "messages.2.p0",
          start: item.start,
          end: item.end,
        })),
      },
    ],
    decision: "not_made",
    answer: "provider_reply",
    rejection: null,
    attempt_id: null,
  },
  attempts: [],
  timeline: [],
};

test("test_h04_2: both sources and the error line are marked, and markup stays text", async () => {
  const asked: string[] = [];
  vi.stubGlobal("fetch", async (path: string) => {
    const reply = (body: unknown) => new Response(JSON.stringify(body));
    if (path === "/zipthink/v1/session") {
      return reply({ project_id: "p", csrf_token: "c", expires_in_seconds: 3600 });
    }
    // Status that the page reads for itself, and never content.
    if (path === "/zipthink/v1/bypass") return reply({ enabled: false, revision: 0 });
    if (path === "/zipthink/v1/privacy") return reply({ can_delete: true });
    asked.push(path);
    if (path === "/zipthink/v1/traces/trc_ci") return reply(TRACE);
    return reply({
      version: "1-9",
      text: TEXT,
      ranges: RANGES,
      unlocated: [],
      next_cursor: null,
      expires_at_unix_ms: Date.now() + 60_000,
    });
  });
  window.history.replaceState(null, "", "/traces/trc_ci");
  render(<App />);

  const edit = await screen.findByRole("button", { name: /Repeated text replaced/ });
  // A native button, so the keyboard selects it.
  edit.focus();
  expect(document.activeElement).toBe(edit);
  fireEvent.click(edit);
  expect(edit.getAttribute("aria-pressed")).toBe("true");
  // Nothing is read before it is asked for.
  expect(asked).toEqual(["/zipthink/v1/traces/trc_ci"]);

  const original = within(screen.getByRole("region", { name: "Original request" }));
  fireEvent.click(original.getByRole("button", { name: "Show content" }));
  const raw = await original.findByRole("group");
  const found = [...raw.querySelectorAll("mark")];
  expect(found.map((mark) => [mark.dataset.source, mark.textContent])).toEqual([
    ["c1.s2", WARNING],
    ["c1.s1", WARNING],
    ["c1.s3", ERROR],
  ]);
  expect(found[1]!.previousSibling!.textContent).toBe("\n");
  expect(raw.textContent).toBe(TEXT);
  expect(document.querySelector("img")).toBeNull();
  expect(window.location.href).not.toContain("content");
});
