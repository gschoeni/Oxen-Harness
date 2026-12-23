import hashlib
import io
import tarfile
import tempfile
import unittest
from pathlib import Path

from manifest import build


def fixture(root, mode=0o755):
    name = "oxen-harness-0.0.17-x86_64-unknown-linux-gnu"
    archive = Path(root) / f"{name}.tar.gz"
    with tarfile.open(archive, "w:gz") as bundle:
        binary = tarfile.TarInfo(f"{name}/oxen-harness")
        binary.mode = mode
        binary.size = len(b"fixture")
        bundle.addfile(binary, io.BytesIO(b"fixture"))
    return archive


class ManifestTests(unittest.TestCase):
    def test_release_digest_and_headless_launch(self):
        with tempfile.TemporaryDirectory() as tmp:
            archive = fixture(tmp)
            m = build(archive)
            self.assertEqual(m["version"], "0.0.17")
            self.assertEqual(
                m["install"]["release"]["sha256"],
                hashlib.sha256(archive.read_bytes()).hexdigest(),
            )
            self.assertIn("--trajectory <logs>/trajectory.json", m["run"])
            self.assertIn("<task_file>", m["run"])
            self.assertNotIn("<key_env>", m["run"])
            self.assertEqual(m["key_env"], "OXEN_API_KEY")
            self.assertEqual(m["wire_api"], "openai-chat-reasoning-content")

    def test_incorrectly_packaged_archive_is_rejected(self):
        with (
            tempfile.TemporaryDirectory() as tmp,
            self.assertRaisesRegex(ValueError, "executable"),
        ):
            build(fixture(tmp, 0o644))

    def test_public_016_and_prereleases_cannot_be_submitted(self):
        for version in ("0.0.16", "0.0.17-beta", "latest"):
            with self.assertRaises(ValueError):
                build(Path(f"oxen-harness-{version}-x86_64-unknown-linux-gnu.tar.gz"))
