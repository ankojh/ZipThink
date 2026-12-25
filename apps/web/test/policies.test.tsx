import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";

import { App } from "../src/App";
import { SCHEMA_PATHS, WORDS } from "../src/policies/fields";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const BASE = "/zipthink/v1/policies/build";
type Document = Record<string, any>;

/** A policy service with one policy, storing what it is sent. No merging rules. */
function gateway(options: { needsApproval?: boolean } = {}) {
  const first: Document = { version: 1, mode: "observe" };
  const state = {
    stored: { "sha256:r0": first } as Record<string, Document>,
    active: "sha256:r0",
    calls: [] as string[],
  };
  let count = 0;
  const effective = (document: Document) => [
    { field: "limits.max_spend_usd", value: document.limits?.max_spend_usd ?? "1", layer: "workload" },
    { field: "strategy", value: document.strategy ?? "adaptive", layer: "installation" },
  ];
  vi.stubGlobal("fetch", async (path: string, init: RequestInit = {}) => {
    const url = new URL(path, "http://localhost");
    const method = init.method ?? "GET";
    const body = init.body as string | undefined;
    const reply = (answer: unknown, status = 200) =>
      new Response(JSON.stringify(answer), { status });
    const refuse = (status: number, field: string, reason: string) =>
      reply({ error: { code: "malformed_request", fields: [{ field, reason }] } }, status);
    state.calls.push(`${method} ${url.pathname}`);
    switch (url.pathname) {
      case "/zipthink/v1/session":
        return reply({ project_id: "p", csrf_token: "c", expires_in_seconds: 3600 });
      case "/zipthink/v1/bypass":
        return reply({ enabled: false, revision: 0, reason_code: null, durable: true });
      case "/zipthink/v1/connections":
        return reply({ items: [{ alias: "mock" }] });
      case "/zipthink/v1/policies":
        return reply({
          version: 1,
          installation: effective({}),
          policies: [{ id: "build", active: state.active, problem: null }],
        });
      case BASE:
        return reply({
          version: 1,
          id: "build",
          active: state.active,
          problem: null,
          revisions: Object.keys(state.stored).map((revision) => ({ revision })),
          history: [],
        });
      case `${BASE}/export`:
        return reply(state.stored[url.searchParams.get("revision")!]);
      case `${BASE}/validate`: {
        const document = JSON.parse(body!) as Document;
        if (document.limits?.max_spend_usd === "lots") {
          return refuse(400, "limits.max_spend_usd", "invalid_value");
        }
        return reply({
          revision: "sha256:x",
          needs_approval: options.needsApproval ?? false,
          effective: effective(document),
          document,
        });
      }
      case `${BASE}/revisions`: {
        if (url.searchParams.get("expected_active") !== state.active) {
          return refuse(409, "expected_active", "stale");
        }
        const revision = `sha256:r${++count}`;
        state.stored[revision] = JSON.parse(body!) as Document;
        return reply({ revision });
      }
      case `${BASE}/activate`: {
        const asked = JSON.parse(body!) as { revision: string; expected_active: string };
        if (asked.expected_active !== state.active) return refuse(409, "expected_active", "stale");
        state.active = asked.revision;
        return reply({ active: state.active });
      }
      case "/zipthink/v1/preview":
        return reply({
          selected: { strategy: "direct" },
          primary_reason: "observe_mode",
          candidates: [],
          estimates: [],
        });
      default:
        return reply({}, 404);
    }
  });
  window.history.replaceState(null, "", "/policies/build");
  return state;
}

const button = (name: string | RegExp) => screen.findByRole("button", { name });
const press = async (name: string | RegExp) => {
  const found = (await button(name)) as HTMLButtonElement;
  await waitFor(() => expect(found.disabled).toBe(false));
  fireEvent.click(found);
};
const box = (name: string | RegExp) => screen.findByRole("checkbox", { name });

