"""Run with python3 -m unittest discover -s scripts/release."""

import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).parent))

import promotion  # noqa: E402


class PromotionTest(unittest.TestCase):
    def plan(self, bump="patch", crate="0.13.1", **changes):
        stable = dict(commit="old", build_number=10, version="0.13.1", sync_format=6)
        nightly = dict(commit="abc", build_number=14, version="0.13.1-nightly.20261214+abc",
                       sync_format=7)
        return promotion.plan(stable, nightly | changes, "abc", 14, bump, crate)

    def test_increments_published_version_and_respects_a_prepared_version(self):
        self.assertEqual(self.plan(), "0.13.2")
        self.assertEqual(self.plan("minor"), "0.14.0")
        self.assertEqual(self.plan("major"), "1.0.0")
        self.assertEqual(self.plan(crate="0.15.0"), "0.15.0")
        self.assertEqual(self.plan(crate="0.12.0"), "0.13.2")

    def test_rejects_a_different_build_or_an_older_reader(self):
        for changes in (dict(commit="other"), dict(build_number=13),
                        dict(version="0.13.1"), dict(sync_format=5)):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.plan(**changes)

    def test_cannot_promote_the_same_build_twice(self):
        stable = dict(build_number=14, version="0.13.2")
        nightly = dict(commit="abc", build_number=14, version="0.13.1-nightly.20261214+abc")
        with self.assertRaises(ValueError):
            promotion.plan(stable, nightly, "abc", 14, "patch", "0.13.1")

    def test_bundle_version_agrees_with_both_locks_and_leaves_dependencies_alone(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            (root / "app").mkdir()
            (root / "backend").mkdir()
            files = [root / "backend/Cargo.toml", root / "app/Cargo.lock", root / "backend/Cargo.lock"]
            dependency = 'name = "other"\nversion = "1.0.0"\n'
            for path in files:
                path.write_text(dependency + 'name = "luma"\nversion = "1.0.0"\n')
            promotion.stamp(root, "1.1.0")
            for path in files:
                self.assertEqual(path.read_text(), dependency + 'name = "luma"\nversion = "1.1.0"\n')
