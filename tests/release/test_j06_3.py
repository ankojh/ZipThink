"""J06.3: the packaging workflow holds no way to publish, runs with no
credential, and a candidate that lacks a report or was changed is rejected."""

import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

from common import ROOT, candidate, release  # noqa: E402


class Sink(BaseHTTPRequestHandler):
    """A proxy that records what tried to leave the machine and answers 403."""

    seen: list[str] = []

    def handle_one_request(self):
        line = self.rfile.readline(65537)
        if line.strip():
            self.seen.append(line.decode("latin-1").strip())
            self.wfile.write(b"HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\n\r\n")
        self.close_connection = True


class Workflow(unittest.TestCase):
    def test_j06_3(self):
        text = (ROOT / ".github/workflows/release.yml").read_text()
        code = "\n".join(
            line for line in text.splitlines() if not line.lstrip().startswith("#")
        )
        self.assertIn("on:\n  workflow_dispatch:\n\n", code)
        self.assertIn("permissions:\n  contents: read\n", code)
        for forbidden in (
            "secrets.", "github.token", "GITHUB_TOKEN", ": write", "push", "publish",
            "gh release", "git tag", "docker login", "podman login", "id-token",
        ):
            self.assertNotIn(forbidden, code)
        for pin in re.findall(r"uses: \S+@(\S+)", code):
            self.assertRegex(pin, r"^[0-9a-f]{40}$")
        commands = re.findall(r"run: python3 (scripts/release\.py .+)$", code, re.M)
        self.assertEqual(
            [shlex.split(c)[1] for c in commands], ["build", "verify"], commands
        )

        # The workflow's own commands, with nothing to publish with: only the
        # toolchain's paths, and every proxy pointing at a sink.
        candidate()  # Fills the package caches, so that no download is needed.
        server = ThreadingHTTPServer(("127.0.0.1", 0), Sink)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        proxy = f"http://127.0.0.1:{server.server_address[1]}"
        env = {
            name: os.environ[name]
            for name in ("PATH", "HOME", "CARGO_HOME", "RUSTUP_HOME", "TMPDIR",
                         "XDG_RUNTIME_DIR")
            if name in os.environ
        }
        env |= {name: proxy for name in ("HTTP_PROXY", "HTTPS_PROXY")}
        env |= {name: proxy for name in ("http_proxy", "https_proxy")}
        env |= {
            "NO_PROXY": "127.0.0.1,localhost",
            "CARGO_NET_OFFLINE": "true",
            "npm_config_offline": "true",
        }
        try:
            with tempfile.TemporaryDirectory() as temporary:
                built = Path(temporary) / "dist"
                for command in (
                    [*shlex.split(commands[0]), "--out", str(built)],
                    ["scripts/release.py", "verify", str(built)],
                ):
                    subprocess.run(
                        [sys.executable, *command], cwd=ROOT, env=env, check=True
                    )
                self.assertEqual(Sink.seen, [], "something tried to leave the machine")
                self.rejections(built, Path(temporary))
        finally:
            server.shutdown()
            server.server_close()

    def rejections(self, built: Path, temporary: Path) -> None:
        def rejected(why: str, edit) -> None:
            copy = temporary / "changed"
            shutil.rmtree(copy, ignore_errors=True)
            shutil.copytree(built, copy)
            edit(copy)
            with self.assertRaisesRegex(release.Rejected, why):
                release.verify(copy)

        def rewrite(copy: Path, edit) -> None:
            manifest = json.loads((copy / "manifest.json").read_text())
            edit(manifest)
            (copy / "manifest.json").write_text(json.dumps(manifest))
            release.write_sums(copy)

        release.verify(built)
        report = release.REPORTS[0]
        rejected("missing target report", lambda c: (c / report).unlink())
        rejected(
            "missing target report",
            lambda c: rewrite(c, lambda m: m.update(test_reports=release.REPORTS[1:])),
        )
        asset = "/index.html"
        rejected(
            "assets are not those in the binary",
            lambda c: rewrite(c, lambda m: m["assets"].update({asset: "0" * 64})),
        )
        program = next(built.glob(f"*-{release.TARGET}.tar.gz")).name
        rejected(
            "digest mismatch",
            lambda c: (c / program).write_bytes((c / program).read_bytes() + b"x"),
        )

        def resigned(copy: Path) -> None:
            """A changed artifact whose manifest was made to agree."""
            (copy / program).write_bytes((copy / program).read_bytes() + b"x")
            rewrite(
                copy,
                lambda m: m["checksums"].update({program: release.sha256(copy / program)}),
            )

        rejected("is not what was tested", resigned)
        rejected(
            "claims a target",
            lambda c: rewrite(c, lambda m: m.update(target="aarch64-apple-darwin")),
        )


if __name__ == "__main__":
    unittest.main()
