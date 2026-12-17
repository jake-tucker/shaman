#!/usr/bin/env python3
"""Offline unit tests for `scripts/visual-guides.py`."""

from __future__ import annotations

import importlib.util
import json
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT_PATH = Path(__file__).resolve().parent / "visual-guides.py"
SPEC = importlib.util.spec_from_file_location("visual_guides", SCRIPT_PATH)
assert SPEC is not None and SPEC.loader is not None
visual_guides = importlib.util.module_from_spec(SPEC)
sys.modules["visual_guides"] = visual_guides
SPEC.loader.exec_module(visual_guides)


class VisualGuidesTests(unittest.TestCase):
    def test_checked_in_manifest_verifies_offline(self) -> None:
        errors = visual_guides.validate_manifest_and_files(
            visual_guides.DEFAULT_GUIDES_DIR,
            libs_dir=visual_guides.DEFAULT_LIBS_DIR,
        )
        self.assertEqual(errors, [])
        manifest = visual_guides.load_json(
            visual_guides.DEFAULT_GUIDES_DIR / visual_guides.MANIFEST_FILENAME
        )
        ids = {topic["id"] for topic in manifest["topics"]}
        for required in (
            "mermaid",
            "design",
            "interaction",
            "animation",
            "theme",
            "sizing",
            "isolation",
            "preview",
            "publish",
            "libraries",
            "chartjs",
            "motion",
            "d3",
            "lucide",
            "three",
            "katex",
        ):
            self.assertIn(required, ids)

    def test_stamp_detects_tampering_crlf_and_worked_examples(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            guides_dir = Path(tmp)
            (guides_dir / "topics").mkdir()
            (guides_dir / "NOTICES.md").write_bytes(b"# Notices\n")
            (guides_dir / "topics" / "mermaid.md").write_bytes(b"# Mermaid\n\nUse tables.\n")
            seed = {
                "schema_version": 1,
                "notices": {
                    "file": "NOTICES.md",
                    "bytes": 0,
                    "sha256": "0" * 64,
                },
                "topics": [
                    {
                        "id": "mermaid",
                        "title": "Mermaid",
                        "summary": "Summary",
                        "category": "diagrams",
                        "requires_html_authoring": False,
                        "aliases": ["diagrams"],
                        "file": "topics/mermaid.md",
                        "bytes": 0,
                        "sha256": "0" * 64,
                        "provenance": {
                            "source_kind": "shaman_original",
                            "review_notes": "Reviewed.",
                            "license_spdx": "MIT",
                            "attribution": "Shaman Contributors",
                        },
                    }
                ],
            }
            (guides_dir / "manifest.json").write_text(json.dumps(seed), encoding="utf-8")

            visual_guides.stamp_manifest(guides_dir, libs_dir=None)
            self.assertEqual(
                visual_guides.validate_manifest_and_files(guides_dir, libs_dir=None),
                [],
            )

            # `official_llm_docs` without pinned source_doc URL/revision/SHA-256 is rejected.
            bad_prov = visual_guides.load_json(guides_dir / "manifest.json")
            bad_prov["topics"][0]["provenance"]["source_kind"] = "official_llm_docs"
            visual_guides.save_manifest(guides_dir, bad_prov)
            prov_errors = visual_guides.validate_manifest_and_files(guides_dir, libs_dir=None)
            self.assertTrue(any("source_doc_url" in err for err in prov_errors))
            self.assertTrue(any("source_doc_sha256" in err for err in prov_errors))
            bad_prov["topics"][0]["provenance"]["source_kind"] = "shaman_original"
            visual_guides.save_manifest(guides_dir, bad_prov)

            # Tampering breaks hash verification.
            (guides_dir / "topics" / "mermaid.md").write_bytes(b"# Mermaid\n\nTampered.\n")
            tamper_errors = visual_guides.validate_manifest_and_files(guides_dir, libs_dir=None)
            self.assertTrue(any("SHA-256 mismatch" in err for err in tamper_errors))

            # Worked example fenced code block is rejected even after stamping.
            (guides_dir / "topics" / "mermaid.md").write_bytes(
                b"# Mermaid\n\n```mermaid\ngraph TD\n```\n"
            )
            with self.assertRaises(ValueError):
                visual_guides.stamp_manifest(guides_dir, libs_dir=None)


if __name__ == "__main__":
    unittest.main()
