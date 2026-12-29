#!/usr/bin/env python3
"""Builds and checks a local release candidate. Publishes nothing.

    scripts/release.py build [--out dist]
    scripts/release.py verify [dist]

`build` compiles the committed HEAD (never the working tree) into `dist/`: the
binary with the web app inside, the SDK packages, the container, the dependency
inventory, the evidence, `manifest.json` and `SHA256SUMS`. Then it installs what
it built into empty directories, upgrades from the previous release and returns
to it. `verify` rejects a candidate that is incomplete or was changed.

Files get into an archive only by the lists below. Python 3.12, standard library.
"""

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))

from release_drill import Failed, Serving, drill  # noqa: E402

# The one combination that is built and run here. Nothing else is claimed.
TARGET = "x86_64-unknown-linux-gnu"
NOT_TESTED = [
    "aarch64-unknown-linux-gnu",
    "x86_64-unknown-linux-musl",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "linux/arm64 container",
]
# What an upgrade starts from and a rollback returns to. No release was ever
# published, so it is a build of this commit, the first with backup and restore.
# It may be on no branch after a squash merge, so it is fetched when missing.
PREVIOUS = "0653d709791856acc3d4a12c65f9a74f7328db12"
# Copied from the revision into the binary archive, and nothing else.
SHIPPED = [
    "README.md",
    "config/example.yaml",
    "config/capabilities",
    "docs",
    "examples/clients",
    "examples/policies",
    "examples/typescript",
    "fixtures/suites/core",
    "prompts",
]
EVIDENCE = [
    "docs/client-compatibility.md",
    "docs/compatibility.md",
    "examples/clients/evidence.json",
    "docs/07-release/enforce-workload-promotion-and-rollback-gates.md",
    "docs/07-release/bound-concurrency-and-survive-overload.md",
    "docs/07-release/test-failure-handling-privacy-and-restore-procedures.md",
    "docs/runbooks/restore.md",
    "tests/load/profile.json",
    "tests/resilience/matrix.json",
]
REPORTS = [f"reports/{TARGET}.json", "evidence/rollback.json"]


class Rejected(Exception):
    """The candidate must not be used."""


def sha256(path: Path) -> str:
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def run(args, cwd=None, env=None, capture=False) -> str:
    print("+", " ".join(str(a) for a in args), file=sys.stderr, flush=True)
    done = subprocess.run(
        [str(a) for a in args],
        cwd=cwd,
        env=env,
        check=True,
        text=True,
        stdout=subprocess.PIPE if capture else sys.stderr,
    )
    return done.stdout.strip() if capture else ""


def git(*args: str) -> str:
    return run(["git", "-C", ROOT, *args], capture=True)


def require_commit(revision: str) -> None:
    """A clone without `revision` gets it from origin, which still serves a
    commit that only a pull request refers to."""

    def present() -> bool:
        command = ["git", "-C", str(ROOT), "cat-file", "-e", f"{revision}^{{commit}}"]
        return subprocess.run(command, capture_output=True).returncode == 0

    if present():
        return
    fetch = ["git", "-C", str(ROOT), "fetch", "--no-tags", "origin", revision]
    subprocess.run(fetch, check=False, stdout=sys.stderr)
    if not present():
        raise Rejected(
            f"the previous release, commit {revision}, is not in this clone and "
            "could not be fetched from origin"
        )


def version_of(source: Path) -> str:
    manifest = tomllib.loads((source / "Cargo.toml").read_text())
    return manifest["workspace"]["package"]["version"]


def schema_of_source(source: Path) -> int:
    return max(int(p.name[:4]) for p in (source / "migrations").glob("*.sql"))


