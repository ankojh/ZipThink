import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";

import { afterEach, expect, test, vi } from "vitest";

import { createBrowserClient, type ThinkStreamEvent } from "../src/browser.js";

const closing: (() => void)[] = [];

afterEach(() => {
  vi.unstubAllGlobals();
  for (const close of closing.splice(0)) close();
});

async function mock(answer: (req: IncomingMessage, body: string, res: ServerResponse) => void) {
  const server = createServer((req, res) => {
    let body = "";
    req.on("data", (chunk) => (body += chunk));
    req.on("end", () => answer(req, body, res));
  });
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  closing.push(() => (server.closeAllConnections(), server.close()));
  return `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
}

function sameOrigin(origin: string) {
  const real = fetch;
  vi.stubGlobal("fetch", (path: string, init: RequestInit) => real(origin + path, init));
}

test("think streams typed events and rejects truncated streams", async () => {
  let truncated = false;
  let capturedBody = "";
  let capturedCsrf: string | string[] | undefined;

  const origin = await mock((req, body, res) => {
    capturedBody = body;
    capturedCsrf = req.headers["x-zipthink-csrf"];
    res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-store" });
    const frames = [
      'event: step_started\ndata: {"step":"shorten","account":"claude","model":"haiku","instructions":"inst","input":"hi"}\n\n',
      'event: delta\ndata: {"step":"shorten","text":"h"}\n\n',
      'event: step_done\ndata: {"step":"shorten","text":"h","model":"claude-haiku","usage":{"input_tokens":10,"cached_input_tokens":2,"output_tokens":3},"ms":12,"note":null}\n\n',
    ];
    if (!truncated) {
      frames.push('event: done\ndata: {}\n\n');
    }
    res.end(frames.join(""));
  });

  sameOrigin(origin);
  const client = createBrowserClient();
  client.setCsrf("csrf-think");

  const req = {
    prompt: "hello",
    cheap: { account: "claude" as const, model: "haiku" },
    smart: { account: "codex" as const, model: "gpt-6.3-astra" },
  };

  const events: ThinkStreamEvent[] = [];
  for await (const ev of client.think(req)) events.push(ev);

  expect(capturedCsrf).toBe("csrf-think");
  expect(JSON.parse(capturedBody)).toEqual(req);
  expect(events.map((e) => e.event)).toEqual(["step_started", "delta", "step_done", "done"]);
  if (events[2]?.event === "step_done") {
    expect(events[2].data.usage?.input_tokens).toBe(10);
    expect(events[2].data.note).toBeNull();
  }

  truncated = true;
  const collect = async () => {
    for await (const _ of client.think(req)) {
      // drain
    }
  };
  await expect(collect()).rejects.toMatchObject({ kind: "truncated" });
});