test("test_h06_1: zero and no connections persist, and a refused import keeps the draft", async () => {
  expect(SCHEMA_PATHS.filter((path) => !(path in WORDS))).toEqual([]);
  const state = gateway();
  render(<App />);

  fireEvent.click(await box("Set Spending cap per run (USD) here"));
  fireEvent.change(screen.getByRole("textbox", { name: "Spending cap per run (USD)" }), {
    target: { value: "0" },
  });
  fireEvent.click(await box("Set Allowed connections here"));
  const mock = (await box("Allowed connections: mock")) as HTMLInputElement;
  if (mock.checked) fireEvent.click(mock);
  await press("Save revision");
  await screen.findByText(/Saved as a revision/);
  await press("Check draft");
  await press("Activate saved revision");
  await screen.findByText("Activated.");
  expect(state.stored[state.active]).toEqual({
    version: 1,
    mode: "observe",
    limits: { max_spend_usd: "0" },
    privacy: { allowed_connections: [] },
  });

  // Reload.
  cleanup();
  render(<App />);
  const cap = (await screen.findByRole("textbox", {
    name: "Spending cap per run (USD)",
  })) as HTMLInputElement;
  expect(cap.value).toBe("0");
  expect(((await box("Set Allowed connections here")) as HTMLInputElement).checked).toBe(true);
  expect(((await box("Allowed connections: mock")) as HTMLInputElement).checked).toBe(false);

  const file = new File([JSON.stringify({ version: 1, limits: { max_spend_usd: "lots" } })], "p.json");
  fireEvent.change(screen.getByLabelText("Import a JSON or YAML file into the draft"), {
    target: { files: [file] },
  });
  await screen.findByRole("alert");
  await waitFor(() => expect(document.activeElement).toBe(cap));
  expect(cap.getAttribute("aria-invalid")).toBe("true");
  expect(cap.value).toBe("0");
});

test("test_h06_2: a stale editor keeps its draft, preview is free, a refusal blocks Activate", async () => {
  const state = gateway();
  // Two editors of the same revision.
  const first = render(<App />);
  const second = render(<App />);
  const one = within(first.container);
  const two = within(second.container);
  const set = async (view: typeof one, value: string) => {
    fireEvent.click(await view.findByRole("checkbox", { name: "Set Strategy here" }));
    fireEvent.change(view.getByRole("combobox", { name: "Strategy" }), { target: { value } });
  };
  const click = async (view: typeof one, name: string | RegExp) => {
    const found = (await view.findByRole("button", { name })) as HTMLButtonElement;
    await waitFor(() => expect(found.disabled).toBe(false));
    fireEvent.click(found);
  };
  await set(one, "input");
  await set(two, "output");
  await click(one, "Save revision");
  await one.findByText(/Saved as a revision/);
  await click(one, "Check draft");
  await click(one, "Activate saved revision");
  await one.findByText("Activated.");

  await click(two, "Save revision");
  await two.findByText("Another revision is now active");
  const mine = () => two.getByRole("combobox", { name: "Strategy" }) as HTMLSelectElement;
  expect(mine().value).toBe("output");
  expect((two.getByRole("button", { name: "Save revision" }) as HTMLButtonElement).disabled).toBe(true);
  expect(Object.keys(state.stored)).toHaveLength(2);
  expect((two.getByRole("radio", { name: "Take theirs: input" }) as HTMLInputElement).checked).toBe(false);
  await click(two, "I reviewed these, continue");
  expect(mine().value).toBe("output");

  await click(two, "Save revision");
  await two.findByText(/Saved as a revision/);
  state.calls.length = 0;
  await click(two, "Preview saved revision");
  await two.findByText(/Would use strategy/);
  // Only the free plan was asked for: no route that reaches a provider.
  expect(state.calls).toEqual(["POST /zipthink/v1/preview"]);

  cleanup();
  gateway({ needsApproval: true });
  render(<App />);
  await press("Check draft");
  const activate = (await button("Activate saved revision")) as HTMLButtonElement;
  await screen.findByText(/needs a promotion approval/);
  expect(activate.disabled).toBe(true);
});
