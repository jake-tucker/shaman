#!/usr/bin/env python3
"""Maintenance and verification tool for Shaman's reviewed visual guide snapshots
(`crates/shaman-server/assets/visual-guides/`).

Subcommands:
  verify
      Verifies `crates/shaman-server/assets/visual-guides/manifest.json` structure, pinned metadata,
      LF-only checked-in snapshot byte lengths and SHA-256 digests, absence of
      stray files under `crates/shaman-server/assets/visual-guides/`, absence of worked fenced code
      blocks, and 1-for-1 alignment of per-library topics with
      `crates/shaman-server/assets/visual-libs/manifest.json`.

  stamp
      Normalizes checked-in guide Markdown files to LF line endings and updates
      each declared `bytes` and `sha256` field in `manifest.json`, then runs
      `verify`. Intended for deliberate maintainer updates after reviewing guide
      changes alongside library upgrades.

Uses Python 3 standard library only so it runs identically on Windows, macOS,
and Linux without extra packages.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
import urllib.parse
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_GUIDES_DIR = REPO_ROOT / "crates" / "shaman-server" / "assets" / "visual-guides"
DEFAULT_LIBS_DIR = REPO_ROOT / "crates" / "shaman-server" / "assets" / "visual-libs"
MANIFEST_FILENAME = "manifest.json"
SUPPORTED_SCHEMA_VERSION = 1

SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
TOPIC_ID_RE = re.compile(r"^[a-z0-9][a-z0-9._-]{0,63}$")
ALLOWED_CATEGORIES = {"diagrams", "authoring", "runtime", "workflow", "libraries"}
ALLOWED_SOURCE_KINDS = {
    "shaman_original",
    "original_from_public_api",
    "official_skill",
    "official_llm_docs",
    "official_library_docs",
}


def sha256_hex(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def is_safe_rel_path(path: str) -> bool:
    if not path or path.startswith(("/", "\\")) or "\\" in path or "\x00" in path or ":" in path:
        return False
    parts = path.split("/")
    return all(part not in ("", ".", "..") for part in parts)


def is_https_url(url: str) -> bool:
    parsed = urllib.parse.urlparse(url)
    return parsed.scheme == "https" and bool(parsed.netloc)


def load_json(path: Path) -> dict[str, Any]:
    if not path.is_file():
        raise ValueError(f"file not found at `{path}`")
    return json.loads(path.read_text(encoding="utf-8"))


def save_manifest(guides_dir: Path, manifest: dict[str, Any]) -> None:
    manifest_path = guides_dir / MANIFEST_FILENAME
    text = json.dumps(manifest, indent=2, ensure_ascii=False) + "\n"
    manifest_path.write_bytes(text.encode("utf-8"))


def normalize_lf(path: Path) -> bytes:
    raw = path.read_bytes()
    normalized = raw.replace(b"\r\n", b"\n")
    if normalized != raw:
        path.write_bytes(normalized)
    return normalized


def validate_manifest_and_files(
    guides_dir: Path,
    *,
    libs_dir: Path | None = DEFAULT_LIBS_DIR,
) -> list[str]:
    errors: list[str] = []
    try:
        manifest = load_json(guides_dir / MANIFEST_FILENAME)
    except Exception as exc:
        return [f"failed to load manifest: {exc}"]

    if manifest.get("schema_version") != SUPPORTED_SCHEMA_VERSION:
        errors.append(
            f"unsupported schema_version `{manifest.get('schema_version')}` "
            f"(expected {SUPPORTED_SCHEMA_VERSION})"
        )

    expected_files: set[str] = {MANIFEST_FILENAME}

    notices = manifest.get("notices")
    if not isinstance(notices, dict):
        errors.append("manifest must declare a `notices` object")
    else:
        n_file = notices.get("file", "")
        n_bytes = notices.get("bytes", 0)
        n_sha = notices.get("sha256", "")
        if not isinstance(n_file, str) or not is_safe_rel_path(n_file):
            errors.append(f"notices.file: invalid relative path `{n_file}`")
        else:
            expected_files.add(n_file)
            full = guides_dir / n_file
            if not full.is_file():
                errors.append(f"notices: missing file `{n_file}`")
            else:
                data = full.read_bytes()
                if b"\r" in data:
                    errors.append(f"notices `{n_file}` contains CR bytes; expected LF-only")
                if len(data) != n_bytes:
                    errors.append(
                        f"notices `{n_file}` length mismatch (manifest={n_bytes}, actual={len(data)})"
                    )
                actual_sha = sha256_hex(data)
                if not isinstance(n_sha, str) or not SHA256_RE.match(n_sha) or actual_sha != n_sha:
                    errors.append(
                        f"notices `{n_file}` SHA-256 mismatch (manifest={n_sha}, actual={actual_sha})"
                    )

    topics = manifest.get("topics")
    if not isinstance(topics, list) or not topics:
        errors.append("manifest must declare at least one topic in `topics`")
        return errors

    libs_by_id: dict[str, dict[str, Any]] = {}
    if libs_dir is not None:
        try:
            libs_manifest = load_json(libs_dir / MANIFEST_FILENAME)
            for lib in libs_manifest.get("libraries", []):
                if isinstance(lib, dict) and isinstance(lib.get("id"), str):
                    libs_by_id[lib["id"]] = lib
        except Exception as exc:
            errors.append(f"failed to load visual-libs manifest for cross-check: {exc}")

    seen_ids: set[str] = set()
    seen_lookup_keys: set[str] = set()
    covered_libs: set[str] = set()

    for idx, topic in enumerate(topics):
        prefix = f"topics[{idx}]"
        if not isinstance(topic, dict):
            errors.append(f"{prefix}: expected object")
            continue

        topic_id = topic.get("id", "")
        if not isinstance(topic_id, str) or not TOPIC_ID_RE.match(topic_id):
            errors.append(f"{prefix}.id: invalid topic id `{topic_id}`")
            continue
        if topic_id in seen_ids:
            errors.append(f"{prefix}.id: duplicate topic id `{topic_id}`")
        seen_ids.add(topic_id)

        key_lower = topic_id.lower()
        if key_lower in seen_lookup_keys:
            errors.append(f"{topic_id}: topic id collides with another id or alias")
        seen_lookup_keys.add(key_lower)

        for field in ("title", "summary"):
            val = topic.get(field, "")
            if not isinstance(val, str) or not val.strip():
                errors.append(f"{topic_id}.{field}: must be non-empty string")

        category = topic.get("category", "")
        if category not in ALLOWED_CATEGORIES:
            errors.append(f"{topic_id}.category: invalid category `{category}`")

        if not isinstance(topic.get("requires_html_authoring"), bool):
            errors.append(f"{topic_id}.requires_html_authoring: must be boolean")

        aliases = topic.get("aliases", [])
        if not isinstance(aliases, list):
            errors.append(f"{topic_id}.aliases: must be list")
        else:
            for alias in aliases:
                if not isinstance(alias, str) or not TOPIC_ID_RE.match(alias):
                    errors.append(f"{topic_id}.aliases: invalid alias `{alias}`")
                    continue
                alias_lower = alias.lower()
                if alias_lower in seen_lookup_keys:
                    errors.append(f"{topic_id}.aliases: duplicate alias/id `{alias}`")
                seen_lookup_keys.add(alias_lower)

        rel_file = topic.get("file", "")
        expected_bytes = topic.get("bytes", 0)
        expected_sha = topic.get("sha256", "")
        if not isinstance(rel_file, str) or not is_safe_rel_path(rel_file):
            errors.append(f"{topic_id}.file: invalid relative path `{rel_file}`")
        else:
            expected_files.add(rel_file)
            full = guides_dir / rel_file
            if not full.is_file():
                errors.append(f"{topic_id}: missing file `{rel_file}`")
            else:
                data = full.read_bytes()
                if b"\r" in data:
                    errors.append(f"{topic_id}: `{rel_file}` contains CR bytes; expected LF-only")
                if len(data) != expected_bytes:
                    errors.append(
                        f"{topic_id}: `{rel_file}` length mismatch "
                        f"(manifest={expected_bytes}, actual={len(data)})"
                    )
                actual_sha = sha256_hex(data)
                if (
                    not isinstance(expected_sha, str)
                    or not SHA256_RE.match(expected_sha)
                    or actual_sha != expected_sha
                ):
                    errors.append(
                        f"{topic_id}: `{rel_file}` SHA-256 mismatch "
                        f"(manifest={expected_sha}, actual={actual_sha})"
                    )
                try:
                    text = data.decode("utf-8")
                except UnicodeDecodeError as exc:
                    errors.append(f"{topic_id}: `{rel_file}` is not valid UTF-8: {exc}")
                else:
                    if not text.strip():
                        errors.append(f"{topic_id}: `{rel_file}` is empty")
                    if "```" in text:
                        errors.append(
                            f"{topic_id}: `{rel_file}` contains a fenced code block "
                            "(built-in guides must omit worked examples per #1211/#1236)"
                        )

        prov = topic.get("provenance")
        if not isinstance(prov, dict):
            errors.append(f"{topic_id}.provenance: must be object")
        else:
            source_kind = prov.get("source_kind")
            if source_kind not in ALLOWED_SOURCE_KINDS:
                errors.append(
                    f"{topic_id}.provenance.source_kind: invalid `{source_kind}`"
                )
            for field in ("review_notes", "license_spdx", "attribution"):
                val = prov.get(field, "")
                if not isinstance(val, str) or not val.strip():
                    errors.append(f"{topic_id}.provenance.{field}: must be non-empty string")
            if "upstream_url" in prov:
                if not isinstance(prov["upstream_url"], str) or not is_https_url(
                    prov["upstream_url"]
                ):
                    errors.append(f"{topic_id}.provenance.upstream_url: must be HTTPS URL")
            if "upstream_sha256" in prov:
                if not isinstance(prov["upstream_sha256"], str) or not SHA256_RE.match(
                    prov["upstream_sha256"]
                ):
                    errors.append(f"{topic_id}.provenance.upstream_sha256: invalid SHA-256 hex")
            requires_source_doc = source_kind in {
                "official_skill",
                "official_llm_docs",
                "official_library_docs",
            }
            if requires_source_doc or "source_doc_url" in prov:
                val = prov.get("source_doc_url", "")
                if not isinstance(val, str) or not is_https_url(val):
                    errors.append(
                        f"{topic_id}.provenance.source_doc_url: must be an HTTPS URL "
                        f"for source_kind `{source_kind}`"
                    )
            if requires_source_doc or "source_doc_revision" in prov:
                val = prov.get("source_doc_revision", "")
                if not isinstance(val, str) or not val.strip():
                    errors.append(
                        f"{topic_id}.provenance.source_doc_revision: must be non-empty "
                        f"for source_kind `{source_kind}`"
                    )
            if requires_source_doc or "source_doc_sha256" in prov:
                val = prov.get("source_doc_sha256", "")
                if not isinstance(val, str) or not SHA256_RE.match(val):
                    errors.append(
                        f"{topic_id}.provenance.source_doc_sha256: invalid SHA-256 hex "
                        f"for source_kind `{source_kind}`"
                    )

        lib_pin = topic.get("library")
        if lib_pin is not None:
            if not isinstance(lib_pin, dict):
                errors.append(f"{topic_id}.library: must be object when present")
            else:
                lib_id = lib_pin.get("id", "")
                lib_ver = lib_pin.get("version", "")
                if not isinstance(lib_id, str) or not lib_id:
                    errors.append(f"{topic_id}.library.id: must be non-empty string")
                elif lib_id in covered_libs:
                    errors.append(f"{topic_id}.library.id: duplicate library topic for `{lib_id}`")
                else:
                    covered_libs.add(lib_id)
                if libs_by_id:
                    lib_spec = libs_by_id.get(lib_id)
                    if lib_spec is None:
                        errors.append(
                            f"{topic_id}.library.id: `{lib_id}` not found in visual-libs manifest"
                        )
                    else:
                        if lib_spec["version"] != lib_ver:
                            errors.append(
                                f"{topic_id}.library.version: `{lib_ver}` does not match "
                                f"visual-libs `{lib_spec['version']}` (review guide on upgrade)"
                            )
                        if isinstance(prov, dict):
                            if prov.get("upstream_sha256") != lib_spec["upstream"]["tarball_sha256"]:
                                errors.append(
                                    f"{topic_id}.provenance.upstream_sha256 does not match "
                                    "visual-libs tarball_sha256"
                                )
                            if prov.get("license_spdx") != lib_spec["license"]["spdx"]:
                                errors.append(
                                    f"{topic_id}.provenance.license_spdx does not match visual-libs"
                                )
                            if prov.get("attribution") != lib_spec["license"]["attribution"]:
                                errors.append(
                                    f"{topic_id}.provenance.attribution does not match visual-libs"
                                )

    if libs_by_id:
        missing_libs = sorted(set(libs_by_id.keys()) - covered_libs)
        if missing_libs:
            errors.append(
                f"bundled libraries missing dedicated guide topics: {', '.join(missing_libs)}"
            )

    actual_files = {
        path.relative_to(guides_dir).as_posix()
        for path in guides_dir.rglob("*")
        if path.is_file()
    }
    stray = sorted(actual_files - expected_files)
    if stray:
        errors.append(f"untracked stray files under {guides_dir}: {', '.join(stray)}")

    return errors


def stamp_manifest(guides_dir: Path, *, libs_dir: Path | None = DEFAULT_LIBS_DIR) -> None:
    manifest = load_json(guides_dir / MANIFEST_FILENAME)
    notices = manifest.get("notices")
    if isinstance(notices, dict) and isinstance(notices.get("file"), str):
        data = normalize_lf(guides_dir / notices["file"])
        notices["bytes"] = len(data)
        notices["sha256"] = sha256_hex(data)
    for topic in manifest.get("topics", []):
        if isinstance(topic, dict) and isinstance(topic.get("file"), str):
            data = normalize_lf(guides_dir / topic["file"])
            topic["bytes"] = len(data)
            topic["sha256"] = sha256_hex(data)
    save_manifest(guides_dir, manifest)
    errors = validate_manifest_and_files(guides_dir, libs_dir=libs_dir)
    if errors:
        raise ValueError("stamped manifest failed verification:\n  - " + "\n  - ".join(errors))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Verify or stamp Shaman's reviewed visual guide snapshots."
    )
    parser.add_argument(
        "--guides-dir",
        type=Path,
        default=DEFAULT_GUIDES_DIR,
        help="Path to crates/shaman-server/assets/visual-guides directory",
    )
    parser.add_argument(
        "--libs-dir",
        type=Path,
        default=DEFAULT_LIBS_DIR,
        help="Path to crates/shaman-server/assets/visual-libs directory for version/hash cross-checks",
    )
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("verify", help="Verify manifest, hashes, notices, and library alignment")
    sub.add_parser("stamp", help="Normalize LF, update byte lengths & SHA-256 pins, and verify")

    args = parser.parse_args(argv)
    if args.command == "verify":
        errors = validate_manifest_and_files(args.guides_dir, libs_dir=args.libs_dir)
        if errors:
            for err in errors:
                print(f"ERROR: {err}", file=sys.stderr)
            return 1
        manifest = load_json(args.guides_dir / MANIFEST_FILENAME)
        print(
            f"Verified {len(manifest['topics'])} visual guide snapshots and notices in "
            f"{args.guides_dir}."
        )
        return 0
    if args.command == "stamp":
        try:
            stamp_manifest(args.guides_dir, libs_dir=args.libs_dir)
        except Exception as exc:
            print(f"ERROR: {exc}", file=sys.stderr)
            return 1
        print(f"Stamped and verified visual guide manifest in {args.guides_dir}.")
        return 0
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
