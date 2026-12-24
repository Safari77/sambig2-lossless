<div align="center">
  <img src="extension/public/icons/icon.svg" alt="sambig2-lossless logo" width="180" height="180" />

  <h1>sambig2-lossless</h1>

  <p>
    A clean-room, pure-Rust lossless <strong>JBIG2</strong> (ITU-T T.88 / ISO/IEC 14492) encoder and
    <strong>PDF/A-2b</strong> (ISO 19005-2) writer with <code>#![forbid(unsafe_code)]</code>, about 33% faster than <code>jbig2enc</code>.
  </p>
</div>

`sambig2-lossless` compresses bi-level (1-bit) document images into standalone `.jb2` files, split PDF `/JBIG2Decode` + `/JBIG2Globals` streams, or self-contained archival PDF/A-2b documents while guaranteeing **100% bit-identical reconstruction** of every 1-bit page bitmap.

## Features

- **Pure-Rust, zero `unsafe`**: Enforced crate-wide via `#![forbid(unsafe_code)]` and strict Clippy lints (no `unwrap`, `expect`, `panic`, or unchecked indexing).
- **ITU-T T.88 lossless JBIG2 encoding**:
  - Annex E MQ binary arithmetic coder with the exact 47-state `Qe` probability table, `0xFF` bit-stuffing, carry propagation, and `0xFF 0xAC` flush termination.
  - Annex A arithmetic integer coders (`IA*`) and symbol ID coding (`IAID`).
  - Generic Region encoding (Type 38, `GBTEMPLATE` `0..=3`, optional `TPGDON` typical prediction, tight foreground bounding-box cropping).
  - Generic Refinement Region encoding (Type 42, `GRTEMPLATE` `0` and `1`).
  - Symbol Dictionary (Type 0) + Immediate Text Region (Type 6, `SBSTRIPS` `1`/`2`/`4`/`8`, `REFCORNER`, exact placement `R_I = 0` and inline symbol refinement `R_I = 1`).
- **Guaranteed bit-exact closure**:
  - Run-length union-find 8-connected component extraction (`cc`) isolates each glyph strictly from its own runs.
  - Multi-page symbol clustering (`cluster`) deduplicates exact matches and groups near-matches around occurrence-weighted medoid prototypes for inline refinement.
  - Residual closure (`residual`) simulates the exact decoded Text Region output and emits only the minimal cropped `OR`/`XOR` Generic Region (Type 38) or full-page `REPLACE` Refinement Region (Type 42) needed to guarantee zero pixel error (omitting the residual segment entirely when the Text Region is already exact).
- **Automatic size optimization (`Auto` mode)**: Evaluates Symbol Dictionary + Text Region + Residual against raw Generic Region coding using early-abort byte budgets and keeps whichever output is smaller (including document-wide totals across multi-page PDFs).
- **Standalone `.jb2` and archival PDF/A-2b (`.pdf`) output**:
  - Single- and multi-page sequential `.jb2` files with shared global symbol dictionaries (`page_association = 0`).
  - Split `/JBIG2Decode` + `/JBIG2Globals` streams per ISO 32000-1 Section 7.4.7.
  - Self-contained PDF/A-2b (PDF 1.7) documents using calibrated `CalGray` image `XObject`s (no embedded ICC `OutputIntent` required), uncompressed XMP metadata (`pdfaid:part=2`, `pdfaid:conformance=B`), synchronized `/Info` and XMP metadata fields, and deterministic 16-byte trailer `/ID` digests.
- **Built-in Wolf-Jolion adaptive binarization**: Converts grayscale or color images (`PNG`, `JPEG`, `TIFF`, `BMP`, `GIF`, `PNM`/`PBM`/`PGM`/`PPM`, `WebP`) via $O(W \cdot H)$ summed-area tables while automatically preserving strictly `{0, 255}` inputs (including uniform `0` or `255`) bit-identically.

## Installation & Building

This repository uses Rust **edition 2024** with the `nightly` toolchain pinned in [`rust-toolchain.toml`](rust-toolchain.toml).

Build the release CLI binary:

```bash
cargo build --release
```

The compiled binary is written to `target/release/sambig2-lossless`.

### Building the WebAssembly Package

Build the `wasm32-unknown-unknown` package for the browser extension:

