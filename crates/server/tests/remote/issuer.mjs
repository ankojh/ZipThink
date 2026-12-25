// Loopback-only discovery and signed test responses. Keys die with this process.
import { request } from "node:http";
import { createServer } from "node:https";
import { execFileSync } from "node:child_process";
import { generateKeyPairSync, sign, randomUUID, createHash } from "node:crypto";

const { privateKey, publicKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
const key = privateKey.export({ type: "pkcs8", format: "pem" });
const cert = execFileSync(
  "sh",
  [
    "-c",
    'cat | openssl "$@"',
    "openssl",
    "req",
    "-new",
    "-x509",
    "-key",
    "/dev/stdin",
    "-days",
    "1",
    "-subj",
    "/CN=localhost",
    "-addext",
    "subjectAltName=IP:127.0.0.1",
    "-addext",
    "basicConstraints=critical,CA:FALSE",
  ],
  { input: key },
);
const codes = new Map();
const encode = (value) => Buffer.from(JSON.stringify(value)).toString("base64url");
const server = createServer({ key, cert }, async (req, res) => {
  const u = new URL(req.url, issuer);
  const arg = (name) => u.searchParams.get(name);
  const send = (body) => {
    res.setHeader("Content-Type", "application/json");
    res.end(JSON.stringify(body));
  };
  if (u.pathname === "/.well-known/openid-configuration")
    return send({
      issuer,
      authorization_endpoint: issuer + "/authorize",
      token_endpoint: issuer + "/token",
      jwks_uri: issuer + "/keys",
      response_types_supported: ["code"],
      subject_types_supported: ["public"],
      id_token_signing_alg_values_supported: ["RS256"],
    });
  if (u.pathname === "/keys")
    return send({ keys: [{ ...publicKey.export({ format: "jwk" }), kid: "1", alg: "RS256", use: "sig" }] });
  if (u.pathname === "/authorize") {
    const code = randomUUID();
    codes.set(code, {
      nonce: arg("nonce"),
      challenge: arg("code_challenge"),
      subject: req.headers.cookie?.includes("member=yes") ? "member" : "owner",
    });
    const target = new URL(arg("redirect_uri"));
    target.searchParams.set("code", code);
    target.searchParams.set("state", arg("state"));
    res.writeHead(302, { location: target.href });
    return res.end();
  }
  if (u.pathname !== "/token") return res.writeHead(404).end();
  let body = "";
  for await (const chunk of req) body += chunk;
  const form = new URLSearchParams(body);
  const code = form.get("code");
  const pending = codes.get(code);
  codes.delete(code);
  if (
    pending &&
    pending.challenge !== createHash("sha256").update(form.get("code_verifier")).digest("base64url")
  )
    return res.writeHead(400).end();
  const [fault, nonce, subject] = code.split(".");
  const now = Math.floor(Date.now() / 1000);
  const claims = {
    iss: fault === "issuer" ? "https://other.invalid" : issuer,
    aud: fault === "audience" ? "other" : "workspace",
    sub: pending?.subject ?? subject ?? "owner",
    iat: now - 100,
    exp: now + (fault === "expired" ? -10 : 600),
    nonce: pending?.nonce ?? nonce,
  };
  const data = encode({ alg: "RS256", kid: "1" }) + "." + encode(claims);
  send({
    access_token: randomUUID(),
    token_type: "Bearer",
    id_token: data + "." + sign("sha256", Buffer.from(data), privateKey).toString("base64url"),
  });
});
let issuer;
server.listen(0, "127.0.0.1", () => {
  issuer = "https://127.0.0.1:" + server.address().port;
  const info = { issuer, cert: cert.toString() };
  if (!process.env.TEST_PIN) return console.log(JSON.stringify(info));
  let backend;
  process.stdin.once("data", (chunk) => {
    backend = chunk.toString().trim();
  });
  const proxy = createServer({ key, cert }, (req, res) => {
    const upstream = request(
      backend + req.url,
      {
        method: req.method,
        headers: { ...req.headers, "x-zipthink-terminator": process.env.TEST_PIN },
      },
      (reply) => {
        res.writeHead(reply.statusCode, reply.headers);
        reply.pipe(res);
      },
    );
    upstream.on("error", () => res.writeHead(502).end());
    res.on("close", () => upstream.destroy());
    req.pipe(upstream);
  });
  proxy.listen(0, "127.0.0.1", () => {
    console.log(JSON.stringify({ ...info, origin: "https://localhost:" + proxy.address().port }));
  });
});
process.stdin.resume();
process.stdin.on("end", () => process.exit());
