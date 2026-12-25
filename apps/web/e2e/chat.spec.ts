// The official OpenAI client, pointed at the real gateway: what it observes is
// what it observes when it calls the mock origin directly.

import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { resolve } from "node:path";

import { expect, test } from "@playwright/test";
import OpenAI from "openai";

import { PROJECT_KEY, startGateway } from "./gateway";

const fixtures = resolve(import.meta.dirname, "../../../fixtures/openai/chat");
const fixture = (name: string) => readFileSync(`${fixtures}/${name}`, "utf8");
const messages = [{ role: "user" as const, content: "Weather in two cities?" }];
const request = { model: "mock-small", n: 2, max_completion_tokens: 64, messages };

/** What one client observes of a whole and of a streamed answer. */
async function observe(baseURL: string) {
  const client = new OpenAI({ baseURL, apiKey: PROJECT_KEY, maxRetries: 0 });
  const whole = await client.chat.completions.create(request);
  const chunks = [];
  for await (const chunk of await client.chat.completions.create({ ...request, stream: true })) {
    chunks.push(chunk);
  }
  return { whole: { ...whole, _request_id: undefined }, chunks };
}

test("the pinned OpenAI client sees the provider's answer through the gateway", async () => {
  const provider = createServer((incoming, response) => {
    let body = "";
    incoming.on("data", (chunk) => (body += chunk));
    incoming.on("end", () => {
      const stream = (JSON.parse(body) as { stream?: boolean }).stream === true;
      const type = stream ? "text/event-stream" : "application/json";
      response.writeHead(200, { "content-type": type });
      response.end(fixture(stream ? "tools.sse" : "response.json"));
    });
  });
  await new Promise<void>((done) => provider.listen(0, "127.0.0.1", done));
  const origin = `http://127.0.0.1:${(provider.address() as AddressInfo).port}`;
  const configured = (config: string) =>
    config
      .replace("provider: mock\n", `provider: mock\n    base_url: ${origin}\n`)
      .replace('project_limit_usd: "0.00"', 'project_limit_usd: "1.00"')
      .replace('max_spend_usd: "0.00"', 'max_spend_usd: "1.00"');
  const unconfigured = await startGateway(configured);
  const gateway = await startGateway((config) => `${configured(config)}\nopenai: mock\n`);
  try {
    await expect(observe(`${unconfigured.origin}/v1`)).rejects.toThrow(/openai/);

    const through = await observe(`${gateway.origin}/v1`);
    const direct = await observe(`${origin}/v1`);
    expect(through).toEqual(direct);
    expect(through.whole.choices.map((choice) => choice.finish_reason)).toEqual(["stop", "stop"]);
    const calls = through.chunks.flatMap((chunk) =>
      chunk.choices.flatMap((choice) => choice.delta.tool_calls ?? []),
    );
    expect(calls.flatMap((call) => call.id ?? [])).toEqual(["call_a0", "call_b0", "call_a1"]);
  } finally {
    await gateway.stop();
    await unconfigured.stop();
    provider.close();
  }
});
