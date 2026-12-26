"""J06.1: the artifacts hold what they say, run without the source tree, and
carry no local setting, credential or captured data."""

import gzip
import hashlib
import io
import json
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import common  # noqa: E402
from common import MARKERS, ROOT, candidate  # noqa: E402
from release_drill import Workspace, unpack  # noqa: E402

FORBIDDEN_NAMES = (".env", ".db", ".key", ".log", ".trace", "local.yaml")


def members(archive: bytes, where: str):
    """Every file in an archive, those inside an image's layers included."""
    with tarfile.open(fileobj=io.BytesIO(archive)) as tar:
        for member in tar:
            if not member.isfile():
                continue
            data = tar.extractfile(member).read()
            name = f"{where}!{member.name}"
            yield name, data
            if data[:2] == b"\x1f\x8b":
                data = gzip.decompress(data)
            if data[257:262] == b"ustar":
                yield from members(data, name)


class Packaging(unittest.TestCase):
    def test_j06_1(self):
        out = candidate()
        manifest = json.loads((out / "manifest.json").read_text())
        for field in (
            "version", "target", "revision", "checksums", "schema_range",
            "test_reports", "rollback_target",
        ):
            self.assertTrue(manifest[field], field)
        for name, digest in manifest["checksums"].items():
            self.assertEqual(
                hashlib.sha256((out / name).read_bytes()).hexdigest(), digest, name
            )
        subprocess.run(
            ["sha256sum", "--check", "--quiet", "--strict", "SHA256SUMS"],
            cwd=out,
            check=True,
        )
        kinds = sorted(n for n in manifest["checksums"] if "/" not in n)
        for suffix in (
            "-x86_64-unknown-linux-gnu.tar.gz", "-source.tar.gz", ".tgz",
            "-linux-amd64.oci.tar", "dependencies.json",
        ):
            if suffix.endswith(".oci.tar") and not common.release.container_tool():
                print("SKIPPED: no container tool; the image was not checked")
                continue
            self.assertTrue(any(n.endswith(suffix) for n in kinds), suffix)

        program = next(
            out / n for n in kinds if n.endswith("-unknown-linux-gnu.tar.gz")
        )
        with tempfile.TemporaryDirectory() as temporary:
            temporary = Path(temporary)
            package = unpack(program, temporary / "empty")
            binary = package / "bin/zipthink"
            space = Workspace(temporary / "home")
            said = space.run(binary, "--version")
            self.assertEqual(said, f"zipthink {manifest['version']}\n")
            space.cli(binary, "init")
            with space.serving(binary) as server:
                status, page = server.get("/traces/deep-link")
                self.assertEqual(status, 200)
                self.assertEqual(
                    hashlib.sha256(page).hexdigest(), manifest["assets"]["/index.html"]
                )
                self.assertEqual(
                    server.assets(manifest["assets"]), manifest["assets"]
                )
            self.assertNotIn(str(ROOT).encode(), binary.read_bytes())

        secrets = [m.encode() for m in MARKERS]
        secrets += [b"zt-e2e-project-key", b"sk-ant-planted-fake", b"zt-drill-project"]
        searched = 0
        for archive in sorted(out.glob("*.t*")):
            for name, data in members(archive.read_bytes(), archive.name):
                searched += 1
                self.assertFalse(name.endswith(FORBIDDEN_NAMES), name)
                for secret in secrets:
                    self.assertNotIn(secret, data, name)
        self.assertGreater(searched, 100)
        for path in out.rglob("*.json"):
            for secret in secrets:
                self.assertNotIn(secret, path.read_bytes(), path.name)


if __name__ == "__main__":
    unittest.main()
