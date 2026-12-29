// The typed client, end to end: the web app that uses it, the contract it is
// generated from, the bundle it ships in and the package a consumer installs.

import { execFile, execFileSync } from "node:child_process";
import { cpSync, mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { promisify } from "node:util";

import { expect, test, type Page, type Response } from "@playwright/test";
import { Ajv2020 } from "ajv/dist/2020.js";

import { answered, CREATED, event, PLANTED_KEY, PROJECT_KEY, startGateway, type Gateway } from "./gateway";

const ROOT = resolve(import.meta.dirname, "../../..");
const CLIENT = join(ROOT, "packages/client");
const PREFIX = "/zipthink/v1";

// The built-in mock answers whole. This one streams, for the server example.
let calls = 0;
const provider = createServer((request, response) => {
  request.resume();
  request.on("end", () => {
    calls += 1;
    response.writeHead(200, { "content-type": "text/event-stream" });
    response.end(CREATED + event("response.completed", { response: answered("Done.") }));
  });
});

let gateway: Gateway;
test.beforeAll(async () => {
  await new Promise<void>((done) => provider.listen(0, "127.0.0.1", done));
  const { port } = provider.address() as AddressInfo;
  const suite = JSON.stringify(join(ROOT, "fixtures/suites/core"));
  gateway = await startGateway(
    (config) =>
      config
        .replace("provider: mock\n", `provider: mock\n    base_url: http://127.0.0.1:${port}\n`)
        .replace("  # capture_key_env:", "  capture_key_env:")
        .replace("capture_content: false", "capture_content: true")
        // The server example's request is priced, unlike the built-in one.
        .replace('project_limit_usd: "0.00"', 'project_limit_usd: "1.00"')
        .replace('max_spend_usd: "0.00"', 'max_spend_usd: "1.00"') +
      `evaluation:
  main_model: mock-small
  suites:
    - {path: ${suite}, digest: "sha256:4b2ce765d6016b54dfffd4a1454e1014a259e748177083cb4a2e4879f0f2b578"}
`,
    { ZIPTHINK_CAPTURE_KEY: "5a".repeat(32) },
  );
});
test.afterAll(async () => {
  await gateway?.stop();
  provider.closeAllConnections();
  provider.close();
});

async function signIn(page: Page, section?: string) {
  await page.getByLabel("Sign-in code").fill(await gateway.code());
  await page.getByLabel("Sign-in code").press("Enter");
  await expect(page).toHaveURL(`${gateway.origin}/`);
  if (section) await page.goto(`${gateway.origin}${section}`);
}

/** Throws unless `body` is what the contract says this route answers. */
function contract() {
  const ajv = new Ajv2020({ strict: false, logger: false });
  const read = (path: string) => JSON.parse(readFileSync(join(ROOT, "contracts", path), "utf8"));
  const base = "https://zipthink.test/openapi/control.v1.json";
  for (const name of readdirSync(join(ROOT, "contracts/v1")).filter((n) => n.endsWith(".schema.json"))) {
    // The id is where the contract's `../v1/` references point.
    ajv.addSchema({ ...read(`v1/${name}`), $id: `https://zipthink.test/v1/${name}` });
  }
  const document = read("openapi/control.v1.json");
  ajv.addSchema(document, base);
  const pointer = (...parts: string[]) =>
    parts.map((part) => encodeURIComponent(part.replaceAll("~", "~0").replaceAll("/", "~1"))).join("/");

  return (method: string, path: string, status: number, body: unknown) => {
    const route = Object.keys(document.paths).find((template) =>
      new RegExp(`^${template.replace(/\{[^}]+\}/g, "[^/]+")}$`).test(path),
    );
    const responses = document.paths[route ?? ""]?.[method.toLowerCase()]?.responses;
    expect(responses, `${method} ${path} is in the contract`).toBeTruthy();
    const key = responses[status] ? String(status) : "default";
    const shared: string | undefined = responses[key].$ref;
    const at = shared ?? `#/${pointer("paths", route!, method.toLowerCase(), "responses", key)}`;
    const valid = ajv.getSchema(`${base}${at}/${pointer("content", "application/json", "schema")}`);
    expect(valid, `${method} ${route} ${status} has a schema`).toBeTruthy();
    valid!(body);
    expect(valid!.errors ?? [], `${method} ${path} ${status}`).toEqual([]);
  };
}

const files = (directory: string): string[] =>
  readdirSync(directory).flatMap((name) => {
    const path = join(directory, name);
    return statSync(path).isDirectory() ? files(path) : [path];
  });

// Runs a compiled example in Node. The browser one gets what a browser adds to
// a same-origin request: the origin, and the cookie the server set.
const RUNNER = `
const [kind, origin, secret] = process.argv.slice(2);
const real = globalThis.fetch;
let cookie = "";
if (kind === "browser") {
  globalThis.fetch = async (path, init = {}) => {
    const headers = new Headers(init.headers);
    headers.set("origin", origin);
    if (cookie) headers.set("cookie", cookie);
    const response = await real(origin + path, { ...init, headers });
    const set = response.headers.get("set-cookie");
    if (set) cookie = set.split(";")[0];
    return response;
  };
}
const { example } = await import("./out/" + kind + ".js");
const result = await (kind === "browser" ? example(secret) : example(origin, secret));
console.log(JSON.stringify(result));
`;

/** Installs the packed client beside the examples, then compiles and runs them. */
async function consumer() {
  const directory = mkdtempSync(join(tmpdir(), "zipthink-consumer-"));
  const run = (command: string, args: string[], cwd = directory) =>
    execFileSync(command, args, { cwd, encoding: "utf8", stdio: ["ignore", "pipe", "inherit"] });
  try {
    run("npm", ["run", "build"], CLIENT);
    const tarball = run("npm", ["pack", "--silent", "--pack-destination", directory], CLIENT).trim();
    cpSync(join(ROOT, "examples/typescript"), directory, { recursive: true });
    writeFileSync(join(directory, "package.json"), '{"type":"module","private":true}');
    writeFileSync(join(directory, "run.js"), RUNNER);
    writeFileSync(
      join(directory, "tsconfig.json"),
      JSON.stringify({
        compilerOptions: {
          target: "es2023",
          lib: ["es2023", "dom", "dom.iterable", "dom.asynciterable"],
          module: "nodenext",
          types: [],
          strict: true,
          outDir: "out",
        },
        include: ["*.ts"],
      }),
    );
    run("npm", ["install", "--offline", "--no-audit", "--no-fund", join(directory, tarball)]);
    run(process.execPath, [join(CLIENT, "node_modules/typescript/bin/tsc"), "-p", "."]);
    const answer = async (kind: string, secret: string) => {
      const args = ["run.js", kind, gateway.origin, secret];
      const { stdout } = await promisify(execFile)(process.execPath, args, { cwd: directory, timeout: 30_000 });
      return JSON.parse(stdout) as Record<string, unknown>;
    };
    return {
      browser: await answer("browser", await gateway.code()),
      server: await answer("server", PROJECT_KEY),
    };
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

test("test_i04_3 the web app and the packaged client work against the gateway", async ({ page }) => {
  const seen: Response[] = [];
  page.on("response", (response) => {
    const json = response.headers()["content-type"]?.includes("application/json");
    if (json && new URL(response.url()).pathname.startsWith(PREFIX)) seen.push(response);
  });

  // Login, preview and run.
  await page.goto(`${gateway.origin}/setup`);
  await signIn(page, "/setup");
  await page.getByRole("link", { name: "Try the built-in example in the playground" }).click();
  const result = page.getByRole("region", { name: "Result" });
  const prepare = async () => {
    await page.getByRole("button", { name: /CI-01/ }).click();
    await page.getByRole("button", { name: "Preview" }).click();
    await page.getByRole("button", { name: "Run", exact: true }).click();
  };
  await prepare();
  await expect(result.getByText("Finished: the whole answer arrived.")).toBeVisible();

  // Inspect.
  await result.getByRole("link", { name: "Open the trace" }).click();
  await expect(page.getByText("built-in-example").first()).toBeVisible();
  const trace = new URL(page.url()).pathname.split("/").pop()!;

  // One abort, one cancellation upstream.
  await page.getByRole("link", { name: "Playground" }).click();
  await prepare();
  await expect(result.getByTestId("answer")).toContainText("API_BASE_URL");
  await page.getByRole("button", { name: "Cancel" }).click();
  await expect(result.getByText("Cancelled. The answer is not complete.")).toBeVisible();
  await expect(result.getByText(/client_disconnected/)).toBeVisible();
  const read = async (path: string) => (await page.request.get(`${gateway.origin}${PREFIX}${path}`)).json();
  const { items } = (await read("/traces")) as { items: { transport: { reason_code: string | null } }[] };
  expect(items).toHaveLength(2);
  expect(items.filter((run) => run.transport.reason_code === "client_disconnected")).toHaveLength(1);

  // Compare.
  await page.goto(`${gateway.origin}/experiments/new`);
  await page.getByRole("button", { name: "Start offline comparison" }).click();
  await expect(page.getByText("State: completed.")).toBeVisible({ timeout: 30_000 });
  await expect(page.getByText("This report measures no savings.")).toBeVisible();
  const job = new URL(page.url()).pathname.split("/").pop()!;

  // The web app's answers, and some it did not ask for, match the contract.
  const check = contract();
  for (const response of seen) {
    const body: unknown = await response.json().catch(() => undefined);
    // A body the browser already dropped, after a navigation, cannot be read.
    if (body === undefined) continue;
    check(response.request().method(), new URL(response.url()).pathname, response.status(), body);
  }
  for (const path of [
    "/session", "/connections", "/capabilities", "/sessions", "/tasks", "/traces", `/traces/${trace}`,
    `/traces/${trace}/content?stage=incoming`, "/privacy", "/suites", `/compare/${job}`, `/reports/${job}`,
    "/reviews", "/allowances", "/playground", "/bypass", "/policies", "/traces/none",
  ]) {
    const response = await page.request.get(`${gateway.origin}${PREFIX}${path}`);
    check("GET", `${PREFIX}${path.split("?")[0]}`, response.status(), await response.json());
  }

  // Sign out leaves nothing of the project behind.
  await page.goto(`${gateway.origin}/playground`);
  await page.getByRole("button", { name: /CI-01/ }).click();
  await page.getByRole("button", { name: "Sign out" }).click();
  await expect(page.getByLabel("Sign-in code")).toBeVisible();
  // The code shares the terminal with the request log: let that line finish first.
  await expect.poll(() => gateway.output()).toContain("DELETE /zipthink/v1/session 204");
  await expect(page.getByLabel("Your message")).toHaveCount(0);
  await signIn(page, "/playground");
  await expect(page.getByLabel("Your message")).toHaveValue("");
  await expect(result).toHaveCount(0);
  expect(await page.evaluate(() => localStorage.length + sessionStorage.length)).toBe(0);

  // Neither the server client nor a key is in what the browser downloads. The
  // header name alone is: the setup page shows it in a curl example.
  const bundle = files(join(ROOT, "apps/web/dist")).map((file) => readFileSync(file, "utf8")).join("\n");
  for (const secret of ["projectKey", "holds a project key", PROJECT_KEY, PLANTED_KEY]) {
    expect(bundle).not.toContain(secret);
  }

  // The public examples compile against the package and run.
  const before = calls;
  const examples = await consumer();
  expect(calls - before).toBe(1);
  expect(examples.browser).toMatchObject({ reason: expect.any(String) });
  expect(examples.server).toMatchObject({ status: 200, traceId: expect.any(String) });
  expect(examples.server.events).toBe(2);
});
