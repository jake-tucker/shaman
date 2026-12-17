#!/usr/bin/env python3
"""Offline unit tests for `scripts/visual-libs.py`."""

from __future__ import annotations

import importlib.util
import io
import json
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

SCRIPT_PATH = Path(__file__).resolve().parent / "visual-libs.py"
SPEC = importlib.util.spec_from_file_location("visual_libs", SCRIPT_PATH)
assert SPEC is not None and SPEC.loader is not None
visual_libs = importlib.util.module_from_spec(SPEC)
sys.modules["visual_libs"] = visual_libs
SPEC.loader.exec_module(visual_libs)


def make_tarball(members: dict[str, bytes]) -> bytes:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as tf:
        for name, data in members.items():
            info = tarfile.TarInfo(name=name)
            info.size = len(data)
            tf.addfile(info, io.BytesIO(data))
    return buf.getvalue()


class VisualLibsTests(unittest.TestCase):
    def test_checked_in_manifest_verifies_offline(self) -> None:
        errors = visual_libs.validate_manifest_and_files(
            visual_libs.DEFAULT_LIBS_DIR, check_upstream=False
        )
        self.assertEqual(errors, [])
        manifest = visual_libs.load_manifest(visual_libs.DEFAULT_LIBS_DIR)
        ids = {lib["id"] for lib in manifest["libraries"]}
        self.assertEqual(
            ids,
            {"chart.js", "motion", "d3", "lucide", "three", "katex"},
        )

    def test_update_and_verify_with_controlled_tarball_and_tamper_detection(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            libs_dir = Path(tmp)
            seed = {
                "schema_version": 1,
                "libraries": [
                    {
                        "id": "chart.js",
                        "name": "Chart.js",
                        "version": "1.0.0",
                        "homepage": "https://www.chartjs.org",
                        "upstream": {
                            "package": "chart.js",
                            "tarball_url": "https://registry.npmjs.org/chart.js/-/chart.js-1.0.0.tgz",
                            "tarball_bytes": 1,
                            "tarball_sha256": "0" * 64,
                        },
                        "license": {
                            "spdx": "MIT",
                            "attribution": "Chart.js Contributors",
                            "tarball_path": "package/LICENSE.md",
                            "file": "chart.js/LICENSE.md",
                            "bytes": 1,
                            "sha256": "0" * 64,
                        },
                        "entrypoint": "libs/chart.js/chart.umd.min.js",
                        "assets": [
                            {
                                "key": "libs/chart.js/chart.umd.min.js",
                                "file": "chart.js/chart.umd.min.js",
                                "tarball_path": "package/dist/chart.umd.min.js",
                                "mime_type": "application/javascript",
                                "kind": "script",
                                "bytes": 1,
                                "sha256": "0" * 64,
                                "required_assets": [],
                            }
                        ],
                    }
                ],
            }
            (libs_dir / "manifest.json").write_text(json.dumps(seed), encoding="utf-8")

            tgz_v2 = make_tarball(
                {
                    "package/dist/chart.umd.min.js": b"globalThis.Chart = { version: '2.0.0' };\n",
                    "package/LICENSE.md": b"MIT License v2\n",
                }
            )
            fetched_urls: list[str] = []

            def fake_fetch(url: str) -> bytes:
                fetched_urls.append(url)
                return tgz_v2

            visual_libs.update_library(libs_dir, "chart.js", "2.0.0", fetcher=fake_fetch)
            self.assertEqual(
                fetched_urls,
                ["https://registry.npmjs.org/chart.js/-/chart.js-2.0.0.tgz"],
            )

            # Both offline and upstream verification pass cleanly.
            self.assertEqual(
                visual_libs.validate_manifest_and_files(
                    libs_dir, check_upstream=True, fetcher=fake_fetch
                ),
                [],
            )

            # Tampering with checked-in asset bytes fails verification immediately.
            asset_path = libs_dir / "chart.js" / "chart.umd.min.js"
            original = asset_path.read_bytes()
            asset_path.write_bytes(original + b"// tampered")
            tamper_errors = visual_libs.validate_manifest_and_files(libs_dir)
            self.assertTrue(
                any("SHA-256 mismatch" in err for err in tamper_errors),
                f"expected SHA-256 mismatch, got: {tamper_errors}",
            )
            asset_path.write_bytes(original)

            # Untracked stray files are flagged.
            stray = libs_dir / "chart.js" / "untracked.js"
            stray.write_bytes(b"stray")
            stray_errors = visual_libs.validate_manifest_and_files(libs_dir)
            self.assertTrue(
                any("untracked file" in err for err in stray_errors),
                f"expected untracked file error, got: {stray_errors}",
            )


if __name__ == "__main__":
    unittest.main()
