import hashlib
import tempfile
import unittest
from pathlib import Path

from manifest import build


class ManifestTests(unittest.TestCase):
    def test_release_digest_and_headless_launch(self):
        with tempfile.TemporaryDirectory() as tmp:
            archive = Path(tmp) / "oxen-harness-0.0.17-x86_64-unknown-linux-gnu.tar.gz"
            archive.write_bytes(b"fixture")
            m = build(archive)
            self.assertEqual(m["version"], "0.0.17")
            self.assertEqual(
                m["install"]["release"]["sha256"],
                hashlib.sha256(b"fixture").hexdigest(),
            )
            self.assertIn("--trajectory <logs>/trajectory.json", m["run"])
            self.assertIn("<task_file>", m["run"])
            self.assertNotIn("<key_env>", m["run"])
            self.assertEqual(m["key_env"], "OXEN_API_KEY")

    def test_public_016_and_prereleases_cannot_be_submitted(self):
        for version in ("0.0.16", "0.0.17-beta", "latest"):
            with self.assertRaises(ValueError):
                build(Path(f"oxen-harness-{version}-x86_64-unknown-linux-gnu.tar.gz"))