```bash
wasm-pack build crates/sambig2-pdf-wasm --target web --profile wasm-release --no-opt --no-gitignore --out-dir ../../extension/src/wasm
```

> **Note on `RUSTFLAGS`:** WebAssembly SIMD (`-C target-feature=+simd128`) is configured for `wasm32-unknown-unknown` in [`.cargo/config.toml`](.cargo/config.toml) so host builds (such as proc-macros, build scripts, or `wasm-bindgen-cli`) do not receive the Wasm-only `+simd128` feature. Because Cargo lets a global `RUSTFLAGS` environment variable **override** `[target.wasm32-unknown-unknown].rustflags`, avoid setting `RUSTFLAGS` globally when building for Wasm; if you need extra Wasm-only flags, set `CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS` instead (including `-C target-feature=+simd128`).

### Cargo Features

| Feature | Default | Description |
| --- | --- | --- |
| `cli` | Yes | Builds the `sambig2-lossless` CLI binary (enables `tracing`, `clap`, `image`, and `tracing-subscriber`). |
| `tracing` | Via `cli` | Emits structured `tracing::debug!` diagnostics inside the encoder library. |

To depend on the library without CLI dependencies:

```toml
[dependencies]
sambig2-lossless = { path = ".", default-features = false }
```

Enable library-level structured logging with `features = ["tracing"]`.

## CLI Usage

```bash
# Encode a single image into a standalone .jb2 file
sambig2-lossless page1.png -o page1.jb2

# Encode multiple scanned pages into a single archival PDF/A-2b with shared symbol dictionary
sambig2-lossless page1.tiff page2.tiff page3.tiff \
  -o document.pdf \
  --dpi 300 \
  --title "Scanned Manual" \
  --author "Jane Doe"

# Customize Wolf-Jolion local adaptive binarization (window_size,k) and inspect stats
sambig2-lossless scan.jpg -o scan.pdf --binarize wolf-jolion --wolf-jolion 25,0.35 -v

# Use a fixed global threshold and force generic-only encoding
sambig2-lossless scan.png -o scan.jb2 --binarize threshold --threshold 140 --mode generic
```

Output format is inferred from the `--output` extension (`.jb2`, `.jbig2`, or `.pdf`) unless overridden with `-f`/`--format`. `.jb2` and `.pdf` outputs are written atomically via `create_new(true)` temporary file + `sync_all()` + rename; `.webp` outputs use `tempfile::NamedTempFile` + `flush()` + rename (without `sync_all()`).

### CLI Options

