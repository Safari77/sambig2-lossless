//! Clean-room, pure-Rust lossless JBIG2 encoder compliant with ITU-T T.88 (ISO/IEC 14492).
//!
//! # Pixel Polarity
//!
//! [`BitImage`] follows ITU-T T.88 and Netpbm PBM (`P4`) conventions:
//! - bit `1` = foreground (black)
//! - bit `0` = background (white)
//!
//! # Output Modes
//!
//! - **Standalone file mode (`.jb2`):** [`encode_standalone`] and
//!   [`encode_standalone_multipage`] emit sequential-organization JBIG2 files
//!   starting with the 8-byte file header (`97 4A 42 32 0D 0A 1A 0A`), Page
//!   Information (Type 48), data segments, End of Page (Type 49), and End of File (Type 51).
//! - **PDF embedded mode:** [`encode_pdf_split`] emits a shared `globals_stream`
//!   (Symbol Dictionary Type 0, `page_association = 0`) and one `page_stream` per
//!   page (`page_association = 1`) omitting file headers, End of Page, and End of File
//!   segments per ISO 32000-1 Section 7.4.7 (`/Filter /JBIG2Decode` + `/JBIG2Globals`).

#![forbid(unsafe_code)]

pub mod arith_int;
pub mod bitmap;
pub mod cc;
pub mod cluster;
pub mod dcci;
pub mod generic;
pub mod grayscale;
pub mod mq;
pub mod pdf;
pub mod refinement;
pub mod residual;
pub mod segment;
pub mod symdict;
pub mod text;
#[cfg(feature = "webp")]
pub mod webp;
pub mod wolf_jolion;

#[cfg(test)]
mod test_util;

pub use bitmap::{BitImage, BitmapError, BlitOp, Rect};
pub use cc::{
    ComponentFilter, ConnectedComponent, ConnectedComponentsConfig, ConnectedComponentsError,
    remove_small_components,
};
pub use cluster::{ClusterConfig, ClusteredDocument};
pub use dcci::{
    DcciError, DcciParams, upscale_dcci_2x, upscale_dcci_2x_into, upscale_dcci_2x_with_params,
};
pub use generic::{GenericRegionParams, GenericTemplate};
pub use grayscale::{
    GrayscaleError, GrayscaleMode, GrayscaleOptions, detect_grayscale_options,
    detect_rgb_grayscale_options, rgb_to_grayscale, rgb_to_grayscale_into, rgba_to_grayscale,
    rgba_to_grayscale_into,
};
#[cfg(all(feature = "fs", not(target_arch = "wasm32")))]
pub use pdf::write_atomic;
pub use pdf::{
    PdfError, PdfMetadata, PdfTimestamp, PdfTimestampError, build_pdf_from_streams,
    build_pdf_from_streams_with_metadata, encode_pdf_document, encode_pdf_document_with_metadata,
};
pub use refinement::{RefinementParams, RefinementTemplate};
pub use residual::{EncodedResidual, ResidualParams, ResidualStrategy};
pub use segment::{CombinationOperator, PageInfo, RegionSegmentInfo, SegmentType};
pub use symdict::{EncodedSymbolDict, SymbolDictParams};
pub use text::{
    ReferenceCorner, StripSize, SymbolInstance, SymbolRefinement, TextRegionError, TextRegionParams,
};
#[cfg(feature = "webp")]
pub use webp::{WebpError, encode_bitimage_lossless_webp, encode_luma_lossless_webp};
pub use wolf_jolion::{
    WolfJolionConfig, WolfJolionError, WolfJolionStats, fixed_threshold_binarize,
    try_convert_already_binary_luma, wolf_jolion_binarize,
};

#[cfg(feature = "tracing")]
macro_rules! trace_debug {
    ($($tt:tt)*) => {
        tracing::debug!($($tt)*);
    };
}

#[cfg(not(feature = "tracing"))]
macro_rules! trace_debug {
    ($($tt:tt)*) => {};
}

use crate::{
    cc::{extract_components, extract_components_for_auto},
    cluster::cluster_components,
    generic::encode_generic_region_segment,
    residual::encode_residual_bounded,
    segment::{write_file_header, write_segment},
    symdict::encode_symbol_dict,
    text::{encode_text_region_with_optimal_ds, simulate_text_region},
};

/// High-level page encoding strategy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum EncodingMode {
    /// Encode with Symbol Dictionary + Text Region + Residual and also evaluate raw
    /// Generic Region (Type 38), keeping whichever output is smaller.
    ///
    /// Aborts component extraction early when a page is overwhelmingly halftone/dither noise
    /// (`>= 10,000` qualifying components with `>= 80%` fitting in `8×8`), falling back to raw
    /// Generic Region coding.
    #[default]
    Auto,
    /// Always use Symbol Dictionary (Type 0) + Text Region (Type 6) + Residual closure
    /// whenever at least one symbol cluster is found (falling back to Type 38 only when
    /// no candidate cluster qualifies).
    SymbolText,
    /// Encode every non-uniform page as a single lossless Generic Region (Type 38).
    GenericOnly,
}

