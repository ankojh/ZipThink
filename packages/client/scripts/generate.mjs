// Writes the client's types from the contract.
// `--check` fails instead when the committed file differs.
//   node scripts/generate.mjs [--check] [contract.json]

import { readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";

import openapiTS, { astToString } from "openapi-typescript";

const root = resolve(import.meta.dirname, "..");
const args = process.argv.slice(2);
const check = args.includes("--check");
const contract = resolve(
  args.find((arg) => arg !== "--check") ?? resolve(root, "../../contracts/openapi/control.v1.json"),
);
const target = resolve(root, "src/generated/control.ts");

const header = `// Generated from contracts/openapi/control.v1.json by \`npm run generate\`. Do not edit.\n\n`;
const text = header + astToString(await openapiTS(pathToFileURL(contract)));

if (!check) writeFileSync(target, text);
else if (readFileSync(target, "utf8") !== text) {
  console.error("src/generated/control.ts does not match the contract: run `npm run generate`.");
  process.exit(1);
}