| Flag | Default | Description |
| --- | --- | --- |
| `<INPUTS>...` | *(required)* | One or more input images (`PNG`, `JPEG`, `TIFF`, `BMP`, `GIF`, `PNM`, `WebP`). |
| `-o, --output <PATH>` | *(required)* | Output file path (`.jb2`, `.pdf`, or `.webp`). |
| `-f, --format <FORMAT>` | Inferred | Output container format: `jb2`, `pdf`, or `webp` (single input image per `.webp`). |
| `--webp-mode <MODE>` | `binarized` | Lossless WebP pixel content when `--format webp` is used: `binarized` (1-bit) or `grayscale` (8-bit pre-binarization). |
| `--mode <MODE>` | `auto` | Encoding strategy: `auto`, `symbol-text`, or `generic` (matching core `EncodingMode::Auto`, Wasm `auto`, and extension defaults). |
| `--residual <STRATEGY>` | `auto` | Residual closure strategy: `auto` (skips full-page Type 42 refinement when residual ink exceeds text ink on subset diffs or remaining payload budget is `< 18` bytes), `generic`, or `refinement`. |
| `--binarize <MODE>` | `auto` | Binarization mode: `auto` (bit-exact passthrough for strictly `{0, 255}` inputs including uniform `0`/`255`, Wolf-Jolion otherwise), `wolf-jolion`, or `threshold`. |
| `--grayscale <MODE>` | `bt709` | Color-to-grayscale strategy applied prior to upscaling and binarization: `auto` (smart mode detection logged via `-v`), `bt709`, `bt601`, `min-channel`, `max-channel`, `red-channel`, `green-channel`, `blue-channel`, or `auto-pca`. |
| `--alpha-matte <0..=255>` | `255` | Background matte gray level used when compositing translucent RGBA inputs. |
| `--invert` | `false` | Invert grayscale luminance (`255 - y`) for light-on-dark images before upscaling/binarization. |
| `--dcci [<SPEC>]` | Disabled | Upscale grayscale 2x using DCCI prior to binarization (`default`, `<zoom>`, `<threshold>,<exponent>[,<zoom>]`, or `threshold=T,exponent=K,zoom=2`; only zoom ratio `2` is supported; automatically scales Wolf-Jolion window size, e.g. `15` → `31`). |
| `--dcci-threshold <T>` | `1.15` | Override DCCI edge-dominance ratio threshold (`>= 1.0`; requires `--dcci`). |
| `--dcci-exponent <K>` | `5` | Override DCCI gradient weighting exponent (requires `--dcci`). |
| `--dcci-zoom <RATIO>` | `2` | Override DCCI zoom ratio (alias `--dcci-zoom-ratio`; currently only `2` is supported; requires `--dcci`). |
| `--wolf-jolion <SPEC>` | `default` (`15,0.5`) | Wolf-Jolion parameters as `default` or `window_size,k`. |
| `--threshold <0..=255>` | `128` | Global luminance threshold used with `--binarize threshold`. |
| `--cc [<AREA>]` | Disabled | Remove 4-connected foreground components smaller than `AREA` pixels after binarization (`default` = `10`, or a non-negative integer). |
| `--symdict-template <0..=3>` | `0` | Symbol Dictionary arithmetic template (`SDTEMPLATE`). |
| `--generic-template <0..=3>` | `0` | Generic Region arithmetic template (`GBTEMPLATE`). |
| `--refinement-template <0..=1>` | `1` | Inline Text Region refinement template (`SBRTEMPLATE`). |
| `--strip-size <1\|2\|4\|8>` | `4` | Text Region strip height (`SBSTRIPS`). |
| `--no-tpgdon` | `false` | Disable `TPGDON` typical prediction in Generic Region segments. |
| `--no-inline-refinement` | `false` | Disable near-match clustering and inline symbol refinement (`R_I = 1`). |
| `--dpi <DPI>` | Unset (`72` pt/in in PDF) | Page resolution stored in `.jb2` Page Info and PDF `/MediaBox`. |
| `--title <TEXT>` | None | PDF `/Info /Title` and XMP `dc:title`. |
| `--author <TEXT>` | None | PDF `/Info /Author` and XMP `dc:creator`. |
| `--creator <TEXT>` | Package name + version | PDF `/Info /Creator` and XMP `xmp:CreatorTool`. |
| `--producer <TEXT>` | Package name + version | PDF `/Info /Producer` and XMP `pdf:Producer`. |
| `--creation-date <TS>` | Current UTC time | ISO 8601 timestamp (`YYYY-MM-DDTHH:MM:SSZ` or `±HH:MM`). |
| `--mod-date <TS>` | `--creation-date` | ISO 8601 modification timestamp. |
| `-v, --verbose` | `warn` | Increase log verbosity (`-v` info, `-vv` debug, `-vvv` trace; overridden by `RUST_LOG`). |

## Library Usage

### Pixel Polarity

`BitImage` stores MSB-first packed 1-bit rows following ITU-T T.88 and Netpbm PBM (`P4`) conventions:

- `1` = foreground (black)
- `0` = background (white)

### Standalone `.jb2` Encoding

```rust
use sambig2_lossless::{BitImage, BitmapError, EncoderConfig, encode_standalone};

fn main() -> Result<(), BitmapError> {
    let mut img = BitImage::try_new(64, 32)?;
    img.set_pixel(10, 10, 1);

    let config = EncoderConfig::new().with_dpi(300, 300);
    let jb2_bytes = encode_standalone(&img, &config);
    assert!(jb2_bytes.starts_with(b"\x97JB2\r\n\x1a\n"));
    Ok(())
}
```

### Multi-Page Archival PDF/A-2b Encoding

```rust
use sambig2_lossless::{
    BitImage, EncoderConfig, PdfMetadata, PdfTimestamp, encode_pdf_document_with_metadata,
};

fn encode_pages(pages: &[BitImage]) -> Vec<u8> {
    let config = EncoderConfig::new().with_dpi(300, 300);
    let now = PdfTimestamp::now_utc();
    let metadata = PdfMetadata::new()
        .with_title("Archived Document")
        .with_author("Archive Pipeline")
        .with_creation_date(now)
        .with_mod_date(now);

    encode_pdf_document_with_metadata(pages, &config, &metadata)
}
```

