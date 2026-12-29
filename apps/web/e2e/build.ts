// The browser tests run the real gateway on the real build.

import { execFileSync } from "node:child_process";
import { homedir } from "node:os";
import { delimiter, join } from "node:path";

export default function build(): void {
  const path = [process.env.PATH, join(homedir(), ".cargo", "bin")].join(delimiter);
  const options = { stdio: "inherit" as const, env: { ...process.env, PATH: path } };
  execFileSync("cargo", ["build", "--locked", "-p", "zipthink-cli"], options);
  execFileSync("cargo", ["build", "--locked", "-p", "zipthink-accounts", "--examples"], options);
  execFileSync("npm", ["run", "build"], options);
}
