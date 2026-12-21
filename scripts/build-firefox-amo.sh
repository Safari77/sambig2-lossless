#!/usr/bin/env bash
# Reproducible Firefox MV3 build script for AMO reviewers and CI (Ubuntu 24.04 ARM64).
# Compiles crates/sambig2-pdf-wasm with pinned Rust/wasm-pack + remapped paths,
# builds extension/.output/firefox-mv3 with frozen pnpm lockfile, and creates a
# deterministic web-ext-named .zip archive using SOURCE_DATE_EPOCH.

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "$SCRIPT_DIR/.." && pwd)"
EXT_DIR="$REPO_ROOT/extension"

# Pinned toolchain versions matching .github/workflows/firefox-amo-reproducible.yml and AMO_BUILD.md.
PINNED_RUST_VERSION="1.100.1"
PINNED_WASM_PACK_VERSION="0.15.1"
PINNED_PNPM_VERSION="12.29.0"

export TZ="UTC"
export LC_ALL="C.UTF-8"
export LANG="C.UTF-8"
export CARGO_INCREMENTAL="0"
export RUSTUP_TOOLCHAIN="${RUSTUP_TOOLCHAIN:-$PINNED_RUST_VERSION}"

# Resolve SOURCE_DATE_EPOCH from env, bundled SOURCE_DATE_EPOCH file, or git HEAD commit time.
if [ -z "${SOURCE_DATE_EPOCH:-}" ]; then
  if [ -f "$REPO_ROOT/SOURCE_DATE_EPOCH" ]; then
    SOURCE_DATE_EPOCH="$(tr -d '[:space:]' < "$REPO_ROOT/SOURCE_DATE_EPOCH")"
  elif command -v git >/dev/null 2>&1 && git -C "$REPO_ROOT" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    SOURCE_DATE_EPOCH="$(git -C "$REPO_ROOT" log -1 --format=%ct)"
  else
    echo "error: SOURCE_DATE_EPOCH is unset, no SOURCE_DATE_EPOCH file found, and not inside a git repo" >&2
    exit 1
  fi
fi

if ! [[ "$SOURCE_DATE_EPOCH" =~ ^[0-9]+$ ]]; then
  echo "error: SOURCE_DATE_EPOCH must be a non-negative integer, got '$SOURCE_DATE_EPOCH'" >&2
  exit 1
fi
export SOURCE_DATE_EPOCH

for tool in rustc cargo wasm-pack node pnpm python3; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    echo "error: required tool '$tool' was not found on PATH" >&2
    exit 1
  fi
done

if [ ! -f "$REPO_ROOT/Cargo.lock" ]; then
  echo "error: Cargo.lock is required for a reproducible locked build" >&2
  exit 1
fi

# Verify version alignment across Cargo.toml, extension/package.json, and extension/wxt.config.ts.
node "$REPO_ROOT/scripts/sync-version.mjs" --check
EXPECTED_VERSION="$(node "$REPO_ROOT/scripts/sync-version.mjs" --print)"

RUSTC_VER="$(rustc --version)"
WASM_PACK_VER="$(wasm-pack --version)"
NODE_VER="$(node --version)"
PNPM_VER="$(pnpm --version)"

echo "[amo-build] arch=$(uname -m) version=$EXPECTED_VERSION SOURCE_DATE_EPOCH=$SOURCE_DATE_EPOCH"
echo "[amo-build] $RUSTC_VER"
echo "[amo-build] $WASM_PACK_VER"
echo "[amo-build] node $NODE_VER | pnpm $PNPM_VER"

check_pinned_version() {
  local label="$1"
  local actual="$2"
  local expected="$3"
  if [[ "$actual" != *"$expected"* ]]; then
    if [ "${STRICT_TOOLCHAINS:-0}" = "1" ]; then
      echo "error: $label version mismatch (expected $expected, got '$actual')" >&2
      exit 1
    else
      echo "warning: $label version differs from pinned $expected (got '$actual'); binary hash may differ" >&2
    fi
  fi
}