To embed JBIG2 streams into an existing PDF writer instead of building a new PDF, call `encode_pdf_split(&pages, &config)` to obtain `PdfJbig2Streams { globals_stream, page_streams }`.

### Wolf-Jolion Grayscale Binarization

```rust
use sambig2_lossless::{WolfJolionConfig, WolfJolionError, wolf_jolion_binarize};

fn binarize_gray(luma: &[u8], width: u32, height: u32) -> Result<Vec<u8>, WolfJolionError> {
    let cfg = WolfJolionConfig::new(15, 0.5)?;
    let bitmap = wolf_jolion_binarize(luma, width, height, &cfg)?;
    Ok(bitmap.to_pbm())
}
```

## Architecture

```text
Input Image(s)
  └─▶ Binarization (`wolf_jolion`: exact binary passthrough, Wolf-Jolion, or fixed threshold)
        └─▶ BitImage (packed MSB-first 1-bit bitmap, cleared row padding)
              ├─▶ Connected Components (`cc`: 8-connected run-length union-find)
              │     └─▶ Clustering (`cluster`: exact dedup + near-match medoid prototypes)
              │           └─▶ Symbol Dictionary (`symdict`, Type 0)
              │                 + Text Region (`text`, Type 6, optimal `SBDSOFFSET`, optional `R_I = 1`)
              │                 + Residual Closure (`residual`, Type 38 `OR`/`XOR` or Type 42 `REPLACE`)
              └─▶ Generic Region (`generic`, Type 38, cropped bbox, `TPGDON`)
                    └─▶ Auto mode selects smallest lossless stream
                          ├─▶ Standalone `.jb2` (`segment`, Annex D sequential container)
                          └─▶ PDF/A-2b `.pdf` (`pdf`, `/JBIG2Decode` + shared `/JBIG2Globals`)
```

### Module Overview

| Module | Responsibility |
| --- | --- |
| `src/lib.rs` | High-level `EncoderConfig`, `EncodingMode`, `encode_standalone`, `encode_standalone_multipage`, `encode_pdf_split`. |
| `src/mq.rs` | ITU-T T.88 Annex E MQ arithmetic encoder (and test decoder) with 47-state `Qe` table. |
| `src/arith_int.rs` | ITU-T T.88 Annex A `IA*` signed integer and `IAID` symbol ID arithmetic coders. |
| `src/bitmap.rs` | `BitImage`, `Rect`, `BlitOp`, fast bit-level ops, bounding box/cropping, and PBM (`P4`) I/O. |
| `src/segment.rs` | Clause 7.2 segment headers, `PageInfo`, `RegionSegmentInfo`, and Annex D file header framing. |
| `src/generic.rs` | Clause 6.2/7.4.6 Generic Region encoder (Type 38, templates `0..=3`, `TPGDON`, byte-budget abort). |
| `src/refinement.rs` | Clause 6.3/7.4.7 Generic Refinement Region encoder (Type 42, templates `0`/`1`, `TPGRON`). |
| `src/symdict.rs` | Clause 6.5/7.4.2 Symbol Dictionary encoder (Type 0) with height-class sorting and `IAEX` export. |
| `src/text.rs` | Clause 6.4/7.4.3 Immediate Text Region encoder (Type 6), `SBDSOFFSET` search, inline refinement, and exact simulator. |
| `src/cc.rs` | Run-length union-find 8-connected component extractor with strict per-component isolation. |
| `src/cluster.rs` | Exact `FxHashMap` deduplication, near-match alignment/XOR clustering, and weighted medoid selection. |
| `src/residual.rs` | Mathematical losslessness closure layer selecting optimal Type 38 (`OR`/`XOR`) or Type 42 (`REPLACE`) residuals. |
| `src/pdf.rs` | Pure-Rust PDF/A-2b writer (`pdf-writer` + `xmp-writer`), `PdfMetadata`, `PdfTimestamp`, and atomic file output. |
| `src/webp.rs` | Optional (`webp` feature) lossless WebP (`VP8L`) encoder for 1-bit `BitImage` and 8-bit grayscale images via `image-webp`. |
| `src/grayscale.rs` | Color-to-grayscale conversion (`BT.709`, `BT.601`, channel projections, `AutoPca`), auto mode detection, and division-free alpha compositing. |
| `src/dcci.rs` | Dependency-free 2x Directional Cubic Convolution Interpolation (DCCI) grayscale upscaler for native and WebAssembly pipelines. |
| `src/wolf_jolion.rs` | $O(W \cdot H)$ integral-image Wolf-Jolion adaptive binarization, fixed thresholding, and exact-binary detection. |
| `src/main.rs` | `sambig2-lossless` CLI front end (`cli` feature). |

