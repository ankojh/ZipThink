import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

import { SessionProvider, useSession } from "../src/app/SessionProvider";
import {
  RELOAD_STATE_KEY,
  UPDATE_CHECK_INTERVAL_MS,
  UpdatePill,
  checkForNewBuild,
  extractModuleScriptSrc,
  resetReloadGuardForTest,
} from "../src/app/UpdatePill";

const OLD_SCRIPT = "/assets/index-old.js";
const NEW_SCRIPT = "/assets/index-new.js";
const NEXT_SCRIPT = "/assets/index-next.js";

function setRunningScript(src: string | null) {
  document.head.querySelectorAll('script[type="module"]').forEach((el) => el.remove());
  if (src) {
    const script = document.createElement("script");
    script.type = "module";
    script.src = src;
    document.head.appendChild(script);
  }
}

function htmlWith(src: string) {
  return `<!doctype html><html><head><script type="module" crossorigin src="${src}"></script></head><body></body></html>`;
}

function mockVisibility(value: DocumentVisibilityState) {
  Object.defineProperty(document, "visibilityState", {
    configurable: true,
    get: () => value,
  });
}

beforeEach(() => {
  resetReloadGuardForTest();
  window.history.replaceState(null, "", "/");
  setRunningScript(OLD_SCRIPT);
  mockVisibility("visible");
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  document.head.querySelectorAll('script[type="module"]').forEach((el) => el.remove());
});

test("extractModuleScriptSrc reads module script src regardless of attribute order", () => {
  expect(extractModuleScriptSrc(htmlWith(NEW_SCRIPT))).toBe(NEW_SCRIPT);
  expect(
    extractModuleScriptSrc('<script src="/assets/alt.js" type="module"></script>'),
  ).toBe("/assets/alt.js");
  expect(extractModuleScriptSrc("<html><body>no module script</body></html>")).toBeNull();
});

test("checkForNewBuild fetches / with no-store and ignores every failure silently", async () => {
  const fetchMock = vi.fn<typeof fetch>();
  vi.stubGlobal("fetch", fetchMock);

  fetchMock.mockResolvedValueOnce(new Response(htmlWith(OLD_SCRIPT), { status: 200 }));
  expect(await checkForNewBuild(OLD_SCRIPT)).toBeNull();
  expect(fetchMock).toHaveBeenCalledWith("/", { cache: "no-store" });

  fetchMock.mockResolvedValueOnce(new Response(htmlWith(NEW_SCRIPT), { status: 200 }));
  expect(await checkForNewBuild(OLD_SCRIPT)).toBe(NEW_SCRIPT);

  fetchMock.mockRejectedValueOnce(new TypeError("offline"));
  expect(await checkForNewBuild(OLD_SCRIPT)).toBeNull();

  fetchMock.mockResolvedValueOnce(new Response("boom", { status: 500 }));
  expect(await checkForNewBuild(OLD_SCRIPT)).toBeNull();

  fetchMock.mockResolvedValueOnce(new Response("<html></html>", { status: 200 }));
  expect(await checkForNewBuild(OLD_SCRIPT)).toBeNull();
});

test("on sign-in screen, reloads once per build using memory and history.state without storage", async () => {
  const reload = vi.fn();
  const rootFetches: RequestInit[] = [];
  let served = NEW_SCRIPT;

  vi.stubGlobal("fetch", async (path: string, init: RequestInit = {}) => {
    if (path === "/") {
      rootFetches.push(init);
      return new Response(htmlWith(served), { status: 200 });
    }
    return new Response("{}", { status: 401 });
  });

  render(
    <SessionProvider>
      <UpdatePill reload={reload} />
    </SessionProvider>,
  );

  await waitFor(() => expect(reload).toHaveBeenCalledTimes(0));
  act(() => void document.dispatchEvent(new Event("visibilitychange")));
  await waitFor(() => expect(reload).toHaveBeenCalledTimes(1));
  expect(rootFetches[0]?.cache).toBe("no-store");
  expect((window.history.state as Record<string, unknown>)[RELOAD_STATE_KEY]).toBe(NEW_SCRIPT);
  expect([localStorage.length, sessionStorage.length]).toEqual([0, 0]);

  // Same build again: memory guard prevents a loop.
  act(() => void document.dispatchEvent(new Event("visibilitychange")));
  await waitFor(() => expect(rootFetches.length).toBe(2));
  expect(reload).toHaveBeenCalledTimes(1);
  // Falls back to the manual reload button so the user is never stuck.
  expect(screen.getByRole("button", { name: "New version ready. Reload" })).toBeTruthy();

  // Simulates a real browser reload where memory resets but history.state survives.
  resetReloadGuardForTest();
  act(() => void document.dispatchEvent(new Event("visibilitychange")));
  await waitFor(() => expect(rootFetches.length).toBe(3));
  expect(reload).toHaveBeenCalledTimes(1);

  // A newer build address reloads once again.
  served = NEXT_SCRIPT;
  act(() => void document.dispatchEvent(new Event("visibilitychange")));
  await waitFor(() => expect(reload).toHaveBeenCalledTimes(2));
  expect((window.history.state as Record<string, unknown>)[RELOAD_STATE_KEY]).toBe(NEXT_SCRIPT);
});