/// Configuration for lossless JBIG2 encoding.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct EncoderConfig {
    /// Page encoding mode (`Auto`, `SymbolText`, or `GenericOnly`).
    pub mode: EncodingMode,
    /// Arithmetic template (`SDTEMPLATE`) used in Symbol Dictionary segments (Type 0).
    pub symdict_template: GenericTemplate,
    /// Arithmetic template (`GBTEMPLATE`) used in Generic Region segments (Type 38).
    pub generic_template: GenericTemplate,
    /// Refinement template (`SBRTEMPLATE`) used for inline symbol refinement in Text Regions.
    pub inline_refinement_template: RefinementTemplate,
    /// Refinement template (`GRTEMPLATE`) used for Type 42 full-page residual segments.
    pub residual_refinement_template: RefinementTemplate,
    /// Enable typical prediction (`TPGDON`) in Generic Region segments (Type 38).
    pub tpgdon: bool,
    /// Strip height (`SBSTRIPS`) used in Text Region segments (Type 6).
    pub strip_size: StripSize,
    /// Reference corner (`REFCORNER`) used in Text Region segments (Type 6).
    pub ref_corner: ReferenceCorner,
    /// Connected-component filter selecting candidate symbol bitmaps.
    pub component_filter: ComponentFilter,
    /// Lossless clustering and inline refinement parameters.
    pub cluster: ClusterConfig,
    /// Strategy for closing any difference between rendered text and the original page.
    pub residual_strategy: ResidualStrategy,
    /// Horizontal page resolution in pixels per meter (`0` = unknown).
    pub x_resolution: u32,
    /// Vertical page resolution in pixels per meter (`0` = unknown).
    pub y_resolution: u32,
}

impl Default for EncoderConfig {
    fn default() -> Self {
        Self {
            mode: EncodingMode::Auto,
            symdict_template: GenericTemplate::Template0,
            generic_template: GenericTemplate::Template0,
            // Template 1 has 1,024 contexts (vs 8,192 for Template 0) and adapts faster
            // across typical page symbol counts while staying compact (zero SBRAT bytes).
            inline_refinement_template: RefinementTemplate::Template1,
            residual_refinement_template: RefinementTemplate::Template0,
            tpgdon: true,
            strip_size: StripSize::Four,
            ref_corner: ReferenceCorner::TopLeft,
            component_filter: ComponentFilter::default(),
            cluster: ClusterConfig::default(),
            residual_strategy: ResidualStrategy::Auto,
            x_resolution: 0,
            y_resolution: 0,
        }
    }
}

impl EncoderConfig {
    /// Creates a new configuration with default lossless compression settings.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the [`EncodingMode`].
    #[must_use]
    pub const fn with_mode(mut self, mode: EncodingMode) -> Self {
        self.mode = mode;
        self
    }

    /// Sets the Symbol Dictionary generic template (`SDTEMPLATE`).
    #[must_use]
    pub const fn with_symdict_template(mut self, template: GenericTemplate) -> Self {
        self.symdict_template = template;
        self
    }

    /// Sets the Generic Region template (`GBTEMPLATE`).
    #[must_use]
    pub const fn with_generic_template(mut self, template: GenericTemplate) -> Self {
        self.generic_template = template;
        self
    }

    /// Sets the Text Region inline refinement template (`SBRTEMPLATE`).
    #[must_use]
    pub const fn with_inline_refinement_template(mut self, template: RefinementTemplate) -> Self {
        self.inline_refinement_template = template;
        self
    }

    /// Enables or disables `TPGDON` typical prediction on Generic Region segments.
    #[must_use]
    pub const fn with_tpgdon(mut self, enabled: bool) -> Self {
        self.tpgdon = enabled;
        self
    }

    /// Sets the Text Region strip height (`SBSTRIPS`).
    #[must_use]
    pub const fn with_strip_size(mut self, strip_size: StripSize) -> Self {
        self.strip_size = strip_size;
        self
    }

    /// Sets the Text Region reference corner (`REFCORNER`).
    #[must_use]
    pub const fn with_ref_corner(mut self, ref_corner: ReferenceCorner) -> Self {
        self.ref_corner = ref_corner;
        self
    }

    /// Enables or disables near-match clustering with inline refinement (`R_I = 1`).
    #[must_use]
    pub const fn with_inline_refinement(mut self, enabled: bool) -> Self {
        self.cluster.enable_refinement = enabled;
        self
    }

    /// Sets the [`ResidualStrategy`].
    #[must_use]
    pub const fn with_residual_strategy(mut self, strategy: ResidualStrategy) -> Self {
        self.residual_strategy = strategy;
        self
    }

    /// Sets the page resolution in dots per inch (converted to pixels per meter).
    #[must_use]
    pub fn with_dpi(mut self, x_dpi: u32, y_dpi: u32) -> Self {
        // 1 inch = 0.0254 m => pixels/m = round(dpi / 0.0254).
        self.x_resolution = ((f64::from(x_dpi) / 0.0254).round()) as u32;
        self.y_resolution = ((f64::from(y_dpi) / 0.0254).round()) as u32;
        self
    }
}

/// Output of [`encode_pdf_split`] for embedding into PDF `/JBIG2Decode` image objects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PdfJbig2Streams {
    /// Shared `/JBIG2Globals` stream (`page_association = 0`), empty when no global symbols exist.
    pub globals_stream: Vec<u8>,
    /// Per-page `/Filter /JBIG2Decode` streams (`page_association = 1`, no file header/EOP/EOF).
    pub page_streams: Vec<Vec<u8>>,
}

/// Encodes a single bi-level `image` as a complete standalone `.jb2` sequential file.
///
/// The decoded image is guaranteed to be 100% bit-identical to `image`.
///
/// # Examples
///
/// ```
/// use sambig2_pdf_core::{BitImage, EncoderConfig, encode_standalone};
///
/// # fn main() -> Result<(), sambig2_pdf_core::BitmapError> {
/// let mut img = BitImage::try_new(32, 16)?;
/// img.set_pixel(4, 4, 1);
/// let jb2 = encode_standalone(&img, &EncoderConfig::default());
/// assert!(jb2.starts_with(b"\x97JB2\r\n\x1a\n"));
/// # Ok(())
/// # }
/// ```
#[must_use]
pub fn encode_standalone(image: &BitImage, config: &EncoderConfig) -> Vec<u8> {
    let mut out = Vec::new();
    write_file_header(&mut out, 1);

    let mut seg_num = 0u32;
    if let Some(default_pixel) = uniform_pixel(image) {
        let info = make_page_info(image, false, default_pixel, config).encode();
        write_segment(&mut out, seg_num, SegmentType::PageInformation, &[], 1, &info);
        seg_num += 1;
        write_segment(&mut out, seg_num, SegmentType::EndOfPage, &[], 1, &[]);
        seg_num += 1;
        write_segment(&mut out, seg_num, SegmentType::EndOfFile, &[], 0, &[]);
        return out;
    }

    let body = encode_single_page_body(image, config, 1, &mut seg_num);
    out.extend_from_slice(&body);
    write_segment(&mut out, seg_num, SegmentType::EndOfPage, &[], 1, &[]);
    seg_num += 1;
    write_segment(&mut out, seg_num, SegmentType::EndOfFile, &[], 0, &[]);
    out
}

