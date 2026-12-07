# AGENTS.md

Instructions and engineering invariants for coding agents working on `sambig2-lossless`.

## Project Summary

`sambig2-lossless` is a clean-room, pure-Rust lossless **JBIG2** (ITU-T T.88 / ISO/IEC 14492) encoder and **PDF/A-2b** (ISO 19005-2) writer.

- **Package / Library / CLI binary**: `sambig2-lossless` (Rust crate name: `sambig2_lossless`, binary: `sambig2-lossless`)
- **Rust edition & toolchain**: Edition `2024`, pinned to `nightly` with `rustfmt` and `miri` in `rust-toolchain.toml`
- **License**: `GPL-3.0-only` (dependency policy enforced by `deny.toml`)

## Non-Negotiable Invariants

1. **100% Bit-Exact Losslessness**:
   - Every encoding path (`EncodingMode::Auto`, `SymbolText`, `GenericOnly` and `ResidualStrategy::Auto`, `GenericRegion`, `RefinementRegion`) must reconstruct a bitmap bit-identical to the input `BitImage`.
   - Never substitute a near-match glyph without inline refinement (`R_I = 1`) or exact residual closure (`src/residual.rs`).
   - Whenever you change `src/text.rs`, keep `simulate_text_region` strictly identical to the ITU-T T.88 decoding semantics of `encode_text_region_segment`.

2. **`BitImage` Polarity & Row Padding (`src/bitmap.rs`)**:
   - MSB-first packed 1-bit rows where `1` = foreground (black) and `0` = background (white), matching ITU-T T.88 and Netpbm PBM `P4`.
   - Unused trailing padding bits beyond `width` in the final byte of every row **must remain `0`**. Any mutating helper must preserve this invariant (call `clear_padding_bits` when needed) so byte-wise equality, `count_ones`, `xor_with`, `subtract`, and `is_subset_of` stay exact.

3. **Connected-Component Isolation (`src/cc.rs`)**:
   - Candidate symbol bitmaps must be materialized strictly from their own horizontal runs so neighboring/overlapping components never bleed in. This preserves $P_{\text{text}} \subseteq I$ for exact-match placements, allowing compact `OR` residual segments instead of `XOR`.

4. **Zero `unsafe` & Panic-Free Production Code**:
   - `#![forbid(unsafe_code)]` is enforced in both `Cargo.toml` and crate roots.
   - Never introduce `unwrap()`, `expect()`, `panic!()`, `todo!()`, `unimplemented!()`, or unchecked slice indexing (`arr[i]`) in non-test code. Use `.get(...)`, `.chunks_exact(...)`, iterators, or `Result`.
   - If a compile-time constant table or proven-in-bounds hot loop genuinely requires indexing, annotate it explicitly with `#[expect(clippy::indexing_slicing, reason = "...")]`.

5. **PDF/A-2b Compliance (`src/pdf.rs`)**:
   - Maintain PDF 1.7 + binary comment header, exact `/Length` framing, calibrated `CalGray` color space on 1-bit `/JBIG2Decode` `XObject`s (no embedded ICC `OutputIntent` needed), uncompressed XMP metadata (`pdfaid:part=2`, `pdfaid:conformance=B`), synchronized `/Info` and XMP properties, and deterministic 16-byte trailer `/ID`.
   - Embedded PDF JBIG2 streams (`encode_pdf_split`) must omit standalone file headers, End of Page, and End of File segments per ISO 32000-1 Section 7.4.7 (`globals_stream` uses `page_association = 0`, `page_streams` use `page_association = 1`).

6. **Clean-Room Implementation**:
   - Derive algorithms strictly from public specifications (ITU-T T.88, ISO 32000-1, ISO 19005-2, Wolf-Jolion binarization paper). Do not copy or port GPL/proprietary reference encoder code.

## Repository Layout

