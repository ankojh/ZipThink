import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";

import { App } from "../src/App";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const SIGNED_OUT_ACCOUNTS = [
  { id: "claude", state: "signed_out", models: [] },
  { id: "codex", state: "signed_out", models: [] },
];

/** A gateway in memory with one good code. */
function gateway({ signedIn = false, remote = false, accounts = SIGNED_OUT_ACCOUNTS } = {}) {
  const state = { signedIn, calls: [] as string[], urlAtFirstCall: "" };
  const reply = (status: number, body?: unknown) =>
    new Response(body === undefined ? null : JSON.stringify(body), { status });
  vi.stubGlobal("fetch", async (path: string, init: RequestInit) => {
    const method = init.method ?? "GET";
    state.calls.push(`${method} ${path}`);
    state.urlAtFirstCall ||= window.location.href;
    if (path === "/zipthink/v1/session" && method === "POST") {
      if (!String(init.body).includes("good-code")) return reply(401);
      state.signedIn = true;
    }
    if (!state.signedIn) return reply(401);
    if (path === "/zipthink/v1/session" && method === "DELETE") {
      state.signedIn = false;
      return reply(204);
    }
    if (path === "/zipthink/v1/session") {
      return reply(200, {
        project_id: "project-one",
        csrf_token: "csrf-token-in-memory",
        expires_in_seconds: 3600,
        ...(remote && { remote_role: "admin" }),
      });
    }
    if (path === "/zipthink/v1/accounts" && method === "GET") {
      return reply(200, { accounts });
    }
    return reply(200, { protocols: [], items: [] });
  });
  return state;
}

const open = (url: string) => window.history.replaceState(null, "", url);

test("a code in the fragment is stripped at once, then signs in to the new home", async () => {
  const server = gateway();
  open("/#code=good-code");
  render(<App />);

  // Removed before the first request leaves and before anything renders.
  expect(window.location.hash).toBe("");
  expect(window.location.href).not.toContain("good-code");
  await screen.findByRole("heading", { level: 1, name: "Connect a model to start" });
  expect(server.urlAtFirstCall).not.toContain("code");
  expect(server.calls).toContain("POST /zipthink/v1/session");
  expect(server.calls).toContain("GET /zipthink/v1/accounts");
  expect(screen.getByRole("button", { name: "Connect Claude" })).toBeTruthy();
  expect(screen.getByRole("button", { name: "Connect Codex" })).toBeTruthy();
  expect(screen.getByRole("link", { name: "Advanced" })).toBeTruthy();
  expect(screen.getByText(/Nothing is saved/)).toBeTruthy();
  expect(screen.queryByRole("button", { name: "Sign out" })).toBeNull();
  expect(screen.queryByRole("navigation", { name: "Main" })).toBeNull();
});

test("a refused code is stripped and the sign-in page says why", async () => {
  gateway();
  open("/#code=bad-code");
  render(<App />);

  expect(window.location.href).not.toContain("bad-code");
  const alert = await screen.findByRole("alert");
  expect(alert.textContent).toContain("That code was not accepted");
  expect(screen.getByLabelText("Sign-in code")).toBeTruthy();
  expect(window.location.hash).toBe("");
});

test("a code is ignored when the browser is already signed in", async () => {
  const server = gateway({ signedIn: true });
  open("/#code=good-code");
  render(<App />);

  expect(window.location.hash).toBe("");
  await screen.findByRole("heading", { level: 1, name: "Connect a model to start" });
  expect(server.calls).toContain("GET /zipthink/v1/session");
  expect(server.calls).not.toContain("POST /zipthink/v1/session");
});

test("hashchange strips a new code and signs in from the signed-out page", async () => {
  const server = gateway();
  open("/#code=bad-code");
  render(<App />);

  await screen.findByRole("alert");
  expect(screen.getByLabelText("Sign-in code")).toBeTruthy();

  window.location.hash = "#code=good-code";
  window.dispatchEvent(new HashChangeEvent("hashchange"));

  expect(window.location.hash).toBe("");
  expect(window.location.href).not.toContain("good-code");
  await screen.findByRole("heading", { level: 1, name: "Connect a model to start" });
  expect(screen.queryByRole("alert")).toBeNull();
  expect(server.calls).toContain("POST /zipthink/v1/session");
});

test("hashchange strips a code and ignores it when already signed in", async () => {
  const server = gateway({ signedIn: true });
  open("/");
  render(<App />);

  await screen.findByRole("heading", { level: 1, name: "Connect a model to start" });
  server.calls.length = 0;

  window.location.hash = "#code=good-code";
  window.dispatchEvent(new HashChangeEvent("hashchange"));

  expect(window.location.hash).toBe("");
  expect(window.location.href).not.toContain("good-code");
  await waitFor(() => expect(server.calls).toEqual(["GET /zipthink/v1/session"]));
  expect(server.calls).not.toContain("POST /zipthink/v1/session");
});

test("/advanced lists the old pages, goes back home, and signs out", async () => {
  const server = gateway({ signedIn: true });
  open("/advanced");
  render(<App />);

  await screen.findByRole("heading", { level: 1, name: "Advanced" });
  const links = [
    ["Setup", "/setup"],
    ["Playground", "/playground"],
    ["Sessions", "/sessions"],
    ["Experiments", "/experiments"],
    ["Review", "/review"],
    ["Policies", "/policies"],
    ["Operations", "/operations"],
    ["Settings", "/settings"],
  ];
  for (const [name, href] of links) {
    const link = screen.getByRole("link", { name: name! });
    expect(link.getAttribute("href")).toBe(href);
    // One line saying what the page is for.
    expect(link.nextElementSibling?.textContent?.length).toBeGreaterThan(10);
  }
  expect(screen.getByRole("link", { name: "Back to ZipThink" }).getAttribute("href")).toBe("/");

  fireEvent.click(screen.getByRole("button", { name: "Sign out" }));
  await screen.findByLabelText("Sign-in code");
  expect(server.calls).toContain("DELETE /zipthink/v1/session");
});

test("an old page keeps the old navigation, with a way back and sign-out", async () => {
  gateway({ signedIn: true });
  open("/setup");
  render(<App />);

  await screen.findByRole("heading", { level: 1, name: "Set up a connection" });
  const nav = screen.getByRole("navigation", { name: "Main" });
  expect(nav.querySelectorAll("a")).toHaveLength(8);
  expect(screen.getByRole("link", { name: "Back to ZipThink" }).getAttribute("href")).toBe("/");
  expect(screen.getByRole("button", { name: "Sign out" })).toBeTruthy();
});

test("remote mode at / keeps the old shell", async () => {
  gateway({ signedIn: true, remote: true });
  open("/");
  render(<App />);

  await screen.findByRole("heading", { level: 1, name: "Set up a connection" });
  expect(screen.getByRole("link", { name: "Access" })).toBeTruthy();
  expect(screen.getByRole("button", { name: "Sign out" })).toBeTruthy();
  expect(screen.queryByRole("button", { name: "Connect Claude" })).toBeNull();
  await waitFor(() => expect(screen.queryByText(/Nothing is saved/)).toBeNull());
});
