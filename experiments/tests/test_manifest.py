import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from fixtures import mutate, payload  # noqa: E402
from manifest import compare, inventory  # noqa: E402


class FilesystemManifest(unittest.TestCase):
    def test_distinguishes_empty_directory_from_payload_loss(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "empty").mkdir()
            (root / "payload").write_bytes(b"hello")
            initial = inventory(root)
            (root / "empty").rmdir()
            current = compare(initial, inventory(root))
            self.assertTrue(current["payload_equivalent"])
            self.assertFalse(current["tree_equivalent"])
            (root / "payload").write_bytes(b"world")
            self.assertFalse(compare(initial, inventory(root))["payload_equivalent"])

    def test_hardlink_groups_use_relative_paths(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / "one").write_bytes(b"hello")
            (root / "two").hardlink_to(root / "one")
            (root / "three").symlink_to("one")
            initial = inventory(root)
            self.assertEqual(initial["one"]["hardlinks"], ["two"])
            self.assertEqual(initial["three"]["target"], "one")
            (root / "two").unlink()
            (root / "two").write_bytes(b"hello")
            current = compare(initial, inventory(root))
            self.assertTrue(current["payload_equivalent"])
            self.assertIn("hardlinks", current["metadata"]["one"])

    def test_mutations_change_exactly_the_same_number_of_bytes(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            for mutation in ("contiguous", "dispersed"):
                payload(root, 65536, 1, 701, False)
                file = root / "file-0000"
                before = file.read_bytes()
                mutate(root, {"experiment": "E03", "mutation": mutation})
                changed = sum(left != right for left, right in zip(before, file.read_bytes(), strict=True))
                self.assertEqual(changed, 4096)
