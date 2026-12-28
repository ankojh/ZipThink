"""Uses a built candidate as an operator would, against mocks only.

A clean install: init, doctor, serve, sign-in, the built-in build-failure
example, a comparison whose expansion fails and falls back, and the same figures
from the browser API and the CLI. Then the upgrade from the previous release:
back up, stage, an interrupted switch, the way back, the upgrade, the removal.

Nothing here sends a request anywhere but to this machine, and no provider key
is set. Sign-in codes and server output are never written to the log.
"""

import hashlib
import http.cookiejar
import json
import os
import pty
import re
import select
import shutil
import signal
import sqlite3
import subprocess
import tarfile
import tempfile
import threading
import time
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

# A local test key, given to the server the way an operator gives theirs.
PROJECT_KEY = "zt-drill-project-key-0123456789abcdef"
WAIT = 60


class Failed(Exception):
    """A step did not do what a release must do."""


def expect(condition, what: str) -> None:
    if not condition:
        raise Failed(what)


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


class Serving:
    """A running `serve`, on a terminal of its own for the sign-in code."""

    def __init__(self, command, env):
        self.command = [str(part) for part in command]
        self.env = env
        self.output = b""
        self.used = 0

    def __enter__(self):
        self.pid, self.terminal = pty.fork()
        if self.pid == 0:
            try:
                os.execvpe(self.command[0], self.command, self.env)
            finally:
                os._exit(127)
        found = self._wait(rb"serving (http://127\.0\.0\.1:\d+)", 0)
        self.origin = found.decode()
        cookies = urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar())
        # No proxy: every request is to this machine.
        self.web = urllib.request.build_opener(urllib.request.ProxyHandler({}), cookies)
        self.csrf = None
        return self

    def _read(self, timeout: float) -> bool:
        if not select.select([self.terminal], [], [], timeout)[0]:
            return True
        try:
            chunk = os.read(self.terminal, 65536)
        except OSError:
            return False
        self.output += chunk
        return bool(chunk)

    def _wait(self, pattern: bytes, index: int) -> bytes:
        deadline = time.monotonic() + WAIT
        while True:
            found = re.findall(pattern, self.output)
            if len(found) > index:
                return found[index]
            if not self._read(0.05) or time.monotonic() > deadline:
                self.kill()
                # The output can hold a sign-in code, so it is not repeated.
                raise Failed(f"{Path(self.command[0]).name} serve did not answer")

    def request(self, method, path, body=None, headers=None):
        data = None if body is None else json.dumps(body).encode()
        headers = dict(headers or {})
        if data is not None:
            headers["content-type"] = "application/json"
        if method != "GET" and "authorization" not in headers:
            headers["origin"] = self.origin
            if self.csrf:
                headers["x-zipthink-csrf"] = self.csrf
        request = urllib.request.Request(
            self.origin + path, data=data, headers=headers, method=method
        )
        try:
            with self.web.open(request, timeout=WAIT) as reply:
                return reply.status, reply.read()
        except urllib.error.HTTPError as error:
            with error:
                return error.code, error.read()

    def get(self, path: str):
        return self.request("GET", path)

    def json(self, method, path, body=None, headers=None):
        status, raw = self.request(method, path, body, headers)
        expect(status == 200, f"{method} {path.split('?')[0]} answered {status}")
        return json.loads(raw)

    def sign_in(self) -> None:
        if self.used:
            os.write(self.terminal, b"\n")
        code = self._wait(rb"sign-in code [^:]*: ([0-9a-f]+)", self.used)
        self.used += 1
        session = self.json("POST", "/zipthink/v1/session", {"code": code.decode()})
        self.csrf = session["csrf_token"]

    def native_call(self) -> None:
        """One call as a client of the proxy makes it."""
        body = {
            "model": "mock-small",
            "max_output_tokens": 64,
            "store": False,
            "input": [{"role": "user", "content": "Say that the install works."}],
        }
        headers = {"authorization": f"Bearer {PROJECT_KEY}"}
        self.json("POST", "/v1/responses", body, headers)

    def assets(self, names) -> dict[str, str]:
        """The digest of each web file as this server serves it."""
        served = {}
        for name in names:
            status, body = self.get(name)
            expect(status == 200, f"the server does not serve {name}")
            served[name] = hashlib.sha256(body).hexdigest()
        return served

    def kill(self) -> None:
        """As a crash or a power cut would end it."""
        self._end(signal.SIGKILL)

    def _end(self, how) -> None:
        if self.pid is None:
            return
        try:
            os.killpg(self.pid, how)
        except ProcessLookupError:
            pass
        deadline = time.monotonic() + WAIT
        while True:
            self._read(0.05)
            if os.waitpid(self.pid, os.WNOHANG)[0]:
                break
            if time.monotonic() > deadline:
                os.killpg(self.pid, signal.SIGKILL)
        os.close(self.terminal)
        self.pid = None

    def __exit__(self, *_):
        self._end(signal.SIGTERM)


