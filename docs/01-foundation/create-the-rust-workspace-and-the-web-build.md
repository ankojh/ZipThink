# Rust workspace and web build

The repository has a Cargo workspace (`crates/core` is `zipthink-core`, `crates/cli` is `zipthink-cli`, binary `zipthink`; `crates/engine` is the service without HTTP, `crates/server` its HTTP routes, `crates/zipthink-sdk` the [embedded interface](../06-integrations/publish-the-embedded-rust-interface.md)) and a React app in `apps/web`. A clean checkout builds both without a `.env` file or provider key.

Versions are pinned in `rust-toolchain.toml` (Rust), `apps/web/.nvmrc` (Node) and `apps/web/package.json` (npm and packages). Commit both lockfiles. `.github/workflows/check.yml` runs the Rust and web jobs below with read-only permissions.

## Example

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo run --locked -p zipthink-cli -- --version   # zipthink 0.1.0

cd apps/web
npm ci
npm run typecheck && npm test && npm run build    # output in dist/
```

## Failure responses

| Failure | Response |
|---|---|
| `npm ci` says `package.json` and `package-lock.json` are not in sync | Run `npm install`, review the lockfile change and commit both files. |
| npm reports `EBADENGINE` | Use the Node version in `.nvmrc` with npm 11.19.1. |
| Cargo says the lockfile needs an update under `--locked` | Run `cargo check --workspace`, review `Cargo.lock` and commit it with the manifest. |
| A toolchain upgrade breaks a build | Restore the previous toolchain files and both lockfiles together. |

Server keys never belong in browser code. Vite exposes only variables prefixed `VITE_`, so never give a secret that prefix.