/// Encodes one or more bi-level `pages` as a standalone sequential multi-page `.jb2` file,
/// sharing a single global Symbol Dictionary (Type 0, `page_association = 0`) across pages.
#[must_use]
pub fn encode_standalone_multipage(pages: &[BitImage], config: &EncoderConfig) -> Vec<u8> {
    let mut out = Vec::new();
    write_file_header(&mut out, pages.len() as u32);
    if pages.is_empty() {
        write_segment(&mut out, 0, SegmentType::EndOfFile, &[], 0, &[]);
        return out;
    }
    if pages.len() == 1
        && let Some(first) = pages.first()
    {
        return encode_standalone(first, config);
    }

    let mut seg_num = 0u32;
    let shared = prepare_shared_dictionary(pages, config);
    let global_dict_seg = if let Some((encoded_dict, _)) = &shared {
        let s = seg_num;
        write_segment(&mut out, s, SegmentType::SymbolDictionary, &[], 0, &encoded_dict.payload);
        seg_num += 1;
        Some(s)
    } else {
        None
    };

    for (idx, page) in pages.iter().enumerate() {
        let page_assoc = (idx as u32) + 1;
        let body = encode_page_with_optional_shared_dict(
            page,
            config,
            page_assoc,
            &mut seg_num,
            global_dict_seg,
            shared.as_ref().map(|(d, insts)| {
                let page_insts = insts.get(idx).map_or(&[][..], Vec::as_slice);
                (d.exported_symbols.as_slice(), page_insts)
            }),
        );
        out.extend_from_slice(&body);
        write_segment(&mut out, seg_num, SegmentType::EndOfPage, &[], page_assoc, &[]);
        seg_num += 1;
    }

    write_segment(&mut out, seg_num, SegmentType::EndOfFile, &[], 0, &[]);
    out
}

/// Encodes `pages` into split PDF `/JBIG2Decode` streams (`globals_stream`, `page_streams`).
///
/// The `globals_stream` holds the shared Symbol Dictionary (Type 0, segment `0`,
/// `page_association = 0`) when at least one symbol cluster is kept and beneficial.
/// Each entry in `page_streams` contains segments with `page_association = 1`, starting
/// at segment `1` (or `0` when `globals_stream` is empty), without file header,
/// End of Page, or End of File segments per ISO 32000-1 Section 7.4.7.
#[must_use]
pub fn encode_pdf_split(pages: &[BitImage], config: &EncoderConfig) -> PdfJbig2Streams {
    if pages.is_empty() {
        return PdfJbig2Streams { globals_stream: Vec::new(), page_streams: Vec::new() };
    }

    let shared = prepare_shared_dictionary(pages, config);

    let Some((encoded_dict, remapped_per_page)) = shared else {
        let page_streams = pages
            .iter()
            .map(|page| encode_generic_only_page_segments(page, config, 1, &mut 0u32))
            .collect();
        return PdfJbig2Streams { globals_stream: Vec::new(), page_streams };
    };

    let mut globals_stream = Vec::new();
    write_segment(
        &mut globals_stream,
        0,
        SegmentType::SymbolDictionary,
        &[],
        0,
        &encoded_dict.payload,
    );

    let mut page_streams = Vec::with_capacity(pages.len());
    let mut cached_generic: Vec<Option<GenericOnlyPage>> = if config.mode == EncodingMode::Auto {
        Vec::with_capacity(pages.len())
    } else {
        Vec::new()
    };
    let mut any_page_uses_globals = false;
    let mut symbol_total_bytes = globals_stream.len();

    for (idx, page) in pages.iter().enumerate() {
        let mut seg_num = 1u32;
        let insts = remapped_per_page.get(idx).map_or(&[][..], Vec::as_slice);
        let chosen = match config.mode {
            EncodingMode::GenericOnly => {
                let prepared = prepare_generic_only_page(page, config);
                let mut g_seg = 1u32;
                wrap_generic_only_page(page, config, 1, &mut g_seg, &prepared)
            }
            EncodingMode::SymbolText => {
                if insts.is_empty() {
                    let prepared = prepare_generic_only_page(page, config);
                    let mut g_seg = 1u32;
                    wrap_generic_only_page(page, config, 1, &mut g_seg, &prepared)
                } else {
                    any_page_uses_globals = true;
                    encode_symbol_page_segments(
                        page,
                        config,
                        1,
                        &mut seg_num,
                        0,
                        &encoded_dict.exported_symbols,
                        insts,
                        None,
                    )
                    .unwrap_or_default()
                }
            }
            EncodingMode::Auto => {
                let prepared = prepare_generic_only_page(page, config);
                let mut g_seg = 1u32;
                let gb = wrap_generic_only_page(page, config, 1, &mut g_seg, &prepared);
                cached_generic.push(Some(prepared));
                if insts.is_empty() {
                    gb
                } else {
                    let page_budget = if pages.len() == 1 {
                        gb.len().saturating_sub(globals_stream.len())
                    } else {
                        gb.len()
                    };
                    if let Some(sb) = encode_symbol_page_segments(
                        page,
                        config,
                        1,
                        &mut seg_num,
                        0,
                        &encoded_dict.exported_symbols,
                        insts,
                        Some(page_budget),
                    ) && sb.len() <= gb.len()
                    {
                        any_page_uses_globals = true;
                        sb
                    } else {
                        gb
                    }
                }
            }
        };
        symbol_total_bytes += chosen.len();
        page_streams.push(chosen);
    }

    // In Auto mode, also verify total bytes (globals + all pages) beats pure generic coding
    // by re-wrapping the already-encoded generic payloads starting at segment 0 (no re-encoding).
    if config.mode == EncodingMode::Auto {
        let wrap_all_zero_based = |cached: &[Option<GenericOnlyPage>]| -> Vec<Vec<u8>> {
            pages
                .iter()
                .enumerate()
                .map(|(idx, page)| {
                    let mut seg = 0u32;
                    if let Some(Some(prepared)) = cached.get(idx) {
                        wrap_generic_only_page(page, config, 1, &mut seg, prepared)
                    } else {
                        encode_generic_only_page_segments(page, config, 1, &mut seg)
                    }
                })
                .collect()
        };
        if !any_page_uses_globals {
            let generic_pages = wrap_all_zero_based(&cached_generic);
            return PdfJbig2Streams { globals_stream: Vec::new(), page_streams: generic_pages };
        }
        let generic_pages = wrap_all_zero_based(&cached_generic);
        let generic_total: usize = generic_pages.iter().map(Vec::len).sum();
        if generic_total < symbol_total_bytes {
            return PdfJbig2Streams { globals_stream: Vec::new(), page_streams: generic_pages };
        }
    }

    if !any_page_uses_globals {
        globals_stream.clear();
    }
    PdfJbig2Streams { globals_stream, page_streams }
}