def build_environment() -> dict[str, str]:
    """Only what the tools need: no key or token of the caller reaches a build."""
    keep = ("PATH", "HOME", "CARGO_HOME", "RUSTUP_HOME", "TMPDIR", "XDG_RUNTIME_DIR")
    keep += ("CARGO_NET_OFFLINE", "npm_config_offline", "npm_config_cache")
    keep += ("HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY", "http_proxy", "https_proxy")
    env = {name: os.environ[name] for name in keep if name in os.environ}
    cargo = Path(env.get("CARGO_HOME") or Path(env["HOME"]) / ".cargo")
    env["PATH"] = f"{cargo / 'bin'}{os.pathsep}{env['PATH']}"
    env["CARGO_INCREMENTAL"] = "0"
    env["CARGO_PROFILE_DEV_DEBUG"] = "0"
    env["CARGO_PROFILE_RELEASE_STRIP"] = "symbols"
    return env


def export(revision: str, directory: Path) -> None:
    """The committed files of `revision`, extracted once. A new extraction gets
    the current time, so that cargo never takes an older source for built."""
    marker = directory.with_suffix(".revision")
    if marker.is_file() and marker.read_text() == revision and directory.is_dir():
        return
    marker.unlink(missing_ok=True)
    shutil.rmtree(directory, ignore_errors=True)
    directory.mkdir(parents=True)
    archive = directory.with_suffix(".tar")
    git("archive", "--format=tar", f"--output={archive}", revision)
    with tarfile.open(archive) as tar:
        tar.extractall(directory, filter="data")
    archive.unlink()
    for path in directory.rglob("*"):
        if not path.is_symlink():
            os.utime(path)
    marker.write_text(revision)


def compile_revision(revision: str, name: str, work: Path, embed: bool):
    """The web build and the release binary of one revision."""
    source, target = work / "source" / name, work / "target" / name
    export(revision, source)
    env = build_environment()
    for package in ("packages/client", "apps/web"):
        run(["npm", "ci", "--no-audit", "--no-fund"], source / package, env)
        run(["npm", "run", "build"], source / package, env)
    web = source / "apps/web/dist"
    env["CARGO_TARGET_DIR"] = str(target)
    cargo_home = env.get("CARGO_HOME") or str(Path(env["HOME"]) / ".cargo")
    # Keeps the builder's directories out of the binary.
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(
        [
            f"--remap-path-prefix={source}=/zipthink",
            f"--remap-path-prefix={cargo_home}=/cargo",
            f"--remap-path-prefix={target}=/target",
        ]
    )
    if embed:
        env["ZIPTHINK_EMBED_WEB"] = str(web)
    command = ["cargo", "build", "--release", "--locked", "-p", "zipthink-cli"]
    run(command, source, env)
    return source, target / "release/zipthink", web


def archive(out: Path, root_name: str, directory: Path, mtime: int) -> Path:
    """`directory` as `out`, with no owner, host name or local time in it."""

    def anonymous(info: tarfile.TarInfo) -> tarfile.TarInfo:
        info.uid = info.gid = 0
        info.uname = info.gname = ""
        info.mtime = mtime
        info.mode = 0o755 if info.isdir() or info.mode & 0o100 else 0o644
        return info

    with tarfile.open(out, "w:gz") as tar:
        tar.add(directory, arcname=root_name, filter=anonymous)
    return out


def files_of(directory: Path) -> list[Path]:
    return sorted(p for p in directory.rglob("*") if p.is_file())


def write_sums(directory: Path) -> None:
    lines = [
        f"{sha256(path)}  {path.relative_to(directory).as_posix()}\n"
        for path in files_of(directory)
        if path.relative_to(directory).as_posix() != "SHA256SUMS"
    ]
    (directory / "SHA256SUMS").write_text("".join(lines))


def web_digests(web: Path) -> dict[str, str]:
    return {
        "/" + path.relative_to(web).as_posix(): sha256(path)
        for path in files_of(web)
        if not any(part.startswith(".") for part in path.relative_to(web).parts)
    }


def binary_assets(binary: Path) -> dict[str, str]:
    """What the binary itself says is inside it."""
    listed = subprocess.run(
        [str(binary), "assets"], check=True, text=True, capture_output=True, env={}
    )
    pairs = (line.split("  ", 1) for line in listed.stdout.splitlines())
    return {path: digest for digest, path in pairs}