class Workspace:
    """An empty home with its own configuration and data, and nothing else in
    the environment: no provider key, so no live connection can be approved."""

    def __init__(self, home: Path):
        home.mkdir(parents=True)
        self.home = home
        self.config = home / "config.yaml"
        self.data = home / "data"
        self.env = {
            "PATH": os.environ["PATH"],
            "HOME": str(home),
            "ZIPTHINK_API_KEY": PROJECT_KEY,
        }

    def allow_mock_spend(self) -> None:
        """The mock is priced with synthetic rates, and the shipped caps of zero
        refuse every priced call."""
        text = self.config.read_text()
        for cap in ("project_limit_usd", "max_spend_usd"):
            old = f'{cap}: "0.00"'
            expect(old in text, f"the shipped configuration has no {old}")
            text = text.replace(old, f'{cap}: "1.00"', 1)
        self.config.write_text(text)

    def run(self, binary: Path, *args, code=0) -> str:
        done = subprocess.run(
            [str(binary), *map(str, args)],
            cwd=self.home,
            env=self.env,
            text=True,
            capture_output=True,
            timeout=WAIT * 2,
        )
        command = " ".join(str(a) for a in args[:2])
        expect(
            done.returncode == code,
            f"`zipthink {command}` exited {done.returncode}: {done.stderr[-400:]}",
        )
        return done.stdout

    def cli(self, binary: Path, *args, **kw) -> str:
        return self.run(binary, *args, "--config", self.config, **kw)

    def serving(self, binary: Path, web: Path | None = None) -> Serving:
        command = [binary, "serve", "--config", self.config, "--listen", "127.0.0.1:0"]
        if web:
            command += ["--web", web]
        return Serving(command, self.env)


