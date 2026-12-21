#!/usr/bin/env bash

set -euo pipefail

# --- Version synchronization guard ---
./scripts/sync-version.mjs --check
EXPECTED_VERSION="$(./scripts/sync-version.mjs --print)"

# --- Rust & Wasm verification ---
cargo fmt --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo check -p sambig2-pdf-core --no-default-features
cargo check -p sambig2-pdf-core --target wasm32-unknown-unknown --no-default-features

wasm_tree="$(cargo tree -p sambig2-pdf-wasm --target wasm32-unknown-unknown)"
if printf '%s\n' "$wasm_tree" | grep -Eq '── (image|png|jpeg-decoder|zune-jpeg|tiff|gif) v'; then
  echo "error: forbidden image decoder crate found in sambig2-pdf-wasm dependency tree" >&2
  printf '%s\n' "$wasm_tree" >&2
  exit 1
fi

cargo deny --color never check --hide-inclusion-graph
cargo +nightly udeps --workspace --all-targets
cargo test --workspace --release --all-features
cargo test -p sambig2-pdf-core --release --no-default-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --all-features
cargo +nightly miri test -p sambig2-pdf-core --no-default-features --lib
cargo +nightly miri test -p sambig2-pdf-core --no-default-features --test lossless_integration
cargo bench -p sambig2-pdf-core --bench encoding_bench -- --warm-up-time 0.5 --measurement-time 1.0 --sample-size 30
cargo build --release -p sambig2-pdf-cli

# --- Native Wasm build (outside Node bwrap sandbox) ---
wasm-pack build crates/sambig2-pdf-wasm --target web --profile wasm-release --no-opt --no-gitignore --out-dir ../../extension/src/wasm

# --- Sandboxed pnpm + WXT extension verification ---
./scripts/bwrap-pnpm.sh --self-test
./scripts/bwrap-pnpm.sh install --frozen-lockfile
./scripts/bwrap-pnpm.sh audit --prod
./scripts/bwrap-pnpm.sh audit --audit-level=high
./scripts/bwrap-pnpm.sh audit deprecations
./scripts/bwrap-pnpm.sh outdated || true
./scripts/bwrap-pnpm.sh run typecheck
./scripts/bwrap-pnpm.sh run build
./scripts/bwrap-pnpm.sh run build:firefox
./scripts/bwrap-pnpm.sh dlx web-ext lint --source-dir=.output/firefox-mv3 --warnings-as-errors
./scripts/bwrap-pnpm.sh dlx web-ext build --source-dir=.output/firefox-mv3 --artifacts-dir=.output/artifacts --overwrite-dest

