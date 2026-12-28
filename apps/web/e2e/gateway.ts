// Starts `zipthink serve` with a temporary configuration on an ephemeral port
// and reads the sign-in code from its terminal, as a person would.

import { execFileSync, spawn } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const ROOT = resolve(import.meta.dirname, "../../..");
/** The debug build, or the packaged release binary that a release checks. */
export const BINARY = process.env.ZIPTHINK_BINARY ?? join(ROOT, "target/debug/zipthink");
export const PROJECT_KEY = "zt-e2e-project-key-0123456789abcdef";
export const PLANTED_KEY = "sk-proj-planted-fake-provider-key-e2e-91c4";

export interface Gateway {
  origin: string;
  directory: string;
  /** Everything the server wrote to its terminal. */
  output(): string;
  /** An unused sign-in code. */
  code(): Promise<string>;
  /** `zipthink inspect TRACE_ID --json` on the running gateway's history. */
  inspect(traceId: string): unknown;
  stop(): Promise<void>;
}

const usage = { input_tokens: 10, output_tokens: 2, total_tokens: 12 };

/** A whole answer, as a provider of the Responses API sends it. */
export const answered = (text: string) => ({
  id: "resp",
  object: "response",
  model: "mock-small",
  store: false,
  status: "completed",
  output: [
    {
      id: "msg",
      type: "message",
      role: "assistant",
      status: "completed",
      content: [{ type: "output_text", text, annotations: [] }],
    },
  ],
  usage,
});

/** One event of a streamed answer. */
export const event = (type: string, body: object = {}) =>
  `event: ${type}\ndata: ${JSON.stringify({ type, ...body })}\n\n`;

/** The event that starts a streamed answer. */
export const CREATED = event("response.created", {
  response: { ...answered(""), status: "in_progress", output: [], usage: null },
});

/** A piece of the text of a streamed answer. */
export const delta = (text: string) =>
  event("response.output_text.delta", { item_id: "msg", output_index: 0, content_index: 0, delta: text });

/** Sends one request as a client of the gateway would. */
export const respond = (
  origin: string,
  body: object | string,
  headers: Record<string, string> = {},
  signal?: AbortSignal,
) =>
  fetch(`${origin}/v1/responses`, {
    method: "POST",
    headers: { "content-type": "application/json", authorization: `Bearer ${PROJECT_KEY}`, ...headers },
    body: typeof body === "string" ? body : JSON.stringify(body),
    ...(signal && { signal }),
  });

/** A small request with one user message. */
export const asks = (content: string, stream = false) => ({
  model: "mock-small",
  max_output_tokens: 16,
  store: false,
  stream,
  input: [{ role: "user", content }],
});

const quote = (word: string) => `'${word.replaceAll("'", "'\\''")}'`;

/** `edit` changes the configuration before the server reads it; `more` adds server variables. */
export async function startGateway(
  edit = (config: string) => config,
  more: NodeJS.ProcessEnv = {},
): Promise<Gateway> {
  const directory = mkdtempSync(join(tmpdir(), "zipthink-e2e-"));
  const config = join(directory, "config.yaml");
  // The example, plus a connection whose key is set and must never be shown.
  const example = readFileSync(join(ROOT, "config/example.yaml"), "utf8");
  const extra = `connections:
  - alias: planted
    provider: openai
    base_url: https://api.openai.com
    auth: {kind: api_key, env: ZIPTHINK_E2E_PLANTED}
    models: []
`;
  writeFileSync(config, edit(example.replace("connections:\n", extra)), { mode: 0o600 });

  const env: NodeJS.ProcessEnv = {
    PATH: process.env.PATH,
    HOME: directory,
    XDG_DATA_HOME: join(directory, "data"),
    ZIPTHINK_API_KEY: PROJECT_KEY,
    ZIPTHINK_E2E_PLANTED: PLANTED_KEY,
    ...more,
  };
  const binary = BINARY;
  const command = [binary, "serve", "--config", config, "--listen", "127.0.0.1:0"];
  // `script` gives the server the controlling terminal its code goes to.
  const child = spawn("script", ["-qfec", command.map(quote).join(" "), "/dev/null"], {
    cwd: directory,
    env,
    detached: true,
  });
  let output = "";
  const collect = (chunk: Buffer) => (output += chunk.toString());
  child.stdout.on("data", collect);
  child.stderr.on("data", collect);
  const exited = new Promise<void>((done) => child.on("close", () => done()));

  const waitFor = async <T>(find: () => T | undefined): Promise<T> => {
    for (let tries = 0; tries < 200; tries += 1) {
      const found = find();
      if (found !== undefined) return found;
      await new Promise((done) => setTimeout(done, 50));
    }
    // The output can hold a sign-in code, so it is not repeated here.
    throw new Error("zipthink serve did not answer in time");
  };
  const codes = () => [...output.matchAll(/sign-in code [^:]*: ([0-9a-f]+)/g)].map((m) => m[1]!);
  let used = 0;

  const stop = async () => {
    child.stdin.write("\x03");
    const timer = setTimeout(() => process.kill(-child.pid!, "SIGKILL"), 5_000);
    await exited;
    clearTimeout(timer);
    rmSync(directory, { recursive: true, force: true });
  };

  try {
    const origin = await waitFor(() => /serving (http:\/\/127\.0\.0\.1:\d+)/.exec(output)?.[1]);
    return {
      origin,
      directory,
      output: () => output,
      async code() {
        // The first code was printed at start; Enter prints each further one.
        if (used > 0) child.stdin.write("\n");
        const code = await waitFor(() => codes()[used]);
        used += 1;
        return code;
      },
      inspect(traceId) {
        const args = ["inspect", traceId, "--config", config, "--json"];
        return JSON.parse(execFileSync(binary, args, { env, encoding: "utf8" })) as unknown;
      },
      stop,
    };
  } catch (error) {
    await stop();
    throw error;
  }
}