class MockProvider:
    """A provider on loopback that gives the given answers in order."""

    def __init__(self, answers: list[str]):
        answers = list(answers)
        self.requests = 0
        provider = self

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                self.rfile.read(int(self.headers["content-length"]))
                provider.requests += 1
                text = answers.pop(0) if answers else "no further answer"
                body = json.dumps(
                    {
                        "id": "resp_drill",
                        "object": "response",
                        "model": "mock-small",
                        "store": False,
                        "status": "completed",
                        "output": [
                            {
                                "id": "msg_drill",
                                "type": "message",
                                "role": "assistant",
                                "status": "completed",
                                "content": [
                                    {"type": "output_text", "text": text, "annotations": []}
                                ],
                            }
                        ],
                        "usage": {
                            "input_tokens": 100,
                            "output_tokens": 10,
                            "total_tokens": 110,
                        },
                    }
                ).encode()
                self.send_response(200)
                self.send_header("content-type", "application/json")
                self.send_header("content-length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def log_message(self, *_):
                pass

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"

    def __enter__(self):
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        return self

    def __exit__(self, *_):
        self.server.shutdown()
        self.server.server_close()


def unpack(archive: Path, into: Path) -> Path:
    with tarfile.open(archive) as tar:
        tar.extractall(into, filter="data")
    return into / archive.name.removesuffix(".tar.gz")


def current(prefix: Path) -> str:
    return os.readlink(prefix / "current")


def clean_install(release: Path, work: Path, root: Path, assets: dict) -> dict:
    """Install, serve, sign in, run the built-in example and read its trace."""
    prefix = work / "prefix"
    subprocess.run(
        [str(release / "install.sh"), str(prefix)], check=True, capture_output=True
    )
    binary = prefix / "current/bin/zipthink"
    space = Workspace(work / "home")
    space.cli(binary, "init")
    space.allow_mock_spend()
    ready = json.loads(space.cli(binary, "doctor", "--offline", "--json"))
    expect(ready["ready"], "doctor does not find the mock usable")

    with space.serving(binary) as server:
        expect(server.assets(assets) == assets, "the served web app is not the build")
        status, page = server.get("/traces/deep-link")
        expect(status == 200 and b'<div id="root">' in page, "a deep link fails")
        server.sign_in()
        draft = {
            "target": "example",
            "model": server.json("GET", "/zipthink/v1/playground")["targets"][0][
                "models"
            ][0],
            "messages": [
                {
                    "role": "user",
                    "text": "Why did the build fail? CI-01: the deploy step says "
                    "API_BASE_URL is unset.",
                }
            ],
            "stream": False,
        }
        preview = server.json("POST", "/zipthink/v1/playground/preview", draft)
        status, _ = server.request(
            "POST",
            "/zipthink/v1/playground/runs",
            draft | {"preview_revision": preview["revision"]},
            {"idempotency-key": "drill-example-1"},
        )
        expect(status == 200, f"the built-in example answered {status}")
        server.native_call()
        listed = server.json("GET", "/zipthink/v1/traces")["items"]
        expect(len(listed) == 2, "both runs are not traced")
        web = {
            item["trace_id"]: server.json(
                "GET", f"/zipthink/v1/traces/{item['trace_id']}"
            )
            for item in listed
        }
    # The CLI reads the store once the server has let go of it.
    for trace_id, seen in web.items():
        local = json.loads(space.cli(binary, "inspect", trace_id, "--json"))
        expect(local == seen, "the CLI and the web app disagree about a trace")
    failed = failed_expansion(release, Workspace(work / "compare"), binary, root)
    return {"traces_compared": len(web), "failed_expansion": failed}


def failed_expansion(release: Path, space: Workspace, binary: Path, root: Path):
    """A comparison whose renderer claims an action that never ran: the cell
    says so, and the fixed template is used instead."""
    suite = root / "tests/release/fixtures/suite"
    digest = json.loads((suite / "history.json").read_text())["releases"][-1]["digest"]
    record = {
        "version": "1",
        "task": "short_answer",
        "status": "uncertain",
        "findings": [
            {
                "claim": "Editing may be limited to config/test.ts.",
                "evidence": ["ask:1"],
            }
        ],
        "exceptions": [],
        "recommendations": [],
        "actions_taken": [],
        "unknowns": ["Whether the deploy notes change this."],
        "needs_context": [],
        "artifacts": [],
    }
    fabricated = (root / "fixtures/render/expand/fabricated_completion.json").read_text()
    with MockProvider([json.dumps(record), fabricated]) as provider:
        space.cli(binary, "init")
        space.allow_mock_spend()
        text = space.config.read_text()
        for old, new in [
            ("provider: mock\n", f"provider: mock\n    base_url: {provider.url}\n"),
            ("models: [mock-small]", "models: [mock-small, mock-small-2026-01-01]"),
            ("mode: observe", "mode: compare"),
        ]:
            expect(old in text, f"the shipped configuration has no {old!r}")
            text = text.replace(old, new, 1)
        text += (
            "evaluation:\n  main_model: mock-small\n"
            f'  suites:\n    - {{path: "{suite}", digest: "{digest}"}}\n'
        )
        space.config.write_text(text)
        said = space.cli(
            binary, "compare", "--suite", "drill", "--policies", "expand",
            "--metered", "--max-spend", "1", "--price-revision", "synthetic-1",
        )
        expect(provider.requests == 2, "the renderer was not asked exactly once")
    job = re.search(r"^job (job_\S+)$", said, re.M)[1]
    cells = [json.loads(line) for line in said.splitlines() if line.startswith("{")]
    expect(
        [c.get("reason") for c in cells] == ["expansion_unverified"],
        f"the failed expansion is not reported: {cells}",
    )
    local = json.loads(space.cli(binary, "report", job, "--json"))
    with space.serving(binary) as server:
        server.sign_in()
        seen = server.json("GET", f"/zipthink/v1/reports/{job}")
        promotions = server.json("GET", "/zipthink/v1/promotions")
    expect(local == seen, "the CLI and the web app disagree about the report")
    expect(promotions["promotions"] == [], "something is approved already")
    return {
        "reason": "expansion_unverified",
        "report_matches": True,
        "approved_workloads": 0,
    }


def schema_of(data: Path) -> int:
    database = sqlite3.connect(f"file:{data / 'zipthink.db'}?mode=ro", uri=True)
    try:
        return database.execute("SELECT max(version) FROM _sqlx_migrations").fetchone()[0]
    finally:
        database.close()


def upgrade(release: Path, work: Path, previous, assets: dict) -> list[dict]:
    """From the previous release and back, on one set of data."""
    old_binary, old_web = previous
    log: list[dict] = []

    def step(name: str, **figures):
        log.append({"step": name, "result": "passed", **figures})

    # The previous release was never packaged, so it is laid out by hand.
    prefix = work / "prefix"
    old_home = prefix / "releases/previous"
    (old_home / "bin").mkdir(parents=True)
    shutil.copy2(old_binary, old_home / "bin/zipthink")
    shutil.copytree(old_web, old_home / "web")
    (prefix / "current").symlink_to("releases/previous")
    binary = prefix / "current/bin/zipthink"
    old_assets = {
        "/" + p.relative_to(old_web).as_posix(): sha256(p)
        for p in old_web.rglob("*")
        if p.is_file() and not p.name.startswith(".")
    }

    space = Workspace(work / "home")
    space.cli(binary, "init")
    space.allow_mock_spend()
    # The previous release serves the Responses route only with this setting.
    text = space.config.read_text()
    selected = "selected: mock\n"
    expect(selected in text, "the shipped configuration does not select the mock")
    space.config.write_text(text.replace(selected, selected + "openai: mock\n", 1))

    def serve_previous(data_home: Workspace):
        with data_home.serving(binary, prefix / "current/web") as server:
            served = server.assets(old_assets)
            expect(served == old_assets, "the old release serves other assets")
            server.native_call()

    serve_previous(space)
    step("previous release serves", schema=schema_of(space.data))

    def install(*args, source=release):
        return subprocess.run(
            [str(source / "install.sh"), str(prefix), *args], capture_output=True
        )

    damaged = work / "damaged" / release.name
    shutil.copytree(release, damaged)
    (damaged / "bin/zipthink").write_bytes(b"cut short")
    expect(install(source=damaged).returncode != 0, "a damaged copy installed")
    expect(current(prefix) == "releases/previous", "a damaged copy was switched to")
    step("damaged copy refused")
    expect(install("--stage").returncode == 0, "staging failed")
    expect(current(prefix) == "releases/previous", "staging switched")
    staged = prefix / "releases" / release.name / "bin/zipthink"
    step("new release staged, not switched")

    backup = work / "backup.db"
    space.cli(binary, "backup", "--to", backup)
    restored = Workspace(work / "restored")
    shutil.copy2(space.config, restored.config)
    space.cli(
        binary, "restore", "--from", backup, "--into", restored.data,
        "--content-revocations", space.data / "content.revoked",
        "--access-revocations", space.data / "access.revoked",
    )
    step("backup made and restored into an empty place")
    before = work / "data-before-upgrade"
    shutil.copytree(space.data, before)
    old_schema = schema_of(before)

    # The new release opens the data, and dies before traffic moves to it.
    with space.serving(staged) as server:
        server.kill()
    new_schema = schema_of(space.data)
    expect(new_schema > old_schema, "the new release did not upgrade the schema")
    expect(current(prefix) == "releases/previous", "the interruption moved traffic")
    step("upgrade interrupted before the switch", schema=new_schema)

    digest = sha256(space.data / "zipthink.db")
    said = subprocess.run(
        [str(binary), "serve", "--config", str(space.config), "--listen", "127.0.0.1:0"],
        env=space.env, capture_output=True, text=True, timeout=WAIT,
        start_new_session=True,
    )
    expect(said.returncode == 2, "the old release started on a newer schema")
    expect("could not be upgraded" in said.stderr, "the refusal does not say why")
    expect(sha256(space.data / "zipthink.db") == digest, "the refusal wrote")
    step("previous release refuses the upgraded data and writes nothing")

    space.data.rename(work / "data-abandoned")
    shutil.copytree(before, space.data)
    serve_previous(space)
    step("previous release and data restored", schema=schema_of(space.data))

    expect(install().returncode == 0, "the upgrade failed")
    expect(current(prefix) == f"releases/{release.name}", "the switch did not happen")
    with space.serving(binary) as server:
        expect(server.assets(assets) == assets, "the upgrade serves other assets")
        server.native_call()
        server.sign_in()
        traces = len(server.json("GET", "/zipthink/v1/traces")["items"])
    expect(traces == 3, f"history was lost: {traces} of 3 runs are listed")
    step("upgraded, history kept", schema=schema_of(space.data), traces=traces)

    newer = work / "newer"
    shutil.copytree(space.data, newer)
    database = sqlite3.connect(newer / "zipthink.db")
    with database:
        database.execute(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, "
            "execution_time) VALUES (9999, 'later', 1, x'00', 0)"
        )
    database.close()
    future = Workspace(work / "future")
    shutil.copy2(space.config, future.config)
    newer.rename(future.data)
    digest = sha256(future.data / "zipthink.db")
    said = subprocess.run(
        [str(binary), "serve", "--config", str(future.config), "--listen", "127.0.0.1:0"],
        env=future.env, capture_output=True, text=True, timeout=WAIT,
        start_new_session=True,
    )
    expect(said.returncode == 2, "this release started on a newer schema")
    expect(sha256(future.data / "zipthink.db") == digest, "the refusal wrote")
    step("this release refuses a newer schema and writes nothing")

    shutil.rmtree(prefix)
    expect(space.data.is_dir(), "removal took the data")
    step("releases removed, data and configuration kept")
    return log


def drill(out: Path, program: Path, previous, work: Path) -> dict:
    """Runs both on the binary archive `program` of the candidate `out`, with
    `previous` the (binary, web build) of the release before it."""
    root = Path(__file__).resolve().parents[1]
    started = time.monotonic()
    with tempfile.TemporaryDirectory(dir=work) as temporary:
        temporary = Path(temporary)
        release = unpack(program, temporary / "unpacked")
        listed = subprocess.run(
            [str(release / "bin/zipthink"), "assets"],
            check=True, capture_output=True, text=True, env={},
        ).stdout
        assets = dict(reversed(line.split("  ", 1)) for line in listed.splitlines())
        clean = clean_install(release, temporary / "clean", root, assets)
        steps = upgrade(release, temporary / "upgrade", previous, assets)
    return {
        "result": "passed",
        "provider": "mock only; no provider key was set",
        "previous_release": "a build of the rollback revision; none was published",
        "clean_install": clean,
        "upgrade_and_rollback": steps,
        "seconds": round(time.monotonic() - started),
    }