def package_binary(source: Path, binary: Path, out: Path, name: str, mtime: int) -> Path:
    with tempfile.TemporaryDirectory() as temporary:
        stage = Path(temporary) / name
        (stage / "bin").mkdir(parents=True)
        shutil.copy2(binary, stage / "bin/zipthink")
        for entry in SHIPPED:
            origin, target = source / entry, stage / entry
            target.parent.mkdir(parents=True, exist_ok=True)
            copy = shutil.copytree if origin.is_dir() else shutil.copy2
            copy(origin, target)
        shutil.copy2(source / "packaging/install.sh", stage / "install.sh")
        write_sums(stage)
        return archive(out / f"{name}.tar.gz", name, stage, mtime)


def package_sdks(source: Path, work: Path, out: Path, version: str, mtime: int):
    env = build_environment()
    command = ["npm", "pack", "--silent", "--pack-destination", out]
    typescript = out / run(command, source / "packages/client", env, capture=True)
    name = f"zipthink-sdk-{version}-source"
    with tempfile.TemporaryDirectory(dir=work) as temporary:
        stage = Path(temporary) / name
        run(["bash", "scripts/package-sdk.sh", stage], source, env)
        rust = archive(out / f"{name}.tar.gz", name, stage, mtime)
    return typescript, rust


def check_sdks(work: Path, typescript: Path, rust: Path) -> dict[str, str]:
    """Both packages build and load from an empty directory."""
    env = build_environment()
    with tempfile.TemporaryDirectory(dir=work) as temporary:
        consumer = Path(temporary)
        (consumer / "package.json").write_text('{"private":true,"type":"module"}')
        install = ["npm", "install", "--offline", "--no-audit", "--no-fund", typescript]
        run(install, consumer, env)
        script = (
            "const a = await import('@zipthink/client/server');"
            "const b = await import('@zipthink/client/browser');"
            "if (!a.createServerClient || !b.createBrowserClient) process.exit(1);"
        )
        run(["node", "--input-type=module", "-e", script], consumer, env)
        with tarfile.open(rust) as tar:
            tar.extractall(consumer, filter="data")
        unpacked = consumer / rust.name.removesuffix(".tar.gz")
        env["CARGO_TARGET_DIR"] = str(work / "target/sdk")
        command = ["cargo", "build", "--offline", "-p", "zipthink-sdk"]
        run(command, unpacked, env)
    return {"typescript_package_loads": "passed", "rust_sources_build": "passed"}


def container_tool() -> str | None:
    return shutil.which("podman")


def package_container(source: Path, binary: Path, work: Path, out: Path,
                      version: str, revision: str, mtime: int):
    """The image as an OCI archive, checked and then removed from this machine."""
    podman = container_tool()
    image = f"localhost/zipthink:{version}-{revision[:12]}"
    file = out / f"zipthink-{version}-linux-amd64.oci.tar"
    env = build_environment()
    with tempfile.TemporaryDirectory(dir=work) as temporary:
        context = Path(temporary)
        (context / "bin").mkdir()
        (context / "data").mkdir()
        shutil.copy2(binary, context / "bin/zipthink")
        shutil.copy2(source / "packaging/Containerfile", context / "Containerfile")
        # Fetched only when missing, so that a rebuild contacts no registry.
        recipe = (context / "Containerfile").read_text()
        base = re.search(r"^FROM (\S+)", recipe, re.M)[1]
        exists = [podman, "image", "exists", base]
        if subprocess.run(exists, env=env, check=False).returncode:
            run([podman, "pull", "--platform", "linux/amd64", base], env=env)
        run(
            [podman, "build", "--pull=never", "--timestamp", mtime,
             "--file", context / "Containerfile", "--tag", image, context],
            env=env,
        )
    try:
        run([podman, "save", "--format", "oci-archive", "--output", file, image], env=env)
        checks = check_container(podman, image, binary, version)
    finally:
        run([podman, "rmi", "--force", image], env=env)
    return file, checks


