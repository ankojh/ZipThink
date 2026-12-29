import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";

import { App } from "../src/App";
import { isSectionRoot, navigate, shouldLandOnHome } from "../src/app/router";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

/** A gateway in memory: one good code, one session, one project at a time. */
function gateway({
  signedIn = false,
  remote = false,
}: { signedIn?: boolean; remote?: boolean } = {}) {
  const state = { project: "project-one", signedIn, writes: [] as string[] };
  const reply = (status: number, body?: unknown) =>
    new Response(body === undefined ? null : JSON.stringify(body), { status });
  const session = () =>
    reply(200, {
      project_id: state.project,
      csrf_token: "csrf-token-in-memory",
      expires_in_seconds: 3600,
      ...(remote && { remote_role: "admin" }),
    });
  vi.stubGlobal("fetch", async (path: string, init: RequestInit = {}) => {
    const method = init.method ?? "GET";
    if (method !== "GET") {
      const headers = init.headers as Record<string, string>;
      state.writes.push(`${method} ${headers["x-zipthink-csrf"] ?? "-"}`);
    }
    if (path === "/zipthink/v1/session" && method === "POST") {
      if (!String(init.body).includes("good-code")) return reply(401);
      state.signedIn = true;
      return session();
    }
    if (!state.signedIn) return reply(401);
    if (path === "/zipthink/v1/session" && method === "DELETE") {
      state.signedIn = false;
      return reply(204);
    }
    if (path === "/zipthink/v1/session") return session();
    if (path === "/zipthink/v1/accounts") {
      return reply(200, {
        accounts: [
          { id: "claude", state: "signed_out", models: [] },
          { id: "codex", state: "signed_out", models: [] },
        ],
      });
    }
    if (path === "/zipthink/v1/connections") {
      const alias = `alias-of-${state.project}`;
      return reply(200, { items: [{ alias, auth_kind: "none", status: "ready" }] });
    }
    if (path === "/zipthink/v1/playground") {
      return reply(200, {
        max_tokens: 1024,
        targets: [{ id: "example", connection: "example", reason: null, models: ["built-in"] }],
      });
    }
    if (path.startsWith("/zipthink/v1/traces/")) {
      return reply(404, {});
    }
    return reply(200, { protocols: [], items: [] });
  });
  return state;
}

async function submit(code: string) {
  const input = await screen.findByLabelText<HTMLInputElement>("Sign-in code");
  fireEvent.change(input, { target: { value: code } });
  fireEvent.submit(input.closest("form")!);
  return input;
}

test("test_h01_2: a refused code keeps focus, sign-out erases the project", async () => {
  const server = gateway();
  window.history.replaceState(null, "", "/setup");
  render(<App />);

  const input = await submit("expired-code");
  await screen.findByRole("alert");
  await waitFor(() => expect(document.activeElement).toBe(input));
  expect(input.value).toBe("");
  expect(input.getAttribute("aria-invalid")).toBe("true");

  await submit("good-code");
  await screen.findByRole("heading", { level: 1, name: "Connect a model to start" });
  expect(window.location.pathname).toBe("/");

  act(() => navigate("/setup"));
  const heading = await screen.findByRole("heading", { level: 1, name: "Set up a connection" });
  await waitFor(() => expect(document.activeElement).toBe(heading));
  await screen.findByText("alias-of-project-one");

  // A project change, seen when the tab is shown again, drops what was cached.
  server.project = "project-two";
  act(() => void document.dispatchEvent(new Event("visibilitychange")));
  await screen.findByText("alias-of-project-two");
  expect(screen.queryByText("alias-of-project-one")).toBeNull();

  fireEvent.click(screen.getByRole("button", { name: "Sign out" }));
  await screen.findByLabelText("Sign-in code");
  expect(server.writes.at(-1)).toBe("DELETE csrf-token-in-memory");
  act(() => {
    window.history.pushState(null, "", "/sessions");
    window.history.back();
    window.dispatchEvent(new PopStateEvent("popstate"));
  });
  expect(document.body.textContent).not.toMatch(/project-two|alias-of/);
  expect([localStorage.length, sessionStorage.length, document.cookie]).toEqual([0, 0, ""]);
  expect(window.location.href).not.toContain("code");
});

test("shouldLandOnHome matches local section roots only", () => {
  for (const path of [
    "/playground",
    "/playground/",
    "/setup",
    "/sessions",
    "/experiments",
    "/policies",
    "/operations",
    "/settings",
    "/advanced",
  ]) {
    expect(isSectionRoot(path), path).toBe(true);
    expect(shouldLandOnHome(path, {}, "http:"), path).toBe(true);
    expect(shouldLandOnHome(path, {}, "https:"), path).toBe(false);
    expect(shouldLandOnHome(path, { remote_role: "admin" }, "http:"), path).toBe(false);
  }
  for (const path of [
    "/",
    "/traces/trc_1",
    "/experiments/job_1",
    "/experiments/new",
    "/policies/default",
    "/policies/default/revisions",
    "/review",
    "/settings/privacy",
  ]) {
    expect(isSectionRoot(path), path).toBe(false);
    expect(shouldLandOnHome(path, {}, "http:"), path).toBe(false);
  }
});

test("local form sign-in from a section root replaces history with /", async () => {
  gateway();
  window.history.pushState(null, "", "/sentinel");
  window.history.pushState(null, "", "/playground");
  const lengthBefore = window.history.length;
  render(<App />);

  await submit("good-code");
  await screen.findByRole("heading", { level: 1, name: "Connect a model to start" });
  expect(window.location.pathname).toBe("/");
  expect(window.history.length).toBe(lengthBefore);
});

test("local #code= sign-in from a section root replaces history with /", async () => {
  gateway();
  window.history.replaceState({ keep: "yes" }, "", "/setup#code=good-code");
  render(<App />);

  await screen.findByRole("heading", { level: 1, name: "Connect a model to start" });
  expect(window.location.pathname).toBe("/");
  expect(window.location.hash).toBe("");
  expect(window.history.state).toEqual({ keep: "yes" });
});

test("local sign-in from a single-item address stays there", async () => {
  gateway();
  window.history.replaceState(null, "", "/traces/trc_abc");
  render(<App />);

  await submit("good-code");
  await screen.findByRole("heading", { level: 1, name: "Trace" });
  expect(window.location.pathname).toBe("/traces/trc_abc");
});

test("valid cookie reload on a section root stays there", async () => {
  gateway({ signedIn: true });
  window.history.replaceState(null, "", "/setup");
  render(<App />);

  await screen.findByRole("heading", { level: 1, name: "Set up a connection" });
  expect(window.location.pathname).toBe("/setup");
});

test("remote sign-in on a section root stays there", async () => {
  gateway({ remote: true });
  window.history.replaceState(null, "", "/playground");
  render(<App />);

  await submit("good-code");
  await screen.findByRole("heading", { level: 1, name: "Playground" });
  expect(window.location.pathname).toBe("/playground");
});
