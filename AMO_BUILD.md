# Reproducible Firefox AMO Build Instructions

This document describes how to reproduce the exact Firefox MV3 extension package
(`sambig2_lossless_jbig2_pdf_a-2b-<version>.zip`) submitted to addons.mozilla.org (AMO)
from the uploaded source code archive.

## Reference Build Environment

The submitted package is built on **Ubuntu 24.04 LTS (ARM64 / `aarch64`)** matching AMO's
default Ubuntu 24.04.4 LTS Desktop ARM64 reviewer environment (10 GB RAM):

| Tool | Pinned Version | Notes |
| --- | --- | --- |
| Rust (`rustc` / `cargo`) | `1.100.1` (`wasm32-unknown-unknown`) | Stable release; `scripts/build-firefox-amo.sh` sets `RUSTUP_TOOLCHAIN=1.100.1` |
| `wasm-pack` | `0.15.1` | Official `aarch64-unknown-linux-musl` binary; `--no-opt` (no `wasm-opt`) |
| Node.js | `22.23.4` | LTS 22.x (`engines.node >= 22.0.0`) |
| `pnpm` | `12.30.1` | Declared in `extension/package.json` (`packageManager`) |
| Python 3 | Ubuntu 24.04 system `python3` | Used only by `scripts/package-firefox-zip.py` (stdlib `zipfile`) |

## 1. Install Build Prerequisites (Ubuntu 24.04 ARM64)

```bash
# Base OS tools (if not already present)
sudo apt-get update
sudo apt-get install -y curl ca-certificates tar xz-utils python3 build-essential

# 1. Rust 1.100.1 + wasm32-unknown-unknown target
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain 1.100.1 --profile minimal
source "$HOME/.cargo/env"
rustup target add wasm32-unknown-unknown --toolchain 1.100.1

# 2. wasm-pack 0.15.1 (ARM64 Linux musl)
curl -fsSL https://github.com/wasm-bindgen/wasm-pack/releases/download/v0.15.1/wasm-pack-v0.15.1-aarch64-unknown-linux-musl.tar.gz \
  | tar -xz -C /tmp
install -m 0755 /tmp/wasm-pack-v0.15.1-aarch64-unknown-linux-musl/wasm-pack "$HOME/.cargo/bin/wasm-pack"

# 3. Node.js 22.23.4 (ARM64 Linux) & pnpm 12.30.1
curl -fsSL https://nodejs.org/dist/v22.23.4/node-v22.23.4-linux-arm64.tar.xz \
  | sudo tar -xJ -C /usr/local --strip-components=1
npm install -g pnpm@12.30.1
```

## 2. Extract Source Archive & Run Reproducible Build

```bash
tar -xzf sambig2-lossless-<version>-amo-source.tar.gz
cd sambig2-lossless-<version>
./scripts/build-firefox-amo.sh
```

The source archive includes:
- `Cargo.lock` (used with `--locked` so Rust crates and `wasm-bindgen` resolve identically)
- `extension/pnpm-lock.yaml` (used with `pnpm install --frozen-lockfile`)
- `SOURCE_DATE_EPOCH` (used for deterministic ZIP timestamps)

`scripts/build-firefox-amo.sh` performs these steps:
1. Verifies `Cargo.toml` and `extension/package.json` versions match.
2. Compiles `crates/sambig2-pdf-wasm` to `extension/src/wasm/` using `wasm-pack` (`--profile wasm-release --no-opt -- --locked`) with `-C target-feature=+simd128` and `--remap-path-prefix` so no local directory paths enter the `.wasm` binary.
3. Installs locked JS build dependencies (`pnpm install --frozen-lockfile` with lifecycle scripts disabled) and builds the Firefox MV3 bundle (`pnpm run build:firefox`) into `extension/.output/firefox-mv3/`.
4. Packages `extension/.output/firefox-mv3/` deterministically into:
   ```text
   extension/.output/artifacts/sambig2_lossless_jbig2_pdf_a-2b-<version>.zip
   ```

## 3. Verify Against Submitted Package

Compare the built archive against the submitted `.zip` (both the archive SHA-256 and the unpacked file tree match bit-for-bit):

```bash
sha256sum extension/.output/artifacts/sambig2_lossless_jbig2_pdf_a-2b-<version>.zip /path/to/submitted.zip

mkdir -p /tmp/amo-built /tmp/amo-submitted
unzip -q extension/.output/artifacts/sambig2_lossless_jbig2_pdf_a-2b-<version>.zip -d /tmp/amo-built
unzip -q /path/to/submitted.zip -d /tmp/amo-submitted
diff -ru /tmp/amo-built /tmp/amo-submitted
```