def check_container(podman: str, image: str, binary: Path, version: str):
    env = build_environment()
    inspect = run([podman, "image", "inspect", image], env=env, capture=True)
    config = json.loads(inspect)[0]["Config"]
    if config["User"] != "65532:65532":
        raise Rejected("the image does not run as its non-root user")
    said = run([podman, "run", "--rm", image, "--version"], env=env, capture=True)
    if said != f"zipthink {version}":
        raise Rejected("the image does not run the packaged version")
    volume, name = f"zipthink-check-{os.getpid()}", f"zipthink-serve-{os.getpid()}"
    mount = ["--volume", f"{volume}:/data"]
    try:
        run([podman, "run", "--rm", *mount, image, "init", "--config",
             "/data/config.yaml"], env=env)
        # The server listens on loopback only, so it shares the host's network.
        command = [podman, "run", "--rm", "--name", name, "--network", "host", *mount,
                   image, "serve", "--config", "/data/config.yaml",
                   "--listen", "127.0.0.1:0"]
        with Serving(command, env) as serving:
            status, page = serving.get("/traces/deep-link")
            if status != 200 or b'<div id="root">' not in page:
                raise Rejected("the image does not serve the web app")
    finally:
        subprocess.run([podman, "rm", "--force", "--ignore", name], env=env,
                       stdout=subprocess.DEVNULL, check=False)
        subprocess.run([podman, "volume", "rm", "--force", volume], env=env,
                       stdout=subprocess.DEVNULL, check=False)
    return {"container_runs_as_non_root": "passed", "container_init_and_serve": "passed"}


def inventory(source: Path) -> dict:
    """Every locked dependency with the version and licence its manifest states."""
    env = build_environment()
    command = ["cargo", "metadata", "--locked", "--format-version", "1",
               "--filter-platform", TARGET]
    metadata = json.loads(run(command, source, env, capture=True))
    rust = sorted(
        (
            {"name": p["name"], "version": p["version"],
             "license": p["license"] or "unknown"}
            for p in metadata["packages"]
            if p["source"] is not None
        ),
        key=lambda p: (p["name"], p["version"]),
    )
    npm = {}
    for lock in ("apps/web/package-lock.json", "packages/client/package-lock.json"):
        packages = json.loads((source / lock).read_text())["packages"]
        npm[lock] = sorted(
            (
                {"name": path.rpartition("node_modules/")[2],
                 "version": entry.get("version", "unknown"),
                 "license": entry.get("license", "unknown"),
                 "development_only": entry.get("dev", False)}
                for path, entry in packages.items()
                if "node_modules/" in path and not entry.get("link")
            ),
            key=lambda p: (p["name"], p["version"]),
        )
    base = (source / "packaging/Containerfile").read_text()
    return {
        "rust_crates": rust,
        "npm": npm,
        "container_base": re.search(r"^FROM (\S+)", base, re.M)[1],
        "container_base_contents": "not inventoried: see the base image's own records",
    }


def evidence(source: Path, out: Path, version: str) -> None:
    directory = out / "evidence"
    for entry in EVIDENCE:
        target = directory / "repository" / entry
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source / entry, target)
    index = {
        "note": "Files under repository/ are copied from the source revision. This "
        "build did not run their tests again.",
        "protocol": "Mock results only; see repository/docs/client-compatibility.md.",
        "gate_results": "No promotion record ships. Metered evidence is required to "
        "approve a connection other than the built-in mock, and none exists.",
        "blocked_workloads": "Every workload on a live or local provider: nothing is "
        "approved for live optimization. Observe mode and the mock remain usable.",
        "metered_study": "not measured",
        "savings": "not measured",
        "live_providers": "not verified",
        "installed_local_model": "not verified",
        "load": "Mock load profile only; see repository/tests/load/profile.json.",
        "accessibility": {
            "checked": "Keyboard and narrow-width browser tests in apps/web/e2e, "
            "run by the release workflow against the packaged binary.",
            "not_checked": "No screen reader was run. No browser but Chromium.",
        },
        "rollback_log": "evidence/rollback.json",
        "not_tested_targets": NOT_TESTED,
        "licence": f"ZipThink {version} declares no licence.",
    }
    (directory / "index.json").write_text(json.dumps(index, indent=2) + "\n")