/// Returns `Some(0)` if `image` is all white (or zero-area), `Some(1)` if all black, else `None`.
fn uniform_pixel(image: &BitImage) -> Option<u8> {
    if image.is_empty_dimensions() {
        return Some(0);
    }
    let bytes = image.as_bytes();
    let first = *bytes.first()?;
    if first == 0 {
        return image.is_all_zero().then_some(0);
    }
    let stride = image.stride();
    let rem = image.width() & 7;
    let tail_mask = if rem == 0 { 0xFF } else { 0xFFu8.wrapping_shl(8 - rem) };
    let expected_first = if stride == 1 { tail_mask } else { 0xFF };
    if first != expected_first {
        return None;
    }
    for row in bytes.chunks_exact(stride) {
        if let Some((&last, body)) = row.split_last()
            && (last != tail_mask || !body.iter().all(|&b| b == 0xFF))
        {
            return None;
        }
    }
    Some(1)
}

fn make_page_info(
    image: &BitImage,
    might_contain_refinements: bool,
    default_pixel: u8,
    config: &EncoderConfig,
) -> PageInfo {
    PageInfo {
        width: image.width(),
        height: image.height(),
        x_resolution: config.x_resolution,
        y_resolution: config.y_resolution,
        might_contain_refinements,
        default_pixel,
        default_comb_op: CombinationOperator::Or,
    }
}

fn prepare_shared_dictionary(
    pages: &[BitImage],
    config: &EncoderConfig,
) -> Option<(EncodedSymbolDict, Vec<Vec<SymbolInstance>>)> {
    if config.mode == EncodingMode::GenericOnly {
        return None;
    }
    let use_auto_filter = config.mode == EncodingMode::Auto;
    let pages_components: Vec<Vec<ConnectedComponent>> = pages
        .iter()
        .map(|p| {
            if uniform_pixel(p).is_some() {
                Vec::new()
            } else if use_auto_filter {
                extract_components_for_auto(p, &config.component_filter)
            } else {
                extract_components(p, &config.component_filter)
            }
        })
        .collect();

    let mut clustered = cluster_components(&pages_components, &config.cluster);
    trace_debug!(
        pages = pages.len(),
        prototypes = clustered.prototypes.len(),
        exact = clustered.exact_count,
        refined = clustered.refined_count,
        pruned = clustered.pruned_count,
        "clustered shared multi-page dictionary"
    );
    if clustered.prototypes.is_empty() {
        return None;
    }

    let dict_params = SymbolDictParams::new(config.symdict_template);
    let encoded_dict = encode_symbol_dict(&clustered.prototypes, &dict_params);
    if encoded_dict.exported_symbols.is_empty() {
        return None;
    }

    remap_instances_in_place(&mut clustered.page_instances, &encoded_dict.index_to_symbol_id);
    Some((encoded_dict, clustered.page_instances))
}

fn remap_instances_in_place(
    page_instances: &mut [Vec<SymbolInstance>],
    index_to_symbol_id: &[Option<u32>],
) {
    for insts in page_instances {
        insts.retain_mut(|inst| {
            let Some(mapped) = index_to_symbol_id.get(inst.symbol_id as usize).copied().flatten()
            else {
                return false;
            };
            inst.symbol_id = mapped;
            true
        });
    }
}

