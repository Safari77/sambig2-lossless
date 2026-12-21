#!/usr/bin/env python3
"""Deterministically packages a built Firefox MV3 directory into a web-ext-named .zip."""

from __future__ import annotations

import argparse
import datetime
import json
import os
import re
import sys
import zipfile
from pathlib import Path

DOS_MIN_EPOCH = int(datetime.datetime(1980, 1, 1, 0, 0, 0, tzinfo=datetime.timezone.utc).timestamp())


def safe_web_ext_slug(name: str) -> str:
    """Match web-ext's safeFileName slugging for manifest.json name."""
    slug = re.sub(r"[^a-z0-9.-]+", "_", name.lower()).strip("_")
    if not slug:
        raise ValueError("manifest.json name produced an empty filename slug")
    return slug


def parse_dos_datetime(epoch: int) -> tuple[int, int, int, int, int, int]:
    """Convert Unix epoch seconds into a UTC ZIP DOS timestamp tuple."""
    clamped = max(epoch, DOS_MIN_EPOCH)
    dt = datetime.datetime.fromtimestamp(clamped, tz=datetime.timezone.utc)
    # DOS timestamps store 2-second precision; round down explicitly for clarity.
    return (dt.year, dt.month, dt.day, dt.hour, dt.minute, dt.second - (dt.second % 2))


def collect_files(source_dir: Path) -> list[tuple[str, Path]]:
    """Collect all regular files under source_dir sorted by POSIX relative path."""
    entries: list[tuple[str, Path]] = []
    for root, dirs, files in os.walk(source_dir, followlinks=False):
        dirs.sort()
        files.sort()
        root_path = Path(root)
        for dirname in dirs:
            if (root_path / dirname).is_symlink():
                raise ValueError(f"Refusing to package symlink directory: {root_path / dirname}")
        for filename in files:
            full_path = root_path / filename
            if full_path.is_symlink():
                raise ValueError(f"Refusing to package symlink file: {full_path}")
            rel_posix = full_path.relative_to(source_dir).as_posix()
            entries.append((rel_posix, full_path))
    entries.sort(key=lambda item: item[0])
    return entries


def build_deterministic_zip(
    source_dir: Path,
    artifacts_dir: Path,
    source_date_epoch: int,
    expected_version: str | None,
) -> Path:
    manifest_path = source_dir / "manifest.json"
    if not manifest_path.is_file():
        raise FileNotFoundError(f"Missing manifest.json in {source_dir}")

    manifest_data = json.loads(manifest_path.read_text(encoding="utf-8"))
    if not isinstance(manifest_data, dict):
        raise ValueError("manifest.json must be a JSON object")

    name = manifest_data.get("name")
    version = manifest_data.get("version")
    if not isinstance(name, str) or not name:
        raise ValueError("manifest.json missing non-empty string 'name'")
    if not isinstance(version, str) or not version:
        raise ValueError("manifest.json missing non-empty string 'version'")
    if expected_version is not None and version != expected_version:
        raise ValueError(
            f"manifest.json version ({version}) does not match expected version ({expected_version})"
        )

    slug = safe_web_ext_slug(name)
    artifacts_dir.mkdir(parents=True, exist_ok=True)
    out_path = artifacts_dir / f"{slug}-{version}.zip"
    tmp_path = artifacts_dir / f".{slug}-{version}.zip.tmp"

    dos_time = parse_dos_datetime(source_date_epoch)
    entries = collect_files(source_dir)

    try:
        with zipfile.ZipFile(tmp_path, mode="w", compression=zipfile.ZIP_DEFLATED) as zf:
            for rel_posix, full_path in entries:
                info = zipfile.ZipInfo(filename=rel_posix, date_time=dos_time)
                info.compress_type = zipfile.ZIP_DEFLATED
                info.create_system = 3  # Unix
                info.external_attr = 0o100644 << 16
                info.extra = b""
                info.comment = b""
                zf.writestr(
                    info,
                    full_path.read_bytes(),
                    compress_type=zipfile.ZIP_DEFLATED,
                    compresslevel=9,
                )
        os.replace(tmp_path, out_path)
    finally:
        if tmp_path.exists():
            tmp_path.unlink()

    return out_path


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Package a built Firefox MV3 directory into a bit-reproducible .zip."
    )
    parser.add_argument(
        "--source-dir",
        type=Path,
        default=Path("extension/.output/firefox-mv3"),
        help="Built Firefox MV3 directory (default: extension/.output/firefox-mv3)",
    )
    parser.add_argument(
        "--artifacts-dir",
        type=Path,
        default=Path("extension/.output/artifacts"),
        help="Output artifacts directory (default: extension/.output/artifacts)",
    )
    parser.add_argument(
        "--source-date-epoch",
        type=int,
        default=None,
        help="Unix timestamp for deterministic ZIP entry mtimes (defaults to SOURCE_DATE_EPOCH env)",
    )
    parser.add_argument(
        "--expected-version",
        type=str,
        default=None,
        help="Optional expected manifest.json version to assert",
    )
    args = parser.parse_args()

    epoch: int | None = args.source_date_epoch
    if epoch is None:
        env_epoch = os.environ.get("SOURCE_DATE_EPOCH")
        if env_epoch is None or not env_epoch.strip().isdigit():
            print(
                "error: --source-date-epoch or numeric SOURCE_DATE_EPOCH env var is required",
                file=sys.stderr,
            )
            return 2
        epoch = int(env_epoch.strip())

    out_path = build_deterministic_zip(
        source_dir=args.source_dir.resolve(),
        artifacts_dir=args.artifacts_dir.resolve(),
        source_date_epoch=epoch,
        expected_version=args.expected_version,
    )
    print(out_path)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