def toolchain(source: Path) -> dict[str, str]:
    env = build_environment()
    return {
        "rustc": run(["rustc", "--version"], source, env, capture=True),
        "node": run(["node", "--version"], env=env, capture=True),
        "npm": run(["npm", "--version"], env=env, capture=True),
        "python": platform.python_version(),
        "build_glibc": platform.libc_ver()[1],
        "build_os": platform.freedesktop_os_release().get("PRETTY_NAME", "unknown"),
    }


def build(out: Path) -> None:
    machine = (platform.system(), platform.machine())
    if machine != ("Linux", "x86_64"):
        raise Rejected(f"only Linux x86_64 is built and tested, not {machine}")
    revision = git("rev-parse", "HEAD")
    require_commit(PREVIOUS)
    if git("status", "--porcelain"):
        print("note: uncommitted changes are not part of the build", file=sys.stderr)
    if out.exists() and any(out.iterdir()) and not (out / "SHA256SUMS").is_file():
        raise Rejected(f"{out} holds something that is not a candidate")
    shutil.rmtree(out, ignore_errors=True)
    out.mkdir(parents=True)
    # Marks the directory as a candidate, so that a failed build can be rerun. It
    # is rejected by `verify` until the last step has filled this in.
    (out / "SHA256SUMS").write_text("")
    work = ROOT / "target/release-build"
    work.mkdir(parents=True, exist_ok=True)
    mtime = int(git("show", "-s", "--format=%ct", revision))

    source, binary, web = compile_revision(revision, "current", work, embed=True)
    version = version_of(source)
    assets = web_digests(web)
    if binary_assets(binary) != assets:
        raise Rejected("the binary does not hold the web build")

    name = f"zipthink-{version}-{revision[:12]}-{TARGET}"
    program = package_binary(source, binary, out, name, mtime)
    typescript, rust = package_sdks(source, work, out, version, mtime)
    checks = check_sdks(work, typescript, rust)
    artifacts = [program, typescript, rust]
    skipped = []
    if container_tool():
        image, image_checks = package_container(
            source, binary, work, out, version, revision, mtime
        )
        artifacts.append(image)
        checks |= image_checks
    else:
        print("WARNING: no podman; the container was NOT built or tested", file=sys.stderr)
        skipped.append("container: no container tool on the build machine")

    (out / "dependencies.json").write_text(json.dumps(inventory(source), indent=2) + "\n")
    evidence(source, out, version)

    log = drill(out, program, previous_build(PREVIOUS, work), work)
    checks["install_upgrade_and_rollback"] = "passed"
    (out / "evidence/rollback.json").write_text(json.dumps(log, indent=2) + "\n")

    (out / "reports").mkdir()
    report = {
        "target": TARGET,
        "revision": revision,
        "at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "kernel": platform.release(),
        "artifacts": {a.name: sha256(a) for a in artifacts},
        "checks": checks,
        "skipped": skipped,
    }
    (out / REPORTS[0]).write_text(json.dumps(report, indent=2) + "\n")

    schema = schema_of_source(source)
    previous = work / "source/previous"
    manifest = {
        "version": version,
        "target": TARGET,
        "revision": revision,
        "checksums": {
            p.relative_to(out).as_posix(): sha256(p)
            for p in files_of(out)
            if p != out / "SHA256SUMS"
        },
        "schema_range": {"oldest_upgraded": 1, "current": schema},
        "test_reports": REPORTS,
        "rollback_target": {
            "revision": PREVIOUS,
            "version": version_of(previous),
            "schema": schema_of_source(previous),
            "published": False,
            "data": "Needs the copy of the data made before the upgrade: an older "
            "build refuses a newer schema, and there are no down migrations.",
        },
        "targets": {"tested": [TARGET], "not_tested": NOT_TESTED},
        "toolchain": toolchain(source),
        "assets": assets,
    }
    (out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    write_sums(out)
    verify(out)
    print(f"candidate {version} at {revision} in {out}")


def previous_build(revision: str, work: Path):
    """The binary and web build of the release before this one."""
    require_commit(revision)
    _, binary, web = compile_revision(revision, "previous", work, embed=False)
    return binary, web


def verify(out: Path) -> None:
    """Raises `Rejected` unless the candidate is whole and what it says it is."""

    def read(name: str) -> dict:
        try:
            return json.loads((out / name).read_text())
        except (OSError, ValueError):
            raise Rejected(f"missing or unreadable: {name}") from None

    manifest = read("manifest.json")
    fields = ("version", "target", "revision", "checksums", "schema_range",
              "test_reports", "rollback_target", "assets", "targets")
    if missing := [f for f in fields if not manifest.get(f)]:
        raise Rejected(f"the manifest has no {', '.join(missing)}")
    if manifest["target"] != TARGET or manifest["targets"]["tested"] != [TARGET]:
        raise Rejected("the manifest claims a target that is not tested")

    present = {p.relative_to(out).as_posix() for p in files_of(out)}
    if any(p.is_symlink() for p in out.rglob("*")):
        raise Rejected("a candidate holds no symbolic links")
    for report in REPORTS:
        if report not in manifest["test_reports"] or report not in present:
            raise Rejected(f"missing target report: {report}")
    listed = manifest["checksums"]
    if unlisted := present - set(listed) - {"manifest.json", "SHA256SUMS"}:
        raise Rejected(f"files the manifest does not list: {sorted(unlisted)}")
    for name, digest in listed.items():
        if name not in present or sha256(out / name) != digest:
            raise Rejected(f"digest mismatch: {name}")
    try:
        sums = (out / "SHA256SUMS").read_text().splitlines()
    except OSError:
        raise Rejected("missing or unreadable: SHA256SUMS") from None
    sums = dict(reversed(line.split("  ", 1)) for line in sums)
    if sums != listed | {"manifest.json": sha256(out / "manifest.json")}:
        raise Rejected("digest mismatch: SHA256SUMS and the manifest disagree")

    report = read(REPORTS[0])
    if (report.get("target"), report.get("revision")) != (TARGET, manifest["revision"]):
        raise Rejected("the target report is for another target or revision")
    if not report.get("checks") or set(report["checks"].values()) != {"passed"}:
        raise Rejected("the target report has a check that did not pass")
    for name, digest in report["artifacts"].items():
        if listed.get(name) != digest:
            raise Rejected(f"digest mismatch: {name} is not what was tested")
    if read(REPORTS[1]).get("result") != "passed":
        raise Rejected("the rollback drill did not pass")

    programs = [n for n in report["artifacts"] if n.endswith(f"-{TARGET}.tar.gz")]
    if len(programs) != 1:
        raise Rejected("there is not exactly one binary archive")
    with tempfile.TemporaryDirectory() as temporary:
        with tarfile.open(out / programs[0]) as tar:
            tar.extractall(temporary, filter="data")
        binary = Path(temporary) / programs[0].removesuffix(".tar.gz") / "bin/zipthink"
        if binary_assets(binary) != manifest["assets"]:
            raise Rejected("the assets are not those in the binary")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("build").add_argument("--out", type=Path, default=ROOT / "dist")
    check = commands.add_parser("verify")
    check.add_argument("out", type=Path, nargs="?", default=ROOT / "dist")
    args = parser.parse_args()
    try:
        if args.command == "build":
            build(args.out.resolve())
        else:
            verify(args.out.resolve())
            print("accepted")
    except (Rejected, Failed) as error:
        print(f"rejected: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