fn encode_single_page_body(
    image: &BitImage,
    config: &EncoderConfig,
    page_assoc: u32,
    seg_num: &mut u32,
) -> Vec<u8> {
    if config.mode == EncodingMode::GenericOnly {
        return encode_generic_only_page_segments(image, config, page_assoc, seg_num);
    }

    let components = if config.mode == EncodingMode::Auto {
        extract_components_for_auto(image, &config.component_filter)
    } else {
        extract_components(image, &config.component_filter)
    };
    let mut clustered = cluster_components(&[components], &config.cluster);
    trace_debug!(
        width = image.width(),
        height = image.height(),
        prototypes = clustered.prototypes.len(),
        exact = clustered.exact_count,
        refined = clustered.refined_count,
        pruned = clustered.pruned_count,
        "clustered single-page components"
    );
    if clustered.prototypes.is_empty() {
        return encode_generic_only_page_segments(image, config, page_assoc, seg_num);
    }

    let dict_params = SymbolDictParams::new(config.symdict_template);
    let encoded_dict = encode_symbol_dict(&clustered.prototypes, &dict_params);
    remap_instances_in_place(&mut clustered.page_instances, &encoded_dict.index_to_symbol_id);
    let insts = clustered.page_instances.first().map_or(&[][..], Vec::as_slice);
    if encoded_dict.exported_symbols.is_empty() || insts.is_empty() {
        return encode_generic_only_page_segments(image, config, page_assoc, seg_num);
    }

    if config.mode == EncodingMode::SymbolText {
        let mut sym_seg = *seg_num;
        let sym_buf = encode_inline_symdict_page_segments(
            image,
            config,
            page_assoc,
            &mut sym_seg,
            &encoded_dict,
            insts,
            None,
        )
        .unwrap_or_default();
        *seg_num = sym_seg;
        return sym_buf;
    }

    let mut gen_seg = *seg_num;
    let gen_buf = encode_generic_only_page_segments(image, config, page_assoc, &mut gen_seg);
    let mut sym_seg = *seg_num;
    if let Some(sym_buf) = encode_inline_symdict_page_segments(
        image,
        config,
        page_assoc,
        &mut sym_seg,
        &encoded_dict,
        insts,
        Some(gen_buf.len()),
    ) {
        trace_debug!(
            symbol_bytes = sym_buf.len(),
            generic_bytes = gen_buf.len(),
            chosen = if sym_buf.len() <= gen_buf.len() { "symbol_text" } else { "generic" },
            "auto mode size comparison"
        );
        if sym_buf.len() <= gen_buf.len() {
            *seg_num = sym_seg;
            return sym_buf;
        }
    }
    *seg_num = gen_seg;
    gen_buf
}

fn encode_page_with_optional_shared_dict(
    page: &BitImage,
    config: &EncoderConfig,
    page_assoc: u32,
    seg_num: &mut u32,
    global_dict_seg: Option<u32>,
    dict_and_insts: Option<(&[BitImage], &[SymbolInstance])>,
) -> Vec<u8> {
    if let Some(default_pixel) = uniform_pixel(page) {
        let mut buf = Vec::new();
        let info = make_page_info(page, false, default_pixel, config).encode();
        write_segment(&mut buf, *seg_num, SegmentType::PageInformation, &[], page_assoc, &info);
        *seg_num += 1;
        return buf;
    }

    let (Some(dict_seg), Some((dict, insts))) = (global_dict_seg, dict_and_insts) else {
        return encode_generic_only_page_segments(page, config, page_assoc, seg_num);
    };
    if insts.is_empty() || config.mode == EncodingMode::GenericOnly {
        return encode_generic_only_page_segments(page, config, page_assoc, seg_num);
    }

    if config.mode == EncodingMode::SymbolText {
        let mut sym_seg = *seg_num;
        let sym_buf = encode_symbol_page_segments(
            page,
            config,
            page_assoc,
            &mut sym_seg,
            dict_seg,
            dict,
            insts,
            None,
        )
        .unwrap_or_default();
        *seg_num = sym_seg;
        return sym_buf;
    }

    let mut gen_seg = *seg_num;
    let gen_buf = encode_generic_only_page_segments(page, config, page_assoc, &mut gen_seg);
    let mut sym_seg = *seg_num;
    if let Some(sym_buf) = encode_symbol_page_segments(
        page,
        config,
        page_assoc,
        &mut sym_seg,
        dict_seg,
        dict,
        insts,
        Some(gen_buf.len()),
    ) && sym_buf.len() <= gen_buf.len()
    {
        *seg_num = sym_seg;
        return sym_buf;
    }
    *seg_num = gen_seg;
    gen_buf
}

enum GenericOnlyPage {
    Uniform(u8),
    GenericPayload(Vec<u8>),
}

fn prepare_generic_only_page(page: &BitImage, config: &EncoderConfig) -> GenericOnlyPage {
    if let Some(default_pixel) = uniform_pixel(page) {
        return GenericOnlyPage::Uniform(default_pixel);
    }

    // Tightly crop generic region to its foreground bounding box to avoid encoding empty margins.
    let (region_info, cropped_holder);
    let target = if let Some(bbox) = page.bounding_box()
        && (bbox.x != 0
            || bbox.y != 0
            || bbox.width != page.width()
            || bbox.height != page.height())
    {
        cropped_holder = page.crop(bbox);
        region_info = RegionSegmentInfo::new(
            bbox.width,
            bbox.height,
            bbox.x,
            bbox.y,
            CombinationOperator::Or,
        );
        &cropped_holder
    } else {
        region_info =
            RegionSegmentInfo::new(page.width(), page.height(), 0, 0, CombinationOperator::Or);
        page
    };

    let gen_params = GenericRegionParams::new(config.generic_template, config.tpgdon);
    GenericOnlyPage::GenericPayload(encode_generic_region_segment(
        target,
        &region_info,
        &gen_params,
    ))
}

fn wrap_generic_only_page(
    page: &BitImage,
    config: &EncoderConfig,
    page_assoc: u32,
    seg_num: &mut u32,
    prepared: &GenericOnlyPage,
) -> Vec<u8> {
    match prepared {
        GenericOnlyPage::Uniform(default_pixel) => {
            let mut buf = Vec::with_capacity(32);
            let info = make_page_info(page, false, *default_pixel, config).encode();
            write_segment(&mut buf, *seg_num, SegmentType::PageInformation, &[], page_assoc, &info);
            *seg_num += 1;
            buf
        }
        GenericOnlyPage::GenericPayload(payload) => {
            let mut buf = Vec::with_capacity(48 + payload.len());
            let page_info = make_page_info(page, false, 0, config).encode();
            write_segment(
                &mut buf,
                *seg_num,
                SegmentType::PageInformation,
                &[],
                page_assoc,
                &page_info,
            );
            *seg_num += 1;
            write_segment(
                &mut buf,
                *seg_num,
                SegmentType::ImmediateGenericRegion,
                &[],
                page_assoc,
                payload,
            );
            *seg_num += 1;
            buf
        }
    }
}