## Browser Extension Permissions, Storage & Defaults

The MV3 browser extension (`extension/`) encodes entirely locally in WebAssembly with zero external telemetry:

- **Permissions (`extension/wxt.config.ts`)**:
  - `host_permissions: ['<all_urls>']` — required so context-menu actions and the page picker can fetch arbitrary cross-origin image URLs (beyond the active tab's origin) and inject `/picker.js`.
  - `permissions`: `contextMenus`, `downloads`, `storage`, `scripting`, `activeTab`, plus Chrome-only `sidePanel` and `offscreen`.
- **Credentialed image fetches (`extension/lib/fetch-image.ts`)**: `fetchImageBlob` uses `credentials: 'include'` so authenticated/private images behind login cookies can be fetched directly.
- **Storage & cleanup (`extension/lib/db.ts`, `extension/entrypoints/background.ts`)**:
  - `browser.storage.session` tracks the last web tab ID for launching the page picker.
  - IndexedDB (`sambig2-pdf-db`) stores queued image `Blob`s (`queue`) and in-flight export jobs (`transient_jobs`).
  - Transient jobs are deleted when an export completes, cleared unconditionally on `runtime.onInstalled` and `runtime.onStartup`, and pruned after 1 hour (`TRANSIENT_JOB_MAX_AGE_MS`) whenever the MV3 background wakes.
- **Defaults & settings clamping (`extension/lib/types.ts`, `extension/lib/settings.ts`)**:
  - Defaults to `mode: 'auto'`, matching core (`EncodingMode::Auto`), CLI (`--mode auto`), and Wasm (`EncodingModeOption::Auto`).
  - `sanitizeSettings` clamps and rounds persisted/imported values: `wolfWindowSize` `[3, 1001]`, `wolfK` `[-2, 2]`, `dcciThreshold` `[1.0, 5.0]` (2 decimals), `dcciExponent` `[0, 16]`, `dcciZoomRatio` `2`, `despeckleArea` `[2, 1000]`, and `dpi` `[36, 2400]`.
- **Page picker `blob:` URLs (`extension/entrypoints/picker.ts`)**: Fetches `blob:` URLs directly in page context and reports an error if the fetch fails (no lossy canvas re-encode fallback).

## Testing, Verification & Benchmarks

Run the full unit and integration test suite:

```bash
cargo test --release --all-features
```

When present on `PATH`, the test suite automatically cross-verifies bit-exact decoding against independent reference implementations:

- `jbig2dec` (standalone `.jb2` and split `<globals> <page>` embedded streams)
- `mutool` (MuPDF rendering of embedded PDF `/JBIG2Decode` + `/JBIG2Globals`)
- `pdfimages` / `pdftoppm` (Poppler extraction and rendering)

Run Miri undefined-behavior and safety verification on the library and integration suite:

```bash
cargo +nightly miri test --no-default-features --lib
cargo +nightly miri test --no-default-features --test lossless_integration
```

Run Criterion benchmarks (MQ coder, Generic/Refinement regions, connected components, clustering, Wolf-Jolion, and end-to-end standalone/PDF pipelines):

```bash
cargo bench --bench encoding_bench
```

Validate PDF/A-2b compliance with veraPDF (if installed or via container):

```bash
podman run --rm -v "$(pwd):/data:ro,Z" docker.io/verapdf/cli -f 2b --format xml -v /data/output.pdf
```

Run the full pre-release verification pipeline (formatting, Clippy, `cargo-deny`, `cargo-udeps`, release tests, rustdoc, Miri, benchmarks, and packaging check):

```bash
./release.sh
```

## License

Licensed under the **GNU General Public License v3.0 only** (`GPL-3.0-only`).

## Screenshot
![Firefox screenshot](firefox.webp)
