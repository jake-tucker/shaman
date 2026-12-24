#!/usr/bin/env python3
"""Maintenance tool for Shaman's bundled visual libraries (`crates/shaman-server/assets/visual-libs/`).

Subcommands:
  verify [--upstream]
      Verifies `crates/shaman-server/assets/visual-libs/manifest.json` structure, pinned metadata,
      checked-in asset & licence byte lengths and SHA-256 digests, and ensures
      no untracked stray files sit under `crates/shaman-server/assets/visual-libs/`.
      With `--upstream`, also downloads each library's pinned npm tarball,
      checks its `tarball_bytes` and `tarball_sha256`, and verifies every
      extracted asset and licence file byte-for-byte against the checked-in copy.

  update <library-id> <version> [--tarball-url URL]
      Performs a deliberate update of one declared library in `manifest.json`:
      downloads the official npm release tarball for `<version>`, extracts each
      declared `tarball_path` asset and licence file, updates byte lengths,
      SHA-256 hashes, and version in `manifest.json`, and verifies the result.

Uses Python 3 standard library only so it runs identically on Windows, macOS,
and Linux without extra packages.
"""

from __future__ import annotations

import argparse
import hashlib
import io
import json
import re
import sys
import tarfile
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_LIBS_DIR = REPO_ROOT / "crates" / "shaman-server" / "assets" / "visual-libs"
MANIFEST_FILENAME = "manifest.json"
SUPPORTED_SCHEMA_VERSION = 1

SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
LIBRARY_ID_RE = re.compile(r"^[a-z0-9][a-z0-9._-]{0,63}$")
VERSION_RE = re.compile(r"^[0-9A-Za-z][0-9A-Za-z._+-]{0,63}$")
ALLOWED_KINDS = {"script", "module", "style", "font", "asset"}
ALLOWED_MIME_TYPES = {
    "application/javascript",
    "text/css",
    "text/plain; charset=utf-8",
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/svg+xml",
    "font/woff2",
    "font/woff",
    "font/ttf",
    "application/octet-stream",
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


def npm_tarball_url(package: str, version: str) -> str:
    # Scoped packages like `@scope/pkg` publish at `https://registry.npmjs.org/@scope/pkg/-/pkg-<ver>.tgz`.
    tarball_name = package.split("/")[-1]
    return f"https://registry.npmjs.org/{package}/-/{tarball_name}-{version}.tgz"


def download_bytes(url: str, timeout: int = 60) -> bytes:
    if not is_https_url(url):
        raise ValueError(f"refusing non-HTTPS upstream URL: {url}")
    req = urllib.request.Request(
        url,
        headers={"User-Agent": "shaman-visual-libs-maintainer/1.0"},
    )
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return resp.read()


def extract_tarball_member(tarball_bytes: bytes, member_path: str) -> bytes:
    with tarfile.open(fileobj=io.BytesIO(tarball_bytes), mode="r:gz") as tf:
        try:
            member = tf.getmember(member_path)
        except KeyError as exc:
            raise ValueError(f"tarball does not contain `{member_path}`") from exc
        if not member.isfile():
            raise ValueError(f"tarball member `{member_path}` is not a regular file")
        extracted = tf.extractfile(member)
        if extracted is None:
            raise ValueError(f"could not read tarball member `{member_path}`")
        return extracted.read()


def load_manifest(libs_dir: Path) -> dict[str, Any]:
    manifest_path = libs_dir / MANIFEST_FILENAME
    if not manifest_path.is_file():
        raise ValueError(f"manifest not found at `{manifest_path}`")
    return json.loads(manifest_path.read_text(encoding="utf-8"))


def save_manifest(libs_dir: Path, manifest: dict[str, Any]) -> None:
    manifest_path = libs_dir / MANIFEST_FILENAME
    text = json.dumps(manifest, indent=2, ensure_ascii=False) + "\n"
    manifest_path.write_bytes(text.encode("utf-8"))


def validate_manifest_and_files(
    libs_dir: Path,
    *,
    check_upstream: bool = False,
    fetcher=download_bytes,
) -> list[str]:
    errors: list[str] = []
    try:
        manifest = load_manifest(libs_dir)
    except Exception as exc:
        return [f"failed to load manifest: {exc}"]

    if manifest.get("schema_version") != SUPPORTED_SCHEMA_VERSION:
        errors.append(
            f"unsupported schema_version `{manifest.get('schema_version')}` "
            f"(expected {SUPPORTED_SCHEMA_VERSION})"
        )

    libraries = manifest.get("libraries")
    if not isinstance(libraries, list) or not libraries:
        errors.append("manifest must declare at least one library in `libraries`")
        return errors

    expected_files: set[str] = {MANIFEST_FILENAME}
    seen_ids: set[str] = set()
    seen_keys: set[str] = set()

    for idx, lib in enumerate(libraries):
        prefix = f"libraries[{idx}]"
        if not isinstance(lib, dict):
            errors.append(f"{prefix}: expected object")
            continue

        lib_id = lib.get("id", "")
        if not isinstance(lib_id, str) or not LIBRARY_ID_RE.match(lib_id):
            errors.append(f"{prefix}.id: invalid library id `{lib_id}`")
            continue
        if lib_id in seen_ids:
            errors.append(f"{prefix}.id: duplicate library id `{lib_id}`")
        seen_ids.add(lib_id)

        name = lib.get("name", "")
        if not isinstance(name, str) or not name.strip():
            errors.append(f"{lib_id}: missing non-empty `name`")

        version = lib.get("version", "")
        if not isinstance(version, str) or not VERSION_RE.match(version):
            errors.append(f"{lib_id}: invalid `version` `{version}`")

        homepage = lib.get("homepage", "")
        if not isinstance(homepage, str) or not is_https_url(homepage):
            errors.append(f"{lib_id}: `homepage` must be an HTTPS URL")

        upstream = lib.get("upstream")
        tarball_bytes_data: bytes | None = None
        if not isinstance(upstream, dict):
            errors.append(f"{lib_id}: missing `upstream` object")
        else:
            pkg = upstream.get("package", "")
            tarball_url = upstream.get("tarball_url", "")
            tarball_sha256 = upstream.get("tarball_sha256", "")
            tarball_bytes = upstream.get("tarball_bytes", 0)
            if not isinstance(pkg, str) or not pkg.strip():
                errors.append(f"{lib_id}.upstream.package: must be non-empty")
            if not isinstance(tarball_url, str) or not is_https_url(tarball_url):
                errors.append(f"{lib_id}.upstream.tarball_url: must be an HTTPS URL")
            if not isinstance(tarball_sha256, str) or not SHA256_RE.match(tarball_sha256):
                errors.append(f"{lib_id}.upstream.tarball_sha256: invalid SHA-256 hex")
            if not isinstance(tarball_bytes, int) or tarball_bytes <= 0:
                errors.append(f"{lib_id}.upstream.tarball_bytes: must be a positive integer")

            if check_upstream and isinstance(tarball_url, str) and is_https_url(tarball_url):
                try:
                    tarball_bytes_data = fetcher(tarball_url)
                    if len(tarball_bytes_data) != tarball_bytes:
                        errors.append(
                            f"{lib_id}: upstream tarball length mismatch "
                            f"(manifest={tarball_bytes}, actual={len(tarball_bytes_data)})"
                        )
                    actual_tgz_sha = sha256_hex(tarball_bytes_data)
                    if actual_tgz_sha != tarball_sha256:
                        errors.append(
                            f"{lib_id}: upstream tarball SHA-256 mismatch "
                            f"(manifest={tarball_sha256}, actual={actual_tgz_sha})"
                        )
                except Exception as exc:
                    errors.append(f"{lib_id}: failed to fetch upstream tarball `{tarball_url}`: {exc}")

        lic = lib.get("license")
        if not isinstance(lic, dict):
            errors.append(f"{lib_id}: missing `license` object")
        else:
            spdx = lic.get("spdx", "")
            attribution = lic.get("attribution", "")
            lic_file = lic.get("file", "")
            lic_tarball_path = lic.get("tarball_path", "")
            lic_bytes = lic.get("bytes", 0)
            lic_sha256 = lic.get("sha256", "")
            if not isinstance(spdx, str) or not spdx.strip():
                errors.append(f"{lib_id}.license.spdx: must be non-empty")
            if not isinstance(attribution, str) or not attribution.strip():
                errors.append(f"{lib_id}.license.attribution: must be non-empty")
            if not isinstance(lic_file, str) or not is_safe_rel_path(lic_file) or not lic_file.startswith(f"{lib_id}/"):
                errors.append(f"{lib_id}.license.file: must be a safe path under `{lib_id}/`")
            else:
                expected_files.add(lic_file)
                disk_path = libs_dir / lic_file
                if not disk_path.is_file():
                    errors.append(f"{lib_id}: missing licence file `{lic_file}`")
                else:
                    actual = disk_path.read_bytes()
                    if len(actual) != lic_bytes:
                        errors.append(
                            f"{lib_id}: licence `{lic_file}` byte length mismatch "
                            f"(manifest={lic_bytes}, disk={len(actual)})"
                        )
                    actual_sha = sha256_hex(actual)
                    if actual_sha != lic_sha256:
                        errors.append(
                            f"{lib_id}: licence `{lic_file}` SHA-256 mismatch "
                            f"(manifest={lic_sha256}, disk={actual_sha})"
                        )
                    if tarball_bytes_data is not None and isinstance(lic_tarball_path, str) and lic_tarball_path:
                        try:
                            upstream_lic = extract_tarball_member(tarball_bytes_data, lic_tarball_path)
                            if upstream_lic != actual:
                                errors.append(
                                    f"{lib_id}: checked-in licence `{lic_file}` differs from "
                                    f"upstream `{lic_tarball_path}`"
                                )
                        except Exception as exc:
                            errors.append(f"{lib_id}: upstream licence check failed: {exc}")
            if not isinstance(lic_sha256, str) or not SHA256_RE.match(lic_sha256):
                errors.append(f"{lib_id}.license.sha256: invalid SHA-256 hex")
            if not isinstance(lic_bytes, int) or lic_bytes <= 0:
                errors.append(f"{lib_id}.license.bytes: must be a positive integer")
            if not isinstance(lic_tarball_path, str) or not is_safe_rel_path(lic_tarball_path):
                errors.append(f"{lib_id}.license.tarball_path: invalid relative path")

        assets = lib.get("assets")
        if not isinstance(assets, list) or not assets:
            errors.append(f"{lib_id}: must declare at least one asset in `assets`")
            continue

        lib_asset_keys: set[str] = set()
        for aidx, asset in enumerate(assets):
            aprefix = f"{lib_id}.assets[{aidx}]"
            if not isinstance(asset, dict):
                errors.append(f"{aprefix}: expected object")
                continue
            key = asset.get("key", "")
            rel_file = asset.get("file", "")
            tarball_path = asset.get("tarball_path", "")
            mime_type = asset.get("mime_type", "")
            kind = asset.get("kind", "")
            expected_len = asset.get("bytes", 0)
            expected_sha = asset.get("sha256", "")

            if not isinstance(key, str) or not is_safe_rel_path(key) or not key.startswith(f"libs/{lib_id}/"):
                errors.append(f"{aprefix}.key: must be a safe path under `libs/{lib_id}/`")
            else:
                if key in seen_keys:
                    errors.append(f"{aprefix}.key: duplicate asset key `{key}`")
                seen_keys.add(key)
                lib_asset_keys.add(key)

            if not isinstance(rel_file, str) or not is_safe_rel_path(rel_file) or not rel_file.startswith(f"{lib_id}/"):
                errors.append(f"{aprefix}.file: must be a safe path under `{lib_id}/`")
            else:
                expected_files.add(rel_file)
                disk_path = libs_dir / rel_file
                if not disk_path.is_file():
                    errors.append(f"{aprefix}: missing checked-in asset file `{rel_file}`")
                else:
                    actual = disk_path.read_bytes()
                    if len(actual) != expected_len:
                        errors.append(
                            f"{aprefix}: `{rel_file}` byte length mismatch "
                            f"(manifest={expected_len}, disk={len(actual)})"
                        )
                    actual_sha = sha256_hex(actual)
                    if actual_sha != expected_sha:
                        errors.append(
                            f"{aprefix}: `{rel_file}` SHA-256 mismatch "
                            f"(manifest={expected_sha}, disk={actual_sha})"
                        )
                    if tarball_bytes_data is not None and isinstance(tarball_path, str) and tarball_path:
                        try:
                            upstream_asset = extract_tarball_member(tarball_bytes_data, tarball_path)
                            if upstream_asset != actual:
                                errors.append(
                                    f"{aprefix}: checked-in asset `{rel_file}` differs from "
                                    f"upstream `{tarball_path}`"
                                )
                        except Exception as exc:
                            errors.append(f"{aprefix}: upstream asset check failed: {exc}")

            if not isinstance(tarball_path, str) or not is_safe_rel_path(tarball_path):
                errors.append(f"{aprefix}.tarball_path: invalid relative path")
            if mime_type not in ALLOWED_MIME_TYPES:
                errors.append(f"{aprefix}.mime_type: unsupported MIME type `{mime_type}`")
            if kind not in ALLOWED_KINDS:
                errors.append(f"{aprefix}.kind: unsupported kind `{kind}`")
            if not isinstance(expected_len, int) or expected_len <= 0:
                errors.append(f"{aprefix}.bytes: must be a positive integer")
            if not isinstance(expected_sha, str) or not SHA256_RE.match(expected_sha):
                errors.append(f"{aprefix}.sha256: invalid SHA-256 hex")

        entrypoint = lib.get("entrypoint", "")
        if entrypoint not in lib_asset_keys:
            errors.append(
                f"{lib_id}.entrypoint: `{entrypoint}` does not match any asset key in `{lib_id}`"
            )

        for aidx, asset in enumerate(assets):
            if not isinstance(asset, dict):
                continue
            reqs = asset.get("required_assets", [])
            if not isinstance(reqs, list):
                errors.append(f"{lib_id}.assets[{aidx}].required_assets: expected list")
                continue
            for req in reqs:
                if req not in lib_asset_keys:
                    errors.append(
                        f"{lib_id}.assets[{aidx}].required_assets: unknown companion key `{req}`"
                    )

    # Flag any untracked stray files under crates/shaman-server/assets/visual-libs/.
    for path in sorted(libs_dir.rglob("*")):
        if path.is_file():
            rel = path.relative_to(libs_dir).as_posix()
            if rel not in expected_files:
                errors.append(f"untracked file under `{libs_dir.name}/`: `{rel}`")

    return errors


def update_library(
    libs_dir: Path,
    library_id: str,
    new_version: str,
    *,
    tarball_url_override: str | None = None,
    fetcher=download_bytes,
) -> dict[str, Any]:
    if not VERSION_RE.match(new_version):
        raise ValueError(f"invalid version `{new_version}`")

    manifest = load_manifest(libs_dir)
    libraries = manifest.get("libraries", [])
    target = next((lib for lib in libraries if lib.get("id") == library_id), None)
    if target is None:
        known = ", ".join(lib.get("id", "?") for lib in libraries)
        raise ValueError(f"unknown library `{library_id}` (manifest declares: {known})")

    package = target["upstream"]["package"]
    url = tarball_url_override or npm_tarball_url(package, new_version)
    tarball = fetcher(url)

    target["version"] = new_version
    target["upstream"]["tarball_url"] = url
    target["upstream"]["tarball_bytes"] = len(tarball)
    target["upstream"]["tarball_sha256"] = sha256_hex(tarball)

    # Extract and pin licence notice.
    lic = target["license"]
    lic_bytes = extract_tarball_member(tarball, lic["tarball_path"])
    lic_dest = libs_dir / lic["file"]
    lic_dest.parent.mkdir(parents=True, exist_ok=True)
    lic_dest.write_bytes(lic_bytes)
    lic["bytes"] = len(lic_bytes)
    lic["sha256"] = sha256_hex(lic_bytes)

    # Extract and pin every declared asset.
    for asset in target["assets"]:
        asset_bytes = extract_tarball_member(tarball, asset["tarball_path"])
        dest = libs_dir / asset["file"]
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(asset_bytes)
        asset["bytes"] = len(asset_bytes)
        asset["sha256"] = sha256_hex(asset_bytes)

    save_manifest(libs_dir, manifest)

    errors = validate_manifest_and_files(libs_dir, check_upstream=False)
    if errors:
        raise ValueError("post-update verification failed:\n  - " + "\n  - ".join(errors))
    return target


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Verify and deliberately update Shaman's bundled visual libraries."
    )
    parser.add_argument(
        "--libs-dir",
        type=Path,
        default=DEFAULT_LIBS_DIR,
        help="Path to the bundled visual libraries directory (default: crates/shaman-server/assets/visual-libs).",
    )
    sub = parser.add_subparsers(dest="command", required=True)

    verify_p = sub.add_parser(
        "verify",
        help="Verify manifest schema, checked-in files, SHA-256 digests, and licences.",
    )
    verify_p.add_argument(
        "--upstream",
        action="store_true",
        help="Also fetch pinned upstream tarballs and verify every file byte-for-byte.",
    )

    update_p = sub.add_parser(
        "update",
        help="Fetch a deliberate new version of a declared library and update manifest hashes.",
    )
    update_p.add_argument("library_id", help="Library id in manifest.json (e.g. chart.js).")
    update_p.add_argument("version", help="Exact upstream version to pin (e.g. 4.6.3).")
    update_p.add_argument(
        "--tarball-url",
        default=None,
        help="Optional explicit HTTPS tarball URL override.",
    )

    args = parser.parse_args(argv)
    libs_dir: Path = args.libs_dir

    if args.command == "verify":
        errors = validate_manifest_and_files(libs_dir, check_upstream=args.upstream)
        if errors:
            print("Bundled visual library verification FAILED:", file=sys.stderr)
            for err in errors:
                print(f"  - {err}", file=sys.stderr)
            return 1
        manifest = load_manifest(libs_dir)
        mode = "local + upstream" if args.upstream else "local"
        summary = ", ".join(
            f"{lib['id']}@{lib['version']} ({len(lib['assets'])} asset(s))"
            for lib in manifest["libraries"]
        )
        print(f"Verified bundled visual libraries ({mode}): {summary}")
        return 0

    if args.command == "update":
        try:
            updated = update_library(
                libs_dir,
                args.library_id,
                args.version,
                tarball_url_override=args.tarball_url,
            )
        except (ValueError, urllib.error.URLError, tarfile.TarError, OSError) as exc:
            print(f"Error updating `{args.library_id}`: {exc}", file=sys.stderr)
            return 1
        print(
            f"Updated {updated['id']} to {updated['version']} "
            f"(tarball sha256={updated['upstream']['tarball_sha256']})"
        )
        for asset in updated["assets"]:
            print(f"  - {asset['key']} ({asset['bytes']} bytes, sha256={asset['sha256']})")
        return 0

    return 2


if __name__ == "__main__":
    raise SystemExit(main())