fn encode_generic_only_page_segments(
    page: &BitImage,
    config: &EncoderConfig,
    page_assoc: u32,
    seg_num: &mut u32,
) -> Vec<u8> {
    let prepared = prepare_generic_only_page(page, config);
    wrap_generic_only_page(page, config, page_assoc, seg_num, &prepared)
}

fn encode_inline_symdict_page_segments(
    page: &BitImage,
    config: &EncoderConfig,
    page_assoc: u32,
    seg_num: &mut u32,
    encoded_dict: &EncodedSymbolDict,
    insts: &[SymbolInstance],
    max_total_bytes: Option<usize>,
) -> Option<Vec<u8>> {
    // PageInfo (30 B) + SymbolDict (11 B + payload) + ImmediateTextRegion header (12 B).
    let fixed_overhead = 53usize.saturating_add(encoded_dict.payload.len());
    let (has_refine, text_payload, residual) = build_text_and_residual(
        page,
        config,
        &encoded_dict.exported_symbols,
        insts,
        max_total_bytes,
        fixed_overhead,
    )?;

    let mut buf = Vec::with_capacity(64 + encoded_dict.payload.len() + text_payload.len());
    let page_info = make_page_info(page, has_refine, 0, config).encode();
    write_segment(&mut buf, *seg_num, SegmentType::PageInformation, &[], page_assoc, &page_info);
    *seg_num += 1;

    let dict_seg = *seg_num;
    write_segment(
        &mut buf,
        dict_seg,
        SegmentType::SymbolDictionary,
        &[],
        page_assoc,
        &encoded_dict.payload,
    );
    *seg_num += 1;

    write_segment(
        &mut buf,
        *seg_num,
        SegmentType::ImmediateTextRegion,
        &[dict_seg],
        page_assoc,
        &text_payload,
    );
    *seg_num += 1;

    if let EncodedResidual::Segment { seg_type, payload } = residual {
        write_segment(&mut buf, *seg_num, seg_type, &[], page_assoc, &payload);
        *seg_num += 1;
    }
    Some(buf)
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal page segment builder threading dictionary reference and optional Auto byte budget"
)]
fn encode_symbol_page_segments(
    page: &BitImage,
    config: &EncoderConfig,
    page_assoc: u32,
    seg_num: &mut u32,
    dict_seg: u32,
    dict: &[BitImage],
    insts: &[SymbolInstance],
    max_total_bytes: Option<usize>,
) -> Option<Vec<u8>> {
    // PageInfo (30 B) + ImmediateTextRegion header (12 B).
    let (has_refine, text_payload, residual) =
        build_text_and_residual(page, config, dict, insts, max_total_bytes, 42)?;

    let mut buf = Vec::with_capacity(64 + text_payload.len());
    let page_info = make_page_info(page, has_refine, 0, config).encode();
    write_segment(&mut buf, *seg_num, SegmentType::PageInformation, &[], page_assoc, &page_info);
    *seg_num += 1;

    write_segment(
        &mut buf,
        *seg_num,
        SegmentType::ImmediateTextRegion,
        &[dict_seg],
        page_assoc,
        &text_payload,
    );
    *seg_num += 1;

    if let EncodedResidual::Segment { seg_type, payload } = residual {
        write_segment(&mut buf, *seg_num, seg_type, &[], page_assoc, &payload);
        *seg_num += 1;
    }
    Some(buf)
}

