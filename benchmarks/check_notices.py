"""Offline negative fixtures for notices embedded in dependency subdirectories."""
from pathlib import Path
from tempfile import TemporaryDirectory
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "packaging"))
from notices import files_for


class Notices(unittest.TestCase):
    def test_root_license_cannot_replace_derived_notices(self):
        for name, version, path in [
            ("rust-stemmers", "1.2.0", "algorithms/LICENSE"),
            ("regex-syntax", "0.8.12", "src/unicode_tables/LICENSE-UNICODE"),
            ("unicode-ident", "1.0.27", "LICENSE-UNICODE"),
        ]:
            with self.subTest(name=name), TemporaryDirectory() as tmp:
                root = Path(tmp)
                (root / "LICENSE").write_text("fixture")
                package = dict(name=name, version=version, license_file=None,
                               manifest_path=str(root / "Cargo.toml"))
                with self.assertRaises(ValueError):
                    files_for(package, None)
                notice = root / path
                notice.parent.mkdir(parents=True, exist_ok=True)
                notice.write_text("changed")
                with self.assertRaises(ValueError):
                    files_for(package, None)
                with self.assertRaises(ValueError):
                    files_for(dict(package, version="999.0.0"), None)


if __name__ == "__main__":
    unittest.main()
