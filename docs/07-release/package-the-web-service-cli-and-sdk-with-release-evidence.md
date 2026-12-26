# Package the web service, CLI and SDK with release evidence

A release candidate is a `dist/` directory built from one commit. Nothing is
published: no registry, tag, GitHub release or upload.

## Build and check

```sh
python3 scripts/release.py build     # HEAD only; uncommitted changes are left out
python3 scripts/release.py verify dist
```

It needs Linux x86_64, the Rust toolchain in `rust-toolchain.toml`, Node 24,
Python 3.12, `bash` and podman for the container. The upgrade drill builds the
previous release from its commit, which `build` fetches from `origin` if the
clone lacks it. The same two commands run in the manual `release candidate`
workflow, which has no secret and keeps `dist/` as a workflow artifact.

| In `dist/` | |
| --- | --- |
| `zipthink-…-x86_64-unknown-linux-gnu.tar.gz` | binary with the web app inside, `install.sh`, docs, example configuration, suite |
| `zipthink-client-….tgz`, `zipthink-sdk-…-source.tar.gz` | TypeScript client and Rust SDK sources |
| `zipthink-…-linux-amd64.oci.tar` | container image |
| `manifest.json`, `SHA256SUMS` | version, revision, checksums, schema range, reports, rollback target, web assets |
| `dependencies.json` | locked dependencies and their stated licences, `unknown` where none |
| `reports/`, `evidence/` | what this build checked; copied results; what was not measured |

`verify` rejects a candidate with a missing report, a file that differs from its
digest or was not the one tested, assets that are not those in the binary, or a
target that was not tested. The checksums show damage, not who built it: nothing
is signed.

## Supported

Built and run: `x86_64-unknown-linux-gnu`, natively and as a `linux/amd64`
container, on the build machine's glibc (see `manifest.json`). Not built or
tested: arm64, musl, macOS, Windows. An older glibc than the build machine's may
not run the binary.

## Install and deploy

Follow the [README](../../README.md). `install.sh PREFIX` keeps each release in
`PREFIX/releases/` and points `PREFIX/current` at one. Configuration and the
`data` directory beside it are yours and stay where they are. `serve` listens on
loopback only and runs in the foreground; run it from your service manager. It
prints the sign-in code to its terminal, so a browser sign-in needs one.

In a container, `serve` still listens on loopback, so it shares the host's
network, and the data lives on a volume:

```sh
podman load -i zipthink-*-linux-amd64.oci.tar
podman run --rm -v zipthink:/data IMAGE init --config /data/config.yaml
podman run --rm -it --network host -v zipthink:/data \
  -e ZIPTHINK_API_KEY IMAGE
```

The image runs as user 65532, has no shell, and contains no key or
configuration. Pass keys as environment variables at run time.

**TLS.** ZipThink serves plain HTTP on loopback. For anyone else to reach it, put
an HTTPS terminator on the same host and use
[remote workspaces](enable-authenticated-remote-workspaces.md). Never expose the
backend itself.

## Upgrade and roll back

The new release migrates the database when it first opens it, and there are no
down migrations: the older release then refuses it and writes nothing. The way
back is the copy made before.

1. `PREFIX/current/…` still serving: `new-release/install.sh PREFIX --stage`.
2. Stop admission and `serve`. Run `zipthink backup --to FILE`, keep
   `content.revoked` and `access.revoked` apart from it, and copy the whole data
   directory. Test the backup with the [restore runbook](../runbooks/restore.md).
3. `PREFIX/releases/NEW/bin/zipthink doctor --offline`, then
   `install.sh PREFIX --switch NEW` and start `serve`.
4. Check it before sending traffic to it.

**To return**, stop `serve`, put the copied data directory back, run
`install.sh PREFIX --switch OLD` and start. Calls recorded after the copy are not
in it: reconcile spend with the provider. Do this also if the new release failed
before traffic moved, since it may already have migrated the data.

The `schema_range` in the manifest is the oldest schema this release upgrades and
its own. `test_c01_3` in `crates/store/tests/store.rs` upgrades every earlier
schema, from the empty one up; this drill covers only the previous release's.
`rollback_target` is the previous release. No release has been
published, so the tested rollback target is a build of that commit, installed as
`PREFIX/releases/previous` with its web build served by `--web`;
`evidence/rollback.json` records the drill.

## Backups and prices

Backups and restore: [restore runbook](../runbooks/restore.md). Back up before
every upgrade, and on your own schedule; ZipThink makes none itself.

Price sheets in `config/prices/` are compiled into the binary, so new prices are
a new build and upgrade. Add a new dated sheet rather than editing an old one;
runs keep the rates they were charged at. A wrong sheet is withdrawn with
`"disabled": true`, and capped calls to it are then refused. See
[usage and prices](../02-observe/normalize-usage-and-version-the-price-catalog.md).

## Retention

Metadata is kept until you remove the data directory. Captured content is off by
default, lasts 24 hours (at most 30 days) and can be deleted per trace. Backups
keep it: delete them yourself. See
[content capture and deletion](../02-observe/control-content-capture-and-deletion.md).

## Incidents

`zipthink bypass on` stops optimization; calls still cost money. Then:
[operating metrics](expose-operating-metrics-and-incident-controls.md),
[unknown spend](../runbooks/unknown-spend.md),
[throttling](../runbooks/throttling.md),
[stuck cleanup](../runbooks/stuck-cleanup.md),
[database pressure](../runbooks/database-pressure.md),
[policy errors](../runbooks/policy-errors.md). A leaked provider or project key
is rotated at its source and in the server's environment; restart `serve`.

## Remove

Stop `serve` and delete `PREFIX`. That leaves your data. To erase it too, delete
the configuration directory (with `data`), your backups, the copied data
directories and the capture key. For the container: `podman rm`, `podman rmi`,
`podman volume rm zipthink`.

## Known gaps

- Every result is against mocks. No live provider, installed local model or
  metered study: savings, quality and live behaviour are not measured.
- Nothing is approved for live optimization, so every live workload is blocked
  from it. Observe mode and the mock work without approvals.
- Accessibility is checked by keyboard and narrow-width browser tests in
  Chromium only. No screen reader was run.
- Load and failure results come from mock profiles on one machine; see the
  [limits](bound-concurrency-and-survive-overload.md) and
  [failure procedures](test-failure-handling-privacy-and-restore-procedures.md).
- The repository declares no licence, nothing is signed, and the container base
  image's contents are not in the dependency inventory.

## Tests

    python3 -m unittest discover -s tests/release -p "test_j06_1.py"
    python3 -m unittest discover -s tests/release -p "test_j06_2.py"
    python3 -m unittest discover -s tests/release -p "test_j06_3.py"