check_pinned_version "rustc" "$RUSTC_VER" "$PINNED_RUST_VERSION"
check_pinned_version "wasm-pack" "$WASM_PACK_VER" "$PINNED_WASM_PACK_VERSION"
check_pinned_version "pnpm" "$PNPM_VER" "$PINNED_PNPM_VERSION"

# Clean previous generated outputs so stale files cannot leak into the build.
rm -rf \
  "$EXT_DIR/src/wasm" \
  "$EXT_DIR/.wxt" \
  "$EXT_DIR/.output/firefox-mv3" \
  "$EXT_DIR/.output/artifacts"

# Remap workspace, Cargo registry, and Rustup sysroot paths so the compiled .wasm binary
# is independent of checkout path and user home directory.
CARGO_HOME_DIR="${CARGO_HOME:-$HOME/.cargo}"
RUSTUP_HOME_DIR="${RUSTUP_HOME:-$HOME/.rustup}"
unset RUSTFLAGS || true
export CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS="-C target-feature=+simd128 --remap-path-prefix=${REPO_ROOT}=/src --remap-path-prefix=${CARGO_HOME_DIR}=/cargo --remap-path-prefix=${RUSTUP_HOME_DIR}=/rustup"

echo "[amo-build] compiling crates/sambig2-pdf-wasm (locked, wasm-release, SIMD128)..."
wasm-pack build "$REPO_ROOT/crates/sambig2-pdf-wasm" \
  --target web \
  --profile wasm-release \
  --no-opt \
  --no-gitignore \
  --out-dir ../../extension/src/wasm \
  -- --locked

echo "[amo-build] building Firefox MV3 extension via WXT..."
(
  cd "$EXT_DIR"
  export pnpm_config_ignore_scripts=true
  export pnpm_config_enable_pre_post_scripts=false
  export pnpm_config_manage_package_manager_versions=false
  export PNPM_DISABLE_SELF_UPDATE_CHECK=true
  if [ "${SKIP_PNPM_INSTALL:-0}" != "1" ]; then
    pnpm install --frozen-lockfile
  fi
  export pnpm_config_verify_deps_before_run=false
  pnpm run build:firefox
)

echo "[amo-build] packaging deterministic Firefox .zip..."
ZIP_PATH="$(python3 "$REPO_ROOT/scripts/package-firefox-zip.py" \
  --source-dir "$EXT_DIR/.output/firefox-mv3" \
  --artifacts-dir "$EXT_DIR/.output/artifacts" \
  --source-date-epoch "$SOURCE_DATE_EPOCH" \
  --expected-version "$EXPECTED_VERSION")"

# Verify critical Firefox MV3 invariants on the built output.
node -e '
  const assert = require("node:assert/strict");
  const fs = require("node:fs");
  const path = require("node:path");

  const expectedVersion = process.argv[1];
  const firefoxDir = process.argv[2];
  const manifest = JSON.parse(fs.readFileSync(path.join(firefoxDir, "manifest.json"), "utf8"));

  assert.equal(manifest.manifest_version, 3);
  assert.equal(manifest.version, expectedVersion, "Firefox manifest version mismatch");
  assert.equal(manifest.browser_specific_settings?.gecko?.id, "sambig2-lossless@safari77.github.io");
  assert.match(manifest.content_security_policy?.extension_pages ?? "", /\x27wasm-unsafe-eval\x27/);
  assert.equal(manifest.side_panel, undefined, "Firefox leaked side_panel");
  assert.ok(manifest.sidebar_action?.default_panel, "Firefox missing sidebar_action");

  const assets = fs.readdirSync(path.join(firefoxDir, "assets"));
  assert.ok(assets.some((f) => f.endsWith(".wasm")), "missing static .wasm asset");
  assert.ok(assets.some((f) => f.startsWith("jbig2.worker-") && f.endsWith(".js")), "missing worker js");
' "$EXPECTED_VERSION" "$EXT_DIR/.output/firefox-mv3"

echo "[amo-build] built: $ZIP_PATH"
if command -v sha256sum >/dev/null 2>&1; then
  sha256sum "$ZIP_PATH"
fi
