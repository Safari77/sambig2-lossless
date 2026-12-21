#!/usr/bin/env bash
# Creates a clean, deterministic source code archive for Mozilla AMO reviewers.
# Contains tracked repository sources from git HEAD plus the exact Cargo.lock
# and SOURCE_DATE_EPOCH used by the reproducible Firefox build.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/.." && pwd)"
OUT_DIR="${1:-$REPO_ROOT/dist}"

export TZ="UTC"
export LC_ALL="C.UTF-8"
export LANG="C.UTF-8"

if [ ! -f "$REPO_ROOT/Cargo.lock" ]; then
  echo "error: Cargo.lock not found at $REPO_ROOT/Cargo.lock (run cargo generate-lockfile first)" >&2
  exit 1
fi

node "$REPO_ROOT/scripts/sync-version.mjs" --check >&2
VERSION="$(node "$REPO_ROOT/scripts/sync-version.mjs" --print)"
SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git -C "$REPO_ROOT" log -1 --format=%ct)}"

if ! [[ "$SOURCE_DATE_EPOCH" =~ ^[0-9]+$ ]]; then
  echo "error: SOURCE_DATE_EPOCH must be a non-negative integer, got '$SOURCE_DATE_EPOCH'" >&2
  exit 1
fi

mkdir -p "$OUT_DIR"
PREFIX="sambig2-lossless-${VERSION}"
OUT_PATH="${OUT_DIR%/}/${PREFIX}-amo-source.tar.gz"

STAGE_DIR="$(mktemp -d)"
trap 'rm -rf "$STAGE_DIR"' EXIT

git -C "$REPO_ROOT" archive --format=tar --prefix="${PREFIX}/" HEAD | tar -xf - -C "$STAGE_DIR"

# Include the exact Cargo.lock and SOURCE_DATE_EPOCH used to build the submitted add-on.
cp "$REPO_ROOT/Cargo.lock" "$STAGE_DIR/${PREFIX}/Cargo.lock"
printf '%s\n' "$SOURCE_DATE_EPOCH" > "$STAGE_DIR/${PREFIX}/SOURCE_DATE_EPOCH"

# Remove large screenshot image not needed for building the extension if present.
rm -f "$STAGE_DIR/${PREFIX}/firefox.webp"

tar \
  --sort=name \
  --mtime="@${SOURCE_DATE_EPOCH}" \
  --owner=0 \
  --group=0 \
  --numeric-owner \
  -C "$STAGE_DIR" \
  -cf - \
  "$PREFIX" | gzip -n -9 > "$OUT_PATH"

echo "$OUT_PATH"
