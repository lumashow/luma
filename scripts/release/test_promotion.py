"""Run with python3 -m unittest discover -s scripts/release."""

import pathlib
import sys
import tempfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).parent))

import promotion  # noqa: E402


class PromotionTest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = pathlib.Path(temp.name)
        for name in promotion.FILES:
            (self.root / name).write_text(name)
        self.stable = dict(version="0.13.1", build_number=10, sync_format=6,
                           changes=[dict(version="0.13.1", commit="old")])
        path = "builds/11-abcdef0" + "0" * 33 + "/4321-1"
        self.nightly = dict(
            build_path=path,
            version="0.13.2-nightly.20261214+abcdef0", build_number=11, shared=True,
            commit="abcdef0" + "0" * 33, sync_format=7, sha256=promotion.checksums(self.root),
            platforms={key: dict(signature=name + ".sig", url=f"https://download.luma.show/{path}/{name}") for key, name in promotion.ARCHIVES.items()},
        )

    def promote(self, **changes):
        return promotion.promote(self.root, self.stable, self.nightly | changes, ["New feature"])

    def test_candidate_advances_past_tags_and_respects_prepared_version(self):
        self.assertEqual(promotion.candidate("0.13.1", "v0.13.3", "0.13.2"), "0.13.4")
        self.assertEqual(promotion.candidate("0.14.0", "v0.13.3", "0.13.2"), "0.14.0")

    def test_candidate_respects_stable_before_its_tag_is_published(self):
        self.assertEqual(promotion.candidate("0.13.1", "v0.13.1", "0.13.2"), "0.13.3")

    def test_reuses_signed_files_and_preserves_stable_history(self):
        stable = self.promote()
        for field in ["commit", "sha256", "sync_format", "build_number", "shared"]:
            self.assertEqual(stable[field], self.nightly[field])
        self.assertEqual(stable["version"], "0.13.2")
        self.assertEqual(stable["changes"][1:], self.stable["changes"])
        self.assertEqual(stable["notes"], "- New feature")
        for key, archive in promotion.ARCHIVES.items():
            self.assertEqual(stable["platforms"][key], self.nightly["platforms"][key])
            self.assertEqual(stable["platforms"][key]["signature"], archive + ".sig")

    def test_retry_keeps_the_original_history_and_refuses_a_rebuilt_archive(self):
        self.stable = self.promote()
        self.assertEqual(self.promote(), self.stable)
        with self.assertRaises(ValueError):
            self.promote(build_path=self.nightly["build_path"] + "2")

    def test_rejects_redirected_assets_and_invalid_paths(self):
        with self.assertRaises(ValueError):
            self.promote(build_path="stable/latest.json")
        self.nightly["platforms"]["aarch64-apple-darwin"]["url"] = "https://example.com/other"
        with self.assertRaisesRegex(ValueError, "URL"):
            self.promote()

    def test_rejects_stale_incompatible_or_mismatched_nightly(self):
        for changes in (dict(commit="bad"), dict(build_number=10), dict(shared=False),
                        dict(version="0.13.1-nightly.20261214+abcdef0"), dict(sync_format=5)):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                self.promote(**changes)
        (self.root / "install.sh").write_text("different bytes")
        with self.assertRaisesRegex(ValueError, "Downloads"):
            self.promote()

    def test_refuses_a_manifest_with_another_signature(self):
        self.nightly["platforms"]["aarch64-apple-darwin"]["signature"] = "other"
        with self.assertRaisesRegex(ValueError, "Signature"):
            self.promote()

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
