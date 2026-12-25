#!/usr/bin/env bash
# Copies the embedded Rust interface and everything it compiles from into an
# empty folder that builds on its own. Publishes nothing.
#
#   scripts/package-sdk.sh <out>
set -euo pipefail

out=${1:?usage: package-sdk.sh <empty folder>}
mkdir -p "$out"
[ -z "$(ls -A "$out")" ] || { echo "$out is not empty" >&2; exit 1; }
out=$(cd "$out" && pwd)
cd "$(dirname "$0")/.."

# The workspace crates in the SDK's graph, as their folder names.
crates=$(cargo tree -p zipthink-sdk --all-features -e normal,build --prefix none --offline --locked |
  sed -n "s|.*($PWD/crates/\([^)]*\)).*|\1|p" | sort -u)

members=
for crate in $crates; do
  mkdir -p "$out/crates/$crate"
  cp -R "crates/$crate/src" "$out/crates/$crate/"
  [ ! -f "crates/$crate/build.rs" ] || cp "crates/$crate/build.rs" "$out/crates/$crate/"
  # Tests and examples stay here, so their sections go.
  awk '/^\[/ { drop = /^\[(dev-dependencies|\[example\]|\[test\])/ } !drop' \
    "crates/$crate/Cargo.toml" >"$out/crates/$crate/Cargo.toml"
  members+="\"crates/$crate\", "
done
sed "s|^members = .*|members = [${members%, }]|" Cargo.toml >"$out/Cargo.toml"
cp Cargo.lock rust-toolchain.toml "$out/"

# Files outside the crates that their sources include.
for path in config/example.yaml config/capabilities migrations prompts \
  contracts/v1 fixtures/provider/v1 fixtures/suites/agents/receiver-v1.json; do
  mkdir -p "$out/$(dirname "$path")"
  cp -R "$path" "$out/$path"
done