# --- MV3 manifest & static Wasm/worker asset assertions ---
node -e '
  const assert = require("node:assert/strict");
  const fs = require("node:fs");
  const path = require("node:path");

  const expectedVersion = process.argv[1];
  const chromeDir = path.resolve("extension/.output/chrome-mv3");
  const firefoxDir = path.resolve("extension/.output/firefox-mv3");

  const chromeManifest = JSON.parse(fs.readFileSync(path.join(chromeDir, "manifest.json"), "utf8"));
  const firefoxManifest = JSON.parse(fs.readFileSync(path.join(firefoxDir, "manifest.json"), "utf8"));

  assert.equal(chromeManifest.version, expectedVersion, "Chrome manifest version mismatch");
  assert.equal(firefoxManifest.version, expectedVersion, "Firefox manifest version mismatch");
  assert.equal(chromeManifest.manifest_version, 3);
  assert.equal(firefoxManifest.manifest_version, 3);
  assert.match(chromeManifest.content_security_policy?.extension_pages ?? "", /\x27wasm-unsafe-eval\x27/);
  assert.match(firefoxManifest.content_security_policy?.extension_pages ?? "", /\x27wasm-unsafe-eval\x27/);

  assert.ok(chromeManifest.side_panel?.default_path, "Chrome missing side_panel");
  assert.ok(chromeManifest.permissions.includes("sidePanel"), "Chrome missing sidePanel permission");
  assert.ok(chromeManifest.permissions.includes("offscreen"), "Chrome missing offscreen permission");
  assert.equal(chromeManifest.sidebar_action, undefined, "Chrome leaked sidebar_action");
  assert.equal(chromeManifest.browser_specific_settings, undefined, "Chrome leaked browser_specific_settings");

  assert.ok(firefoxManifest.sidebar_action?.default_panel, "Firefox missing sidebar_action");
  assert.ok(firefoxManifest.browser_specific_settings?.gecko?.id, "Firefox missing gecko.id");
  assert.equal(firefoxManifest.browser_specific_settings?.gecko?.strict_min_version, "140.0");
  assert.deepEqual(
    firefoxManifest.browser_specific_settings?.gecko?.data_collection_permissions?.required,
    ["none"],
  );
  assert.equal(firefoxManifest.browser_specific_settings?.gecko_android?.strict_min_version, "142.0");
  assert.equal(firefoxManifest.side_panel, undefined, "Firefox leaked side_panel");
  assert.equal(firefoxManifest.permissions.includes("sidePanel"), false, "Firefox leaked sidePanel permission");
  assert.equal(firefoxManifest.permissions.includes("offscreen"), false, "Firefox leaked offscreen permission");

  assert.deepEqual(firefoxManifest.icons, {
    16: "icons/icon.svg",
    32: "icons/icon.svg",
    48: "icons/icon.svg",
    128: "icons/icon.svg",
  });
  assert.deepEqual(firefoxManifest.action?.default_icon, {
    16: "icons/icon.svg",
    32: "icons/icon.svg",
  });
  assert.deepEqual(firefoxManifest.sidebar_action?.default_icon, {
    16: "icons/icon.svg",
    32: "icons/icon.svg",
  });
  const firefoxIcons = fs.readdirSync(path.join(firefoxDir, "icons"));
  assert.ok(firefoxIcons.includes("icon.svg"), "Firefox missing icons/icon.svg");
  assert.equal(firefoxIcons.some((f) => f.endsWith(".png")), false, "Firefox unexpectedly ships .png icons");

  assert.deepEqual(chromeManifest.icons, {
    16: "icons/icon-16.png",
    32: "icons/icon-32.png",
    48: "icons/icon-48.png",
    128: "icons/icon-128.png",
  });
  assert.deepEqual(chromeManifest.action?.default_icon, {
    16: "icons/icon-16.png",
    32: "icons/icon-32.png",
  });
  assert.ok(fs.existsSync(path.join(chromeDir, "icons", "icon.svg")), "Chrome missing icons/icon.svg for sidepanel");
  const pngSig = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  for (const size of [16, 32, 48, 128]) {
    const iconBuf = fs.readFileSync(path.join(chromeDir, "icons", `icon-${size}.png`));
    assert.ok(iconBuf.length >= 24 && iconBuf.subarray(0, 8).equals(pngSig), `Chrome icon-${size}.png invalid PNG`);
    assert.equal(iconBuf.subarray(12, 16).toString("ascii"), "IHDR", `Chrome icon-${size}.png missing IHDR`);
    assert.equal(iconBuf.readUInt32BE(16), size, `Chrome icon-${size}.png width mismatch`);
    assert.equal(iconBuf.readUInt32BE(20), size, `Chrome icon-${size}.png height mismatch`);
  }

  for (const [label, dir] of [["chrome-mv3", chromeDir], ["firefox-mv3", firefoxDir]]) {
    const assetsDir = path.join(dir, "assets");
    const assets = fs.readdirSync(assetsDir);
    assert.ok(assets.some((f) => f.endsWith(".wasm")), `${label}: missing static .wasm asset`);
    assert.ok(assets.some((f) => f.startsWith("jbig2.worker-") && f.endsWith(".js")), `${label}: missing static worker js`);
    const jsFiles = [
      path.join(dir, "background.js"),
      ...fs.readdirSync(path.join(dir, "chunks")).map((f) => path.join(dir, "chunks", f)),
      ...assets.filter((f) => f.endsWith(".js")).map((f) => path.join(assetsDir, f)),
    ];
    for (const file of jsFiles) {
      const content = fs.readFileSync(file, "utf8");
      assert.equal(/new\s+Worker\([^)]*blob:/i.test(content), false, `${label}: blob: Worker URL found in ${file}`);
    }
  }
  console.log("[release] MV3 Chrome & Firefox manifests and static Wasm/worker bundles verified");
' "$EXPECTED_VERSION"

# --- Workspace hygiene ---
shopt -s nullglob
stray_pdfs=( *.pdf )
if [ "${#stray_pdfs[@]}" -gt 0 ]; then
  echo "error: stray PDF files found in repository root: ${stray_pdfs[*]}" >&2
  exit 1
fi