fn build_text_and_residual(
    page: &BitImage,
    config: &EncoderConfig,
    dict: &[BitImage],
    insts: &[SymbolInstance],
    max_total_bytes: Option<usize>,
    fixed_overhead: usize,
) -> Option<(bool, Vec<u8>, EncodedResidual)> {
    let any_inline_refine = insts.iter().any(|i| i.refinement.is_some());
    let text_params = TextRegionParams {
        refine: any_inline_refine,
        strip_size: config.strip_size,
        ref_corner: config.ref_corner,
        ds_offset: 0,
        comb_op: CombinationOperator::Or,
        ref_template: config.inline_refinement_template,
        ref_at_pixels: RefinementTemplate::default_at_pixels(),
    };
    let region_info =
        RegionSegmentInfo::new(page.width(), page.height(), 0, 0, CombinationOperator::Or);
    let (text_payload, _ds_offset) =
        encode_text_region_with_optimal_ds(&region_info, dict, insts, &text_params).ok()?;

    let max_residual_payload = if let Some(budget) = max_total_bytes {
        let base_bytes = fixed_overhead.saturating_add(text_payload.len());
        if base_bytes > budget {
            return None;
        }
        Some((budget - base_bytes).saturating_sub(11))
    } else {
        None
    };

    let rendered = match simulate_text_region(page.width(), page.height(), dict, insts) {
        Ok(r) => r,
        Err(_) => {
            // Unreachable for valid `page` dimensions since `page` is already allocated.
            let fallback = encode_generic_region_segment(
                page,
                &RegionSegmentInfo::new(
                    page.width(),
                    page.height(),
                    0,
                    0,
                    CombinationOperator::Replace,
                ),
                &GenericRegionParams::new(config.generic_template, config.tpgdon),
            );
            return Some((
                any_inline_refine,
                text_payload,
                EncodedResidual::Segment {
                    seg_type: SegmentType::ImmediateGenericRegion,
                    payload: fallback,
                },
            ));
        }
    };

    let res_params = ResidualParams {
        strategy: config.residual_strategy,
        generic_template: config.generic_template,
        tpgdon: config.tpgdon,
        refinement_template: config.residual_refinement_template,
    };
    let residual = encode_residual_bounded(page, &rendered, &res_params, max_residual_payload)?;
    let has_refinement_residual = matches!(
        residual,
        EncodedResidual::Segment { seg_type: SegmentType::ImmediateGenericRefinementRegion, .. }
    );
    trace_debug!(
        instances = insts.len(),
        inline_refine = any_inline_refine,
        ds_offset = _ds_offset,
        text_bytes = text_payload.len(),
        residual_bytes = match &residual {
            EncodedResidual::Empty => 0,
            EncodedResidual::Segment { payload, .. } => payload.len(),
        },
        refinement_residual = has_refinement_residual,
        "encoded text region and residual"
    );
    Some((any_inline_refine || has_refinement_residual, text_payload, residual))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{
        BitImage, BitmapError, BlitOp, EncoderConfig, EncodingMode, GenericRegionParams,
        GenericTemplate, RefinementParams, RefinementTemplate, ResidualStrategy, encode_standalone,
    };
    use crate::{
        generic::decode_generic_bitmap_into,
        mq::{ContextState, MqDecoder},
        refinement::decode_refinement_bitmap_into,
        segment::JBIG2_FILE_ID,
        symdict::decode_symbol_dict_payload,
        text::decode_text_region_payload,
    };

    fn read_be_u32(slice: &[u8], off: usize) -> u32 {
        slice
            .get(off..off + 4)
            .and_then(|s| <[u8; 4]>::try_from(s).ok())
            .map_or(0, u32::from_be_bytes)
    }

    /// Minimal pure-Rust sequential `.jb2` decoder verifying roundtrip losslessness without
    /// depending on external CLI tools.
    fn decode_standalone_internal(jb2: &[u8]) -> Result<BitImage, BitmapError> {
        if jb2.get(0..8) != Some(JBIG2_FILE_ID.as_slice()) {
            return Err(BitmapError::InvalidPbmMagic);
        }
        let mut pos = 13usize;
        let mut dicts: HashMap<u32, Vec<BitImage>> = HashMap::new();
        let mut page = BitImage::try_new(0, 0)?;

        while pos + 11 <= jb2.len() {
            let seg_num = read_be_u32(jb2, pos);
            let flags = jb2.get(pos + 4).copied().unwrap_or(0);
            let seg_type = flags & 0x3F;
            let long_page = (flags & 0x40) != 0;
            pos += 5;

            let ref_byte = jb2.get(pos).copied().unwrap_or(0);
            let short_cnt = ref_byte >> 5;
            let ref_count = if short_cnt < 5 {
                pos += 1;
                usize::from(short_cnt)
            } else {
                let word = read_be_u32(jb2, pos);
                let cnt = (word & 0x1FFF_FFFF) as usize;
                pos += 4 + (cnt + 1).div_ceil(8);
                cnt
            };
            let mut refs = Vec::with_capacity(ref_count);
            for _ in 0..ref_count {
                if seg_num <= 256 {
                    refs.push(u32::from(jb2.get(pos).copied().unwrap_or(0)));
                    pos += 1;
                } else if seg_num <= 65_536 {
                    let v = jb2
                        .get(pos..pos + 2)
                        .and_then(|s| <[u8; 2]>::try_from(s).ok())
                        .map_or(0, u16::from_be_bytes);
                    refs.push(u32::from(v));
                    pos += 2;
                } else {
                    refs.push(read_be_u32(jb2, pos));
                    pos += 4;
                }
            }
            pos += if long_page { 4 } else { 1 };
            let data_len = read_be_u32(jb2, pos) as usize;
            pos += 4;
            let payload = jb2.get(pos..pos + data_len).ok_or(BitmapError::InvalidPbmHeader)?;
            pos += data_len;

            match seg_type {
                48 => {
                    let w = read_be_u32(payload, 0);
                    let h = read_be_u32(payload, 4);
                    let pflags = payload.get(16).copied().unwrap_or(0);
                    page = if ((pflags >> 2) & 1) != 0 {
                        BitImage::new_filled(w, h)?
                    } else {
                        BitImage::try_new(w, h)?
                    };
                }
                0 => {
                    dicts.insert(seg_num, decode_symbol_dict_payload(payload)?);
                }
                6 | 7 => {
                    let rx = read_be_u32(payload, 8) as i32;
                    let ry = read_be_u32(payload, 12) as i32;
                    let mut combined = Vec::new();
                    for r in &refs {
                        if let Some(d) = dicts.get(r) {
                            combined.extend(d.iter().cloned());
                        }
                    }
                    let region = decode_text_region_payload(payload, &combined)?;
                    page.blit(&region, rx, ry, BlitOp::Or);
                }
                38 | 39 => {
                    let w = read_be_u32(payload, 0);
                    let h = read_be_u32(payload, 4);
                    let rx = read_be_u32(payload, 8) as i32;
                    let ry = read_be_u32(payload, 12) as i32;
                    let op = payload.get(16).copied().unwrap_or(0) & 7;
                    let gflags = payload.get(17).copied().unwrap_or(0);
                    let tpl = match (gflags >> 1) & 3 {
                        0 => GenericTemplate::Template0,
                        1 => GenericTemplate::Template1,
                        2 => GenericTemplate::Template2,
                        _ => GenericTemplate::Template3,
                    };
                    let tpgdon = ((gflags >> 3) & 1) != 0;
                    let mut at = [(0i8, 0i8); 4];
                    for i in 0..tpl.at_pixel_count() {
                        if let Some(slot) = at.get_mut(i) {
                            *slot = (
                                payload.get(18 + i * 2).copied().unwrap_or(0).cast_signed(),
                                payload.get(19 + i * 2).copied().unwrap_or(0).cast_signed(),
                            );
                        }
                    }
                    let arith = payload.get(18 + tpl.at_pixel_count() * 2..).unwrap_or(&[]);
                    let mut mq = MqDecoder::new(arith);
                    let mut ctx = vec![ContextState::new(); tpl.context_count()];
                    let params = GenericRegionParams { template: tpl, tpgdon, at_pixels: at };
                    let region = decode_generic_bitmap_into(&mut mq, &mut ctx, w, h, &params)?;
                    match op {
                        0 => page.blit(&region, rx, ry, BlitOp::Or),
                        1 => page.blit(&region, rx, ry, BlitOp::And),
                        2 => page.blit(&region, rx, ry, BlitOp::Xor),
                        4 => {
                            for y in 0..h {
                                for x in 0..w {
                                    page.set_pixel(
                                        (rx + x as i32) as u32,
                                        (ry + y as i32) as u32,
                                        region.pixel(x, y),
                                    );
                                }
                            }
                        }
                        _ => return Err(BitmapError::InvalidPbmHeader),
                    }
                }
                42 | 43 => {
                    let w = read_be_u32(payload, 0);
                    let h = read_be_u32(payload, 4);
                    let rx = read_be_u32(payload, 8);
                    let ry = read_be_u32(payload, 12);
                    let rflags = payload.get(17).copied().unwrap_or(0);
                    let tpl = if (rflags & 1) == 0 {
                        RefinementTemplate::Template0
                    } else {
                        RefinementTemplate::Template1
                    };
                    let tpgron = ((rflags >> 1) & 1) != 0;
                    let (at, hdr_end) = if tpl == RefinementTemplate::Template0 {
                        (
                            [
                                (
                                    payload.get(18).copied().unwrap_or(0).cast_signed(),
                                    payload.get(19).copied().unwrap_or(0).cast_signed(),
                                ),
                                (
                                    payload.get(20).copied().unwrap_or(0).cast_signed(),
                                    payload.get(21).copied().unwrap_or(0).cast_signed(),
                                ),
                            ],
                            22usize,
                        )
                    } else {
                        (RefinementTemplate::default_at_pixels(), 18usize)
                    };
                    let arith = payload.get(hdr_end..).unwrap_or(&[]);
                    let mut mq = MqDecoder::new(arith);
                    let mut ctx = vec![ContextState::new(); tpl.context_count()];
                    let params = RefinementParams {
                        template: tpl,
                        tpgron,
                        ref_dx: 0,
                        ref_dy: 0,
                        at_pixels: at,
                    };
                    let refined =
                        decode_refinement_bitmap_into(&mut mq, &mut ctx, w, h, &page, &params)?;
                    for y in 0..h {
                        for x in 0..w {
                            page.set_pixel(rx + x, ry + y, refined.pixel(x, y));
                        }
                    }
                }
                49 => {}
                51 => break,
                _ => return Err(BitmapError::InvalidPbmHeader),
            }
        }
        Ok(page)
    }

    #[test]
    fn internal_full_container_roundtrip_all_modes_and_residuals() -> Result<(), BitmapError> {
        // Mixed image: repeated clean glyphs, 1-pixel perturbed glyph (triggers R_I = 1),
        // long horizontal rule, and 1-pixel dust speckles (triggers residual segment).
        let mut img = BitImage::try_new(180, 90)?;
        for k in 0..6u32 {
            let ox = 8 + k * 22;
            let oy = 12 + (k % 2) * 2;
            for y in 0..10u32 {
                img.set_pixel(ox, oy + y, 1);
                img.set_pixel(ox + 8, oy + y, 1);
            }
            for x in 0..=8u32 {
                img.set_pixel(ox + x, oy + 4, 1);
                img.set_pixel(ox + x, oy, 1);
            }
            if k == 2 || k == 5 {
                img.set_pixel(ox + 9, oy + 9, 1); // perturb width (+1) for inline refinement
            }
        }
        for x in 5..175 {
            img.set_pixel(x, 60, 1);
            img.set_pixel(x, 61, 1);
        }
        img.set_pixel(170, 80, 1);
        img.set_pixel(3, 85, 1);

        let modes: &[EncodingMode] = if cfg!(miri) {
            &[EncodingMode::SymbolText, EncodingMode::GenericOnly]
        } else {
            &[EncodingMode::Auto, EncodingMode::SymbolText, EncodingMode::GenericOnly]
        };
        let strategies: &[ResidualStrategy] = if cfg!(miri) {
            &[ResidualStrategy::GenericRegion, ResidualStrategy::RefinementRegion]
        } else {
            &[
                ResidualStrategy::GenericRegion,
                ResidualStrategy::RefinementRegion,
                ResidualStrategy::Auto,
            ]
        };
        for &mode in modes {
            for &res_strat in strategies {
                let cfg =
                    EncoderConfig::default().with_mode(mode).with_residual_strategy(res_strat);
                let jb2 = encode_standalone(&img, &cfg);
                let decoded = decode_standalone_internal(&jb2)?;
                assert_eq!(
                    decoded, img,
                    "internal roundtrip failed mode={mode:?} res={res_strat:?}"
                );
            }
        }

        // Uniform pages.
        let white = BitImage::try_new(64, 48)?;
        assert_eq!(
            decode_standalone_internal(&encode_standalone(&white, &EncoderConfig::default()))?,
            white
        );
        let black = BitImage::new_filled(61, 43)?;
        assert_eq!(
            decode_standalone_internal(&encode_standalone(&black, &EncoderConfig::default()))?,
            black
        );
        Ok(())
    }

    #[test]
    fn public_types_are_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<BitImage>();
        assert_send_sync::<BitmapError>();
        assert_send_sync::<super::ConnectedComponentsConfig>();
        assert_send_sync::<super::ConnectedComponentsError>();
        assert_send_sync::<super::DcciError>();
        assert_send_sync::<super::DcciParams>();
        assert_send_sync::<EncoderConfig>();
        assert_send_sync::<super::GrayscaleError>();
        assert_send_sync::<super::GrayscaleMode>();
        assert_send_sync::<super::GrayscaleOptions>();
        assert_send_sync::<super::PdfJbig2Streams>();
    }
}
