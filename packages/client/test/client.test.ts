import { execFileSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { inspect } from "node:util";

import { afterEach, expect, test, vi } from "vitest";

import { createBrowserClient } from "../src/browser.js";
import { decodeSse, endsAnswer, readHandoff, ZipThinkError } from "../src/index.js";
import { createServerClient } from "../src/server.js";

const PACKAGE = resolve(import.meta.dirname, "..");
const ROOT = resolve(PACKAGE, "../..");
const KEY = "zt-unit-project-key-000000000000";

interface Seen {
  method: string;
  url: string;
  headers: IncomingMessage["headers"];
  body: string;
  /** Set when the client hung up before the answer ended. */
  dropped: boolean;
}

const closing: (() => void)[] = [];

afterEach(() => {
  vi.unstubAllGlobals();
  for (const close of closing.splice(0)) close();
});

/** A gateway that records what it was sent. */
async function mock(answer: (seen: Seen, response: ServerResponse) => void) {
  const requests: Seen[] = [];
  const server = createServer((request, response) => {
    let body = "";
    request.on("data", (chunk) => (body += chunk));
    request.on("end", () => {
      const { method = "", url = "", headers } = request;
      const seen: Seen = { method, url, headers, body, dropped: false };
      requests.push(seen);
      response.on("close", () => (seen.dropped = !response.writableFinished));
      answer(seen, response);
    });
  });
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  closing.push(() => (server.closeAllConnections(), server.close()));
  const origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  return { origin, requests };
}

/** The browser client uses paths of its own origin; here they go to the mock. */
function sameOrigin(origin: string) {
  const real = fetch;
  vi.stubGlobal("fetch", (path: string, init: RequestInit) => real(origin + path, init));
}

function json(response: ServerResponse, status: number, body: unknown, headers = {}) {
  response.writeHead(status, { "content-type": "application/json", ...headers });
  response.end(JSON.stringify(body));
}

const refusal = (code: string, trace: string, fields?: unknown) => ({
  error: { origin: "gateway", code, stage: "policy", retryable: false, retry: "never", delivery: "not_sent", trace_id: trace, fields },
});

test("test_i04_1: generation is stable, a changed required field fails, unknown fields stay", async () => {
  const directory = mkdtempSync(join(tmpdir(), "zipthink-client-"));
  closing.push(() => rmSync(directory, { recursive: true, force: true }));
  // A disposable copy of the package, the contracts and the examples.
  const copy = join(directory, "packages/client");
  mkdirSync(copy, { recursive: true });
  for (const name of ["scripts", "src", "package.json", "tsconfig.json"]) {
    cpSync(join(PACKAGE, name), join(copy, name), { recursive: true });
  }
  symlinkSync(join(PACKAGE, "node_modules"), join(copy, "node_modules"));
  cpSync(join(ROOT, "contracts"), join(directory, "contracts"), { recursive: true });
  cpSync(join(ROOT, "examples/typescript"), join(copy, "examples"), { recursive: true });
  writeFileSync(
    join(copy, "tsconfig.consumer.json"),
    JSON.stringify({
      extends: "./tsconfig.json",
      compilerOptions: {
        noEmit: true,
        rootDir: ".",
        paths: {
          "@zipthink/client": ["./src/index.ts"],
          "@zipthink/client/browser": ["./src/browser.ts"],
          "@zipthink/client/server": ["./src/server.ts"],
        },
      },
      include: ["src", "examples"],
    }),
  );
  const node = (...args: string[]) => execFileSync(process.execPath, args, { cwd: copy, stdio: "pipe" });
  const generated = () => readFileSync(join(copy, "src/generated/control.ts"), "utf8");
  const compile = () => node("node_modules/typescript/bin/tsc", "-p", "tsconfig.consumer.json");

  node("scripts/generate.mjs");
  const first = generated();
  node("scripts/generate.mjs");
  expect(generated()).toBe(first);
  expect(readFileSync(join(PACKAGE, "src/generated/control.ts"), "utf8")).toBe(first);
  node("scripts/generate.mjs", "--check");
  compile();

  const contract = join(directory, "contracts/openapi/control.v1.json");
  const changed = JSON.parse(readFileSync(contract, "utf8"));
  changed.components.schemas.Session.properties.csrf_token = { type: "integer" };
  writeFileSync(contract, JSON.stringify(changed));
  expect(() => node("scripts/generate.mjs", "--check")).toThrow();
  node("scripts/generate.mjs");
  expect(compile).toThrow();

  // Fields that this version does not know are handed on, and native bytes are untouched.
  const native = '{"object":"response",  "added_later":{"a":1}}';
  const gateway = await mock((seen, response) => {
    if (seen.url === "/v1/responses") {
      response.writeHead(200, { "content-type": "application/json", "x-zipthink-trace-id": "trc_1" });
      response.end(native);
    } else json(response, 200, { items: [], added_later: true });
  });
  const server = createServerClient({ baseUrl: gateway.origin, projectKey: KEY });
  const sent = '{"model":"m",  "unknown_to_us":1}';
  const answer = await server.run({ path: "/v1/responses", body: sent });
  expect([answer.traceId, await answer.response.text()]).toEqual(["trc_1", native]);
  expect(gateway.requests[0]!.body).toBe(sent);
  sameOrigin(gateway.origin);
  expect(await createBrowserClient().listConnections()).toHaveProperty("added_later", true);

  const handoff = JSON.parse(readFileSync(join(ROOT, "contracts/v1/examples/handoff.json"), "utf8"));
  expect(readHandoff({ ...handoff, version: "1.3", added_later: 1 })).toHaveProperty("added_later", 1);
  expect(() => readHandoff({ ...handoff, version: "2" })).toThrow("unsupported_version");
}, 60_000);

test("test_i04_2: typed failures, split text, truncation, cancellation, one send, no key outside", async () => {
  const answerStart = 'event: response.output_text.delta\r\ndata: {"type":"response.output_text.delta",\r\ndata: "delta":"héllo 🙂"}\r\n\r\n';
  const stop = 'data: {"type":"response.completed"}\n\n';
  let cut = false;
  const gateway = await mock((seen, response) => {
    const trace = { "x-zipthink-trace-id": "trc_9" };
    const status = Number(/status=(\d+)/.exec(seen.body)?.[1]);
    if (status === 401) return json(response, 401, refusal("unauthenticated", "trc_9"), trace);
    if (status === 409) {
      return json(response, 409, refusal("conflict", "trc_9", [{ field: "version", reason: "stale" }]), trace);
    }
    if (status === 429) return json(response, 429, refusal("capacity", "trc_9"), { ...trace, "retry-after": "7" });
    if (status === 529) return json(response, 529, { type: "error", error: { message: "secret text" } }, trace);
    if (seen.url === "/zipthink/v1/compare") return json(response, 202, { job_id: "job_1" });
    response.writeHead(200, { "content-type": "text/event-stream", ...trace });
    if (seen.body.includes("hang")) return void response.write(answerStart);
    // Every byte apart, so that each character and line ending is split.
    const bytes = Buffer.from(answerStart + (cut ? "data: {" : stop));
    let at = 0;
    const next = () => (at < bytes.length ? response.write(bytes.subarray(at, ++at), () => setImmediate(next)) : response.end());
    next();
  });
  const server = createServerClient({ baseUrl: gateway.origin, projectKey: KEY });
  const run = (body: string, signal?: AbortSignal) => server.run({ path: "/v1/responses", body }, { signal });
  const failure = (promise: Promise<unknown>) => promise.then(() => undefined, (error: unknown) => error as ZipThinkError);

  for (const [status, kind, more] of [
    [401, "unauthenticated", { code: "unauthenticated" }],
    [409, "conflict", { field: "version", reason: "stale" }],
    [429, "rate_limited", { code: "capacity", retryAfter: 7 }],
  ] as const) {
    const before = gateway.requests.length;
    const error = await failure(run(`status=${status}`));
    expect(error).toMatchObject({ kind, status, traceId: "trc_9", delivery: "not_sent", ...more });
    expect(gateway.requests.length).toBe(before + 1);
    expect(inspect(error) + JSON.stringify(error)).not.toContain(KEY);
  }
  // A provider's error is its response, not ours.
  const provider = await run("status=529");
  expect(provider.response.status).toBe(529);
  expect(await provider.response.text()).toContain("secret text");

  const read = async (body: ReadableStream<Uint8Array>) => {
    const events = [];
    for await (const event of decodeSse(body, { isTerminal: endsAnswer })) events.push(event);
    return events;
  };
  const whole = await read((await run("stream")).response.body!);
  expect(JSON.parse(whole[0]!.data).delta).toBe("héllo 🙂");
  expect(whole.map((event) => event.event)).toEqual(["response.output_text.delta", "message"]);
  cut = true;
  await expect(read((await run("stream")).response.body!)).rejects.toMatchObject({ kind: "truncated" });

  // Cancelling ends the request upstream, once.
  const stopping = new AbortController();
  const hung = await run("hang", stopping.signal);
  const reading = failure(read(hung.response.body!));
  stopping.abort();
  expect(await reading).toMatchObject({ name: "AbortError" });
  await vi.waitFor(() => expect(gateway.requests.filter((seen) => seen.dropped)).toHaveLength(1));
  const sends = gateway.requests.length;
  await expect(run("never", stopping.signal)).rejects.toMatchObject({ name: "AbortError" });
  expect(gateway.requests.length).toBe(sends);

  // The same job sent again carries the key that the caller gave, and no other.
  sameOrigin(gateway.origin);
  const browser = createBrowserClient();
  browser.setCsrf("csrf-1");
  const job = { suite_digest: "sha256:aa", variants: ["direct"], repeats: 1, mode: "offline" as const };
  await browser.createComparison(job, { idempotencyKey: "key-1" });
  await browser.createComparison(job, { idempotencyKey: "key-1" });
  const jobs = gateway.requests.slice(sends);
  expect(jobs.map((seen) => seen.headers["idempotency-key"])).toEqual(["key-1", "key-1"]);
  expect(jobs.map((seen) => [seen.headers["x-zipthink-csrf"], seen.headers["x-api-key"]])).toEqual([
    ["csrf-1", undefined],
    ["csrf-1", undefined],
  ]);
  vi.unstubAllGlobals();

  // Only the server entry knows about a key, and it does not show or leave its place.
  expect(inspect(server, { depth: 5, showHidden: true }) + JSON.stringify(server) + String(server)).not.toContain(KEY);
  for (const entry of ["index.ts", "browser.ts", "local.ts", "http.ts"]) {
    expect(readFileSync(join(PACKAGE, "src", entry), "utf8")).not.toMatch(/x-api-key|projectKey|server\.js/);
  }
  expect(() => createServerClient({ baseUrl: "http://gateway.example", projectKey: KEY })).toThrow("https");
  vi.stubGlobal("window", {});
  vi.stubGlobal("document", {});
  expect(() => createServerClient({ baseUrl: gateway.origin, projectKey: KEY })).toThrow("browser");
});