test("while signed in, never auto-reloads and shows update-pill button", async () => {
  const reload = vi.fn();
  const rootFetches: number[] = [];

  vi.stubGlobal("fetch", async (path: string, init: RequestInit = {}) => {
    if (path === "/") {
      rootFetches.push(init.cache === "no-store" ? 1 : 0);
      return new Response(htmlWith(NEW_SCRIPT), { status: 200 });
    }
    if (path === "/zipthink/v1/session") {
      return new Response(
        JSON.stringify({
          project_id: "p",
          csrf_token: "c",
          expires_in_seconds: 3600,
        }),
        { status: 200 },
      );
    }
    return new Response("{}", { status: 200 });
  });

  render(
    <SessionProvider>
      <UpdatePill reload={reload} />
    </SessionProvider>,
  );

  // Wait for initial session check to finish before triggering visibility.
  await act(async () => {
    await Promise.resolve();
  });

  act(() => void document.dispatchEvent(new Event("visibilitychange")));
  const pill = await screen.findByRole("button", { name: "New version ready. Reload" });
  expect(pill.className).toBe("update-pill");
  expect(reload).not.toHaveBeenCalled();

  fireEvent.click(pill);
  expect(reload).toHaveBeenCalledTimes(1);
});

test("checks once a minute while visible, skips when hidden, and checks when session ends", async () => {
  vi.useFakeTimers();
  const reload = vi.fn();
  let signedIn = true;
  let rootChecks = 0;

  vi.stubGlobal("fetch", async (path: string) => {
    if (path === "/") {
      rootChecks += 1;
      return new Response(htmlWith(NEW_SCRIPT), { status: 200 });
    }
    if (path === "/zipthink/v1/session") {
      return signedIn
        ? new Response(
            JSON.stringify({
              project_id: "p",
              csrf_token: "c",
              expires_in_seconds: 150,
            }),
            { status: 200 },
          )
        : new Response("{}", { status: 401 });
    }
    return new Response("{}", { status: 200 });
  });

  function Phase() {
    return <span data-testid="phase">{useSession().state.phase}</span>;
  }

  render(
    <SessionProvider>
      <Phase />
      <UpdatePill reload={reload} />
    </SessionProvider>,
  );

  for (let i = 0; i < 20 && screen.getByTestId("phase").textContent !== "signed_in"; i += 1) {
    await act(async () => {
      await Promise.resolve();
    });
  }
  expect(screen.getByTestId("phase").textContent).toBe("signed_in");
  expect(rootChecks).toBe(0);

  // Hidden tab: interval does not fetch.
  mockVisibility("hidden");
  await act(async () => {
    await vi.advanceTimersByTimeAsync(UPDATE_CHECK_INTERVAL_MS);
  });
  expect(rootChecks).toBe(0);

  // Visible tab: interval fetches once per minute and does not reload while signed in.
  mockVisibility("visible");
  await act(async () => {
    await vi.advanceTimersByTimeAsync(UPDATE_CHECK_INTERVAL_MS);
  });
  expect(rootChecks).toBe(1);
  expect(reload).not.toHaveBeenCalled();

  // Session ends (expires at 150s): checks again and now reloads on signed_out.
  signedIn = false;
  await act(async () => {
    await vi.advanceTimersByTimeAsync(30_000);
  });
  expect(screen.getByTestId("phase").textContent).toBe("signed_out");
  expect(rootChecks).toBe(2);
  expect(reload).toHaveBeenCalledTimes(1);
});