| Path | Role |
| --- | --- |
| `src/lib.rs` | Public API (`EncoderConfig`, `EncodingMode`, `PdfJbig2Streams`, `encode_standalone`, `encode_standalone_multipage`, `encode_pdf_split`), re-exports, `trace_debug!` macro. |
| `src/main.rs` | `sambig2-lossless` CLI (`clap`, `image`, `tracing-subscriber`), gated behind the `cli` feature. |
| `src/mq.rs` | Annex E MQ arithmetic coder (47-state `Qe` table, `0xFF` stuffing, carry propagation, `0xFF 0xAC` flush, bounded output limit) + `#[cfg(test)]` decoder. |
| `src/arith_int.rs` | Annex A `ArithIntEncoder`/`ArithIntDecoder` (`IA*`) and `IaIdEncoder`/`IaIdDecoder` (`IAID`). |
| `src/bitmap.rs` | `BitImage`, `Rect`, `BlitOp`, `BitmapError`, bit-level ops, cropping, shifted XOR distance, PBM (`P4`) read/write. |
| `src/segment.rs` | Clause 7.2 segment headers, `SegmentType`, `CombinationOperator`, `PageInfo`, `RegionSegmentInfo`, Annex D file header. |
| `src/generic.rs` | Generic Region encoder (Type 38, `GenericTemplate::Template0..=3`, `TPGDON`, bounded encoding) + test decoder. |
| `src/refinement.rs` | Generic Refinement Region encoder (Type 42, `RefinementTemplate::Template0..=1`, `TPGRON`, bounded encoding) + test decoder. |
| `src/symdict.rs` | Symbol Dictionary encoder (Type 0, `SDHUFF = 0`, `SDREFAGG = 0`, height-class sorting, `IAEX`) + test decoder. |
| `src/text.rs` | Immediate Text Region encoder (Type 6, `SBSTRIPS`, `REFCORNER`, optimal `SBDSOFFSET`, inline refinement `R_I = 1`, `simulate_text_region`) + test decoder. |
| `src/cc.rs` | Fast 8-connected foreground component extraction (`extract_components`, `extract_components_for_auto`, `ComponentFilter`). |
| `src/cluster.rs` | Exact `FxHashMap` deduplication + near-match alignment/XOR clustering + weighted medoid selection (`ClusterConfig`, `cluster_components`). |
| `src/residual.rs` | Residual closure (`ResidualStrategy`, `encode_residual`, `encode_residual_bounded`) choosing empty, Type 38 `OR`/`XOR`, or Type 42 `REPLACE`. |
| `src/pdf.rs` | PDF/A-2b writer (`PdfMetadata`, `PdfTimestamp`, `encode_pdf_document*`, `build_pdf_from_streams*`, `write_atomic`). |
| `src/wolf_jolion.rs` | Integral-image Wolf-Jolion adaptive binarization, fixed thresholding, and exact-binary detection (`WolfJolionConfig`). |
| `src/test_util.rs` | `#[cfg(test)]` helpers invoking external decoders (`jbig2dec`, `pdftoppm`, `mutool`) with `#[cfg(miri)]` guards. |
| `tests/lossless_integration.rs` | End-to-end lossless standalone `.jb2` and embedded PDF round-trip tests (internal verifier + `jbig2dec`, `mutool`, `pdfimages`). |
| `benches/encoding_bench.rs` | Criterion benchmarks for MQ, Generic/Refinement regions, CC, clustering, Wolf-Jolion, and end-to-end pipelines. |
| `Cargo.toml` | Features (`default = ["cli"]`, `tracing`, `cli`), release profile (`lto = "fat"`, `panic = "abort"`), and strict lint config. |
| `rustfmt.toml` | Nightly formatting rules (`max_width = 100`, `group_imports = "StdExternalCrate"`, `imports_granularity = "Crate"`). |
| `deny.toml` | `cargo-deny` advisory, license allowlist, and crates.io-only source policy. |
| `release.sh` | Full pre-release verification gate script. |

## Feature Matrix & Compilation Rules

Always verify that library code compiles across feature combinations:

- `--no-default-features` (core pure-Rust library: only `pdf-writer` and `xmp-writer`)
- `--no-default-features --features tracing` (library with structured `tracing` diagnostics)
- `--all-features` (library + `sambig2-lossless` CLI binary)

Use `trace_debug!` in `src/lib.rs` (or gate directly with `#[cfg(feature = "tracing")]`) so `--no-default-features` never references `tracing`.

## Formatting, Lints & Documentation Standards

- **Formatting (`rustfmt.toml`)**: `edition = "2024"`, `max_width = 100`, `use_small_heuristics = "Max"`, `use_field_init_shorthand = true`, `group_imports = "StdExternalCrate"`, `imports_granularity = "Crate"`. Always run `cargo fmt`.
- **Denied lints (`Cargo.toml`)**:
  - `unsafe_code`, `unused_must_use`
  - `clippy::correctness`, `unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented`, `indexing_slicing`, `await_holding_lock`, `await_holding_refcell_ref`, `mem_forget`
- **Warned lints promoted to errors in CI/`release.sh`**:
  - `missing_docs`, `clippy::doc_markdown`, `clippy::missing_errors_doc`, `clippy::must_use_candidate`, `clippy::semicolon_if_nothing_returned`, `clippy::unused_self`, `clippy::wildcard_imports`, `clippy::uninlined_format_args`, plus `suspicious`, `style`, `complexity`, `perf`.
- **Docs**: All public items must have rustdoc comments with backticked identifiers (`doc_markdown`), `# Errors` sections on fallible functions, and `#[must_use]` where appropriate. `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features` must pass cleanly.
- **Dependencies**: Before adding any dependency, ensure its license is compatible with `GPL-3.0-only` and listed in `deny.toml`, and keep CLI-only crates optional behind the `cli` feature.

## Verification Commands

Run these as standalone commands matching `release.sh`:

```bash
# Formatting & lints
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo check --no-default-features

# Dependency & unused-dependency audits
cargo deny check
cargo +nightly udeps --all-targets

# Unit + integration tests (release mode matches production performance & bitstreams)
cargo test --release --all-features

# Documentation check (broken links / missing docs / doc_markdown)
RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features

# Miri verification (no-default-features avoids external image/CLI overhead)
cargo +nightly miri test --no-default-features --lib
cargo +nightly miri test --no-default-features --test lossless_integration

# Quick benchmark smoke run
cargo bench --bench encoding_bench -- --warm-up-time 0.5 --measurement-time 1.0 --sample-size 30
```

### External Reference Verification

- Integration and unit tests opportunistically invoke `jbig2dec`, `mutool`, `pdfimages`, and `pdftoppm` when available on `PATH`. Whenever changing JBIG2 bitstream framing, MQ coding, templates, or PDF embedding, verify with those tools installed so external decoders actually run rather than silently skipping.
- Under `#[cfg(miri)]`, `has_tool` returns `false` because subprocess execution is unsupported. Keep unit/integration tests Miri-compatible and reasonably bounded in size so Miri finishes promptly.
- For PDF/A-2b schema/metadata changes in `src/pdf.rs`, validate generated PDFs with `verapdf` (`-f 2b`).

## Performance & Change Guidelines

- **Bounded auto-mode encoding**: `MqEncoder::with_prefix_and_limit`, `encode_generic_region_segment_bounded`, `encode_refinement_region_segment_bounded`, and `encode_residual_bounded` allow `EncodingMode::Auto` to abort early once a candidate exceeds the competing byte budget. Keep bounded and unbounded code paths semantically identical whenever output stays within budget.
- **Hot paths**: `src/mq.rs`, `src/generic.rs`, `src/refinement.rs`, `src/cc.rs`, `src/cluster.rs`, and `src/wolf_jolion.rs` are benchmarked in `benches/encoding_bench.rs`. Benchmark before and after optimizing hot loops.
- **Workspace hygiene**: Never commit sample/scratch PDFs (`*.pdf`), backup files (`*~`), swap files, or `perf.data*`.
