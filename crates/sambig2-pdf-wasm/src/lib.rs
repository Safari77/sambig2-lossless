//! WebAssembly bindings (`wasm-bindgen`) for the `sambig2-pdf-core` lossless JBIG2 PDF/A-2b encoder.
//!
//! Designed to run inside a single-threaded Dedicated Web Worker. Image decoding and EXIF
//! orientation normalization are performed in the browser via
//! `createImageBitmap(..., { imageOrientation: 'from-image' })` and `OffscreenCanvas`, while
//! alpha compositing, grayscale conversion, optional 2x DCCI upscaling, binarization, JBIG2
//! PDF/A-2b encoding, and lossless WebP (`VP8L`) encoding execute in WebAssembly.

#![deny(unsafe_code)]

use std::{borrow::Cow, error::Error, fmt};

use sambig2_pdf_core::{
    BitImage, ConnectedComponentsConfig, DcciParams, EncoderConfig, EncodingMode, GrayscaleMode,
    GrayscaleOptions, PdfMetadata, PdfTimestamp, ResidualStrategy, WolfJolionConfig,
    detect_grayscale_options, encode_bitimage_lossless_webp, encode_luma_lossless_webp,
    encode_pdf_document_with_metadata, fixed_threshold_binarize, remove_small_components,
    rgba_to_grayscale, try_convert_already_binary_luma, upscale_dcci_2x_with_params,
    wolf_jolion_binarize,
};
use serde::Deserialize;
use wasm_bindgen::prelude::*;

/// Binarization strategy exposed to browser callers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BinarizeMode {
    /// Preserve strictly 2-color images bit-exactly; apply Wolf-Jolion adaptive thresholding otherwise.
    #[default]
    Auto,
    /// Always apply Wolf-Jolion local adaptive thresholding.
    WolfJolion,
    /// Apply a fixed global luminance threshold (`0..=255`).
    Threshold,
}

/// JBIG2 page encoding mode exposed to browser callers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EncodingModeOption {
    /// Compare Symbol Dictionary + Text Region + Residual against Generic Region and keep smaller.
    #[default]
    Auto,
    /// Always use Symbol Dictionary + Text Region + Residual when symbol clusters exist.
    SymbolText,
    /// Encode every non-uniform page as a single lossless Generic Region (Type 38).
    GenericOnly,
}

impl From<EncodingModeOption> for EncodingMode {
    fn from(mode: EncodingModeOption) -> Self {
        match mode {
            EncodingModeOption::Auto => Self::Auto,
            EncodingModeOption::SymbolText => Self::SymbolText,
            EncodingModeOption::GenericOnly => Self::GenericOnly,
        }
    }
}

/// Residual closure strategy exposed to browser callers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ResidualStrategyOption {
    /// Evaluate cropped Generic Region (`OR`/`XOR`) and Type 42 Refinement when cost-effective
    /// and keep smaller (skips Type 42 when residual ink exceeds text ink on subset diffs or
    /// remaining payload budget is below 18 bytes).
    #[default]
    Auto,
    /// Always emit a cropped Generic Region (Type 38) residual.
    GenericRegion,
    /// Always emit a full-page Generic Refinement Region (Type 42) residual.
    RefinementRegion,
}

impl From<ResidualStrategyOption> for ResidualStrategy {
    fn from(strategy: ResidualStrategyOption) -> Self {
        match strategy {
            ResidualStrategyOption::Auto => Self::Auto,
            ResidualStrategyOption::GenericRegion => Self::GenericRegion,
            ResidualStrategyOption::RefinementRegion => Self::RefinementRegion,
        }
    }
}

/// Color-to-grayscale conversion strategy exposed to browser callers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum GrayscaleModeOption {
    /// Automatically detect the best grayscale mode per image while respecting `alphaMatte` and `invert`.
    Auto,
    /// ITU-R BT.709 perceptual luma matching sRGB / browser Canvas primaries.
    #[default]
    Bt709,
    /// ITU-R BT.601 luma matching legacy JPEG `YCbCr`.
    Bt601,
    /// `min(R, G, B)` — boosts contrast of colored inks on white paper.
    MinChannel,
    /// `max(R, G, B)` — drops out colored highlighters/stamps over black ink.
    MaxChannel,
    /// Red channel only — drops out red form lines/stamps.
    RedChannel,
    /// Green channel only — fast luma approximation with low Bayer-sensor noise.
    GreenChannel,
    /// Blue channel only — drops out blue ruled lines.
    BlueChannel,
    /// Projects RGB onto its 1st principal component and maps background toward white.
    AutoPca,
}

impl GrayscaleModeOption {
    const fn to_explicit_mode(self) -> Option<GrayscaleMode> {
        match self {
            Self::Auto => None,
            Self::Bt709 => Some(GrayscaleMode::Bt709),
            Self::Bt601 => Some(GrayscaleMode::Bt601),
            Self::MinChannel => Some(GrayscaleMode::MinChannel),
            Self::MaxChannel => Some(GrayscaleMode::MaxChannel),
            Self::RedChannel => Some(GrayscaleMode::RedChannel),
            Self::GreenChannel => Some(GrayscaleMode::GreenChannel),
            Self::BlueChannel => Some(GrayscaleMode::BlueChannel),
            Self::AutoPca => Some(GrayscaleMode::AutoPca),
        }
    }
}

/// Pixel representation saved when exporting lossless WebP.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WebpModeOption {
    /// Encode the final binarized 1-bit monochrome bitmap (after optional DCCI and despeckle).
    #[default]
    Binarized,
    /// Encode the pre-binarization 8-bit grayscale buffer (after grayscale conversion and optional DCCI).
    Grayscale,
}

const fn default_dcci_threshold() -> f32 {
    1.15
}

const fn default_dcci_exponent() -> u32 {
    5
}

const fn default_dcci_zoom_ratio() -> u32 {
    DcciParams::SUPPORTED_ZOOM_RATIO
}

/// DCCI upscaling parameters accepted inside [`SessionOptions`].
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct DcciOptions {
    /// Edge-dominance ratio threshold `T` (default `1.15`, must be finite and `>= 1.0`).
    #[serde(default = "default_dcci_threshold")]
    pub threshold: f32,
    /// Gradient weighting exponent `k` (default `5`).
    #[serde(default = "default_dcci_exponent")]
    pub exponent: u32,
    /// Upscaling zoom factor (currently only `2` is supported).
    #[serde(default = "default_dcci_zoom_ratio")]
    pub zoom_ratio: u32,
}

impl Default for DcciOptions {
    fn default() -> Self {
        Self {
            threshold: default_dcci_threshold(),
            exponent: default_dcci_exponent(),
            zoom_ratio: default_dcci_zoom_ratio(),
        }
    }
}

const fn default_alpha_matte() -> u8 {
    255
}

const fn default_wolf_window_size() -> u32 {
    15
}

const fn default_wolf_k() -> f32 {
    0.5
}

const fn default_threshold() -> u8 {
    128
}

const fn default_true() -> bool {
    true
}

/// JSON configuration accepted by [`PdfSession::new`].
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionOptions {
    /// Color-to-grayscale conversion strategy applied before upscaling/binarization.
    pub grayscale_mode: GrayscaleModeOption,
    /// Background matte gray level (`0..=255`, default `255`) for compositing translucent RGBA pixels.
    #[serde(default = "default_alpha_matte")]
    pub alpha_matte: u8,
    /// Inverts grayscale luminance (`255 - y`) for light-on-dark images before upscaling/binarization.
    pub invert: bool,
    /// Optional 2x DCCI grayscale upscaling configuration applied prior to binarization.
    pub dcci: Option<DcciOptions>,
    /// Pixel stage saved by [`encode_lossless_webp`] (`"binarized"` or `"grayscale"`).
    pub webp_mode: WebpModeOption,
    /// Binarization mode (`"auto"`, `"wolfJolion"`, or `"threshold"`).
    pub binarize: BinarizeMode,
    /// Wolf-Jolion adaptive window size in pixels (default `15`).
    #[serde(default = "default_wolf_window_size")]
    pub wolf_window_size: u32,
    /// Wolf-Jolion contrast sensitivity `k` (default `0.5`).
    #[serde(default = "default_wolf_k")]
    pub wolf_k: f32,
    /// Fixed luminance threshold `0..=255` used when `binarize == "threshold"` (default `128`).
    #[serde(default = "default_threshold")]
    pub threshold: u8,
    /// Optional 4-connected small-component despeckle area threshold in pixels.
    pub despeckle_area: Option<u32>,
    /// JBIG2 page encoding mode (`"auto"`, `"symbolText"`, or `"genericOnly"`).
    pub mode: EncodingModeOption,
    /// JBIG2 residual closure strategy (`"auto"`, `"genericRegion"`, or `"refinementRegion"`).
    pub residual: ResidualStrategyOption,
    /// Enable near-match clustering and inline symbol refinement (`R_I = 1`, default `true`).
    #[serde(default = "default_true")]
    pub inline_refinement: bool,
    /// Enable `TPGDON` typical prediction on Generic Region segments (default `true`).
    #[serde(default = "default_true")]
    pub tpgdon: bool,
    /// Target page resolution in DPI (used for JBIG2 Page Info and PDF `/MediaBox`).
    pub dpi: Option<u32>,
    /// Optional PDF `/Info /Title` and XMP `dc:title`.
    pub title: Option<String>,
    /// Optional PDF `/Info /Author` and XMP `dc:creator`.
    pub author: Option<String>,
    /// Optional PDF `/Info /Creator` and XMP `xmp:CreatorTool`.
    pub creator: Option<String>,
    /// Optional PDF `/Info /Producer` and XMP `pdf:Producer`.
    pub producer: Option<String>,
    /// Optional ISO 8601 creation timestamp (`YYYY-MM-DDTHH:MM:SSZ` or `±HH:MM`).
    pub creation_date: Option<String>,
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            grayscale_mode: GrayscaleModeOption::Bt709,
            alpha_matte: default_alpha_matte(),
            invert: false,
            dcci: None,
            webp_mode: WebpModeOption::Binarized,
            binarize: BinarizeMode::Auto,
            wolf_window_size: default_wolf_window_size(),
            wolf_k: default_wolf_k(),
            threshold: default_threshold(),
            despeckle_area: None,
            mode: EncodingModeOption::Auto,
            residual: ResidualStrategyOption::Auto,
            inline_refinement: true,
            tpgdon: true,
            dpi: None,
            title: None,
            author: None,
            creator: None,
            producer: None,
            creation_date: None,
        }
    }
}

/// Structured error produced by [`SessionCore`] and [`PdfSession`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionError {
    /// Provided JSON options string or parameter value is invalid.
    InvalidOptions(String),
    /// Image width or height is zero or overflows byte-size calculations.
    InvalidDimensions {
        /// Supplied image width in pixels.
        width: u32,
        /// Supplied image height in pixels.
        height: u32,
    },
    /// Pixel slice length matches neither `width * height` (luma) nor `width * height * 4` (RGBA).
    InvalidPixelBuffer {
        /// Expected byte count for 8-bit grayscale luma.
        expected_luma: usize,
        /// Expected byte count for 8-bit RGBA.
        expected_rgba: usize,
        /// Actual byte count supplied.
        actual: usize,
    },
    /// Binarization of a page failed.
    BinarizationFailed(String),
    /// Lossless WebP encoding of a page failed.
    WebpEncodingFailed(String),
    /// Attempted to finish a PDF session without adding any pages.
    EmptySession,
}

impl SessionError {
    /// Machine-readable error code attached to the thrown JS `Error` object as `.code`.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidOptions(_) => "INVALID_OPTIONS",
            Self::InvalidDimensions { .. } => "INVALID_DIMENSIONS",
            Self::InvalidPixelBuffer { .. } => "INVALID_PIXEL_BUFFER",
            Self::BinarizationFailed(_) => "BINARIZATION_FAILED",
            Self::WebpEncodingFailed(_) => "WEBP_ENCODING_FAILED",
            Self::EmptySession => "EMPTY_SESSION",
        }
    }
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOptions(msg) => write!(f, "invalid encoder options: {msg}"),
            Self::InvalidDimensions { width, height } => {
                write!(f, "invalid image dimensions {width}x{height}")
            }
            Self::InvalidPixelBuffer { expected_luma, expected_rgba, actual } => write!(
                f,
                "invalid pixel buffer length {actual}: expected {expected_luma} (8-bit luma) or {expected_rgba} (RGBA)"
            ),
            Self::BinarizationFailed(msg) => write!(f, "failed to binarize page: {msg}"),
            Self::WebpEncodingFailed(msg) => write!(f, "failed to encode lossless WebP: {msg}"),
            Self::EmptySession => f.write_str("cannot build PDF with zero pages"),
        }
    }
}

impl Error for SessionError {}

/// Result of binarizing a single raw pixel buffer via [`SessionCore::binarize_pixels`].
#[derive(Debug)]
pub struct BinarizeOutcome {
    /// Packed MSB-first 1-bit monochrome bitmap (`1` = foreground, `0` = background).
    pub bitmap: BitImage,
    /// `true` when `binarize == "auto"` detected strictly `{0, 255}` input and skipped Wolf-Jolion.
    pub used_exact_binary: bool,
    /// Total 4-connected foreground pixels removed by despeckling (`0` when disabled or none removed).
    pub despeckled_pixels: u64,
    /// Resolved [`GrayscaleMode`] when `grayscaleMode == "auto"` was active, or `None` otherwise.
    pub detected_grayscale_mode: Option<GrayscaleMode>,
}

/// Result of encoding a single raw pixel buffer to lossless WebP via [`SessionCore::encode_webp_pixels`].
#[derive(Debug)]
pub struct WebpOutcome {
    /// Complete lossless WebP (`VP8L`) file bytes.
    pub bytes: Vec<u8>,
    /// Output image width in pixels.
    pub width: u32,
    /// Output image height in pixels.
    pub height: u32,
    /// Uncompressed reference byte count (`BitImage` packed bytes or 8-bit grayscale bytes).
    pub raw_bytes: usize,
    /// Resolved [`GrayscaleMode`] when `grayscaleMode == "auto"` was active, or `None` otherwise.
    pub detected_grayscale_mode: Option<GrayscaleMode>,
}

struct PreparedGrayscale<'a> {
    luma: Cow<'a, [u8]>,
    width: u32,
    height: u32,
    effective_wolf: WolfJolionConfig,
    detected_grayscale_mode: Option<GrayscaleMode>,
}

/// Pure-Rust streaming PDF encoding state shared between unit tests and [`PdfSession`].
#[derive(Debug)]
pub struct SessionCore {
    grayscale_mode: GrayscaleModeOption,
    alpha_matte: u8,
    invert: bool,
    dcci: Option<DcciParams>,
    webp_mode: WebpModeOption,
    binarize: BinarizeMode,
    wolf_config: WolfJolionConfig,
    threshold: u8,
    despeckle_area: Option<u32>,
    encoder_config: EncoderConfig,
    title: Option<String>,
    author: Option<String>,
    creator: Option<String>,
    producer: Option<String>,
    creation_date: Option<PdfTimestamp>,
    pages: Vec<BitImage>,
    raw_bitmap_bytes: usize,
    last_detected_grayscale_mode: Option<GrayscaleMode>,
}

impl SessionCore {
    /// Creates a new encoding session from optional JSON [`SessionOptions`].
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::InvalidOptions`] if JSON parsing or option validation fails.
    pub fn from_options_json(options_json: Option<&str>) -> Result<Self, SessionError> {
        let opts = match options_json {
            Some(raw) if !raw.trim().is_empty() => serde_json::from_str::<SessionOptions>(raw)
                .map_err(|err| SessionError::InvalidOptions(err.to_string()))?,
            _ => SessionOptions::default(),
        };
        Self::from_options(opts)
    }

    /// Creates a new encoding session from validated [`SessionOptions`].
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::InvalidOptions`] if Wolf-Jolion parameters or `creation_date` are invalid.
    pub fn from_options(opts: SessionOptions) -> Result<Self, SessionError> {
        let wolf_config = WolfJolionConfig::new(opts.wolf_window_size, opts.wolf_k)
            .map_err(|err| SessionError::InvalidOptions(err.to_string()))?;

        let dcci = match opts.dcci {
            Some(d) => Some(
                DcciParams::new(d.threshold, d.exponent, d.zoom_ratio)
                    .map_err(|err| SessionError::InvalidOptions(err.to_string()))?,
            ),
            None => None,
        };

        let creation_date = match opts.creation_date.as_deref() {
            Some(raw) if !raw.trim().is_empty() => Some(
                raw.parse::<PdfTimestamp>()
                    .map_err(|err| SessionError::InvalidOptions(err.to_string()))?,
            ),
            _ => None,
        };

        let mut encoder_config = EncoderConfig::new()
            .with_mode(opts.mode.into())
            .with_residual_strategy(opts.residual.into())
            .with_inline_refinement(opts.inline_refinement)
            .with_tpgdon(opts.tpgdon);

        if let Some(dpi) = opts.dpi
            && dpi > 0
        {
            encoder_config = encoder_config.with_dpi(dpi, dpi);
        }

        let normalize_opt_str = |s: Option<String>| -> Option<String> {
            s.and_then(|val| {
                let trimmed = val.trim();
                if trimmed.is_empty() { None } else { Some(trimmed.to_owned()) }
            })
        };

        Ok(Self {
            grayscale_mode: opts.grayscale_mode,
            alpha_matte: opts.alpha_matte,
            invert: opts.invert,
            dcci,
            webp_mode: opts.webp_mode,
            binarize: opts.binarize,
            wolf_config,
            threshold: opts.threshold,
            despeckle_area: opts.despeckle_area,
            encoder_config,
            title: normalize_opt_str(opts.title),
            author: normalize_opt_str(opts.author),
            creator: normalize_opt_str(opts.creator),
            producer: normalize_opt_str(opts.producer),
            creation_date,
            pages: Vec::new(),
            raw_bitmap_bytes: 0,
            last_detected_grayscale_mode: None,
        })
    }

    /// Returns the number of binarized pages buffered in this session.
    #[must_use]
    pub const fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Returns total packed 1-bit bitmap bytes currently held across all added pages.
    #[must_use]
    pub const fn raw_bitmap_bytes(&self) -> usize {
        self.raw_bitmap_bytes
    }

    /// Returns the auto-detected [`GrayscaleMode`] from the most recently added page
    /// when `grayscaleMode == "auto"`, or `None` otherwise.
    #[must_use]
    pub const fn last_detected_grayscale_mode(&self) -> Option<GrayscaleMode> {
        self.last_detected_grayscale_mode
    }

    fn prepare_grayscale_pixels<'a>(
        &self,
        pixels: &'a [u8],
        width: u32,
        height: u32,
    ) -> Result<PreparedGrayscale<'a>, SessionError> {
        if width == 0 || height == 0 {
            return Err(SessionError::InvalidDimensions { width, height });
        }
        let pixel_count = (width as usize)
            .checked_mul(height as usize)
            .ok_or(SessionError::InvalidDimensions { width, height })?;
        let rgba_len =
            pixel_count.checked_mul(4).ok_or(SessionError::InvalidDimensions { width, height })?;

        let (luma, detected_grayscale_mode): (Cow<'a, [u8]>, Option<GrayscaleMode>) =
            if pixels.len() == pixel_count {
                let detected = if self.grayscale_mode == GrayscaleModeOption::Auto {
                    Some(GrayscaleMode::Bt709)
                } else {
                    None
                };
                if self.invert {
                    (Cow::Owned(pixels.iter().map(|&y| y ^ 0xFF).collect()), detected)
                } else {
                    (Cow::Borrowed(pixels), detected)
                }
            } else if pixels.len() == rgba_len {
                let (resolved_mode, detected) = match self.grayscale_mode.to_explicit_mode() {
                    Some(mode) => (mode, None),
                    None => {
                        let auto =
                            detect_grayscale_options(pixels, width as usize, height as usize)
                                .map_err(|err| SessionError::BinarizationFailed(err.to_string()))?;
                        (auto.mode, Some(auto.mode))
                    }
                };
                let gray_opts = GrayscaleOptions::new()
                    .with_mode(resolved_mode)
                    .with_alpha_matte(self.alpha_matte)
                    .with_invert(self.invert);
                let converted = rgba_to_grayscale(pixels, gray_opts)
                    .map_err(|err| SessionError::BinarizationFailed(err.to_string()))?;
                (Cow::Owned(converted), detected)
            } else {
                return Err(SessionError::InvalidPixelBuffer {
                    expected_luma: pixel_count,
                    expected_rgba: rgba_len,
                    actual: pixels.len(),
                });
            };

        if let Some(dcci) = self.dcci {
            let up_w = width
                .checked_mul(dcci.zoom_ratio)
                .ok_or(SessionError::InvalidDimensions { width, height })?;
            let up_h = height
                .checked_mul(dcci.zoom_ratio)
                .ok_or(SessionError::InvalidDimensions { width, height })?;
            let upscaled =
                upscale_dcci_2x_with_params(&luma, width as usize, height as usize, dcci)
                    .map_err(|err| SessionError::BinarizationFailed(err.to_string()))?;
            let scaled_wolf = WolfJolionConfig::new(
                dcci.scaled_wolf_window_size(self.wolf_config.window_size),
                self.wolf_config.k,
            )
            .map_err(|err| SessionError::BinarizationFailed(err.to_string()))?;
            Ok(PreparedGrayscale {
                luma: Cow::Owned(upscaled),
                width: up_w,
                height: up_h,
                effective_wolf: scaled_wolf,
                detected_grayscale_mode,
            })
        } else {
            Ok(PreparedGrayscale {
                luma,
                width,
                height,
                effective_wolf: self.wolf_config,
                detected_grayscale_mode,
            })
        }
    }

    /// Validates dimensions, converts RGBA input to grayscale (with optional auto-detection and
    /// 2x DCCI upscaling), binarizes into a 1-bit [`BitImage`], and applies optional despeckling.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError`] if dimensions are zero/overflow, `pixels.len()` does not match
    /// 8-bit luma (`width * height`) or RGBA (`width * height * 4`), or binarization fails.
    pub fn binarize_pixels(
        &self,
        pixels: &[u8],
        width: u32,
        height: u32,
    ) -> Result<BinarizeOutcome, SessionError> {
        let prepared = self.prepare_grayscale_pixels(pixels, width, height)?;
        let (mut bit_img, used_exact_binary) = self.binarize_luma_with_info(
            &prepared.luma,
            prepared.width,
            prepared.height,
            &prepared.effective_wolf,
        )?;

        let despeckled_pixels = match self.despeckle_area {
            Some(area) if area > 1 => {
                remove_small_components(&mut bit_img, &ConnectedComponentsConfig::new(area))
            }
            _ => 0,
        };

        Ok(BinarizeOutcome {
            bitmap: bit_img,
            used_exact_binary,
            despeckled_pixels,
            detected_grayscale_mode: prepared.detected_grayscale_mode,
        })
    }

    /// Encodes a single raw pixel buffer (`width * height` luma or `width * height * 4` RGBA)
    /// into a lossless WebP (`VP8L`) image using `webp_mode` (`binarized` or `grayscale`).
    ///
    /// # Errors
    ///
    /// Returns [`SessionError`] on invalid dimensions/buffer length, binarization error,
    /// or lossless WebP encoding failure.
    pub fn encode_webp_pixels(
        &self,
        pixels: &[u8],
        width: u32,
        height: u32,
    ) -> Result<WebpOutcome, SessionError> {
        match self.webp_mode {
            WebpModeOption::Grayscale => {
                let prepared = self.prepare_grayscale_pixels(pixels, width, height)?;
                let bytes =
                    encode_luma_lossless_webp(&prepared.luma, prepared.width, prepared.height)
                        .map_err(|err| SessionError::WebpEncodingFailed(err.to_string()))?;
                Ok(WebpOutcome {
                    bytes,
                    width: prepared.width,
                    height: prepared.height,
                    raw_bytes: prepared.luma.len(),
                    detected_grayscale_mode: prepared.detected_grayscale_mode,
                })
            }
            WebpModeOption::Binarized => {
                let outcome = self.binarize_pixels(pixels, width, height)?;
                let bytes = encode_bitimage_lossless_webp(&outcome.bitmap)
                    .map_err(|err| SessionError::WebpEncodingFailed(err.to_string()))?;
                Ok(WebpOutcome {
                    bytes,
                    width: outcome.bitmap.width(),
                    height: outcome.bitmap.height(),
                    raw_bytes: outcome.bitmap.as_bytes().len(),
                    detected_grayscale_mode: outcome.detected_grayscale_mode,
                })
            }
        }
    }

    /// Binarizes raw upright `pixels` (`width * height` 8-bit luma or `width * height * 4` RGBA)
    /// into a packed 1-bit [`BitImage`] and drops any temporary pixel buffer immediately.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError`] if dimensions are zero/overflow, `pixels.len()` does not match
    /// luma or RGBA byte counts, or binarization fails.
    pub fn add_page(&mut self, pixels: &[u8], width: u32, height: u32) -> Result<(), SessionError> {
        let outcome = self.binarize_pixels(pixels, width, height)?;
        self.last_detected_grayscale_mode = outcome.detected_grayscale_mode;
        self.raw_bitmap_bytes =
            self.raw_bitmap_bytes.saturating_add(outcome.bitmap.as_bytes().len());
        self.pages.push(outcome.bitmap);
        Ok(())
    }

    fn binarize_luma_with_info(
        &self,
        luma: &[u8],
        width: u32,
        height: u32,
        wolf_config: &WolfJolionConfig,
    ) -> Result<(BitImage, bool), SessionError> {
        let res = match self.binarize {
            BinarizeMode::Auto => {
                if let Some(exact) = try_convert_already_binary_luma(luma, width, height)
                    .map_err(|err| SessionError::BinarizationFailed(err.to_string()))?
                {
                    Ok((exact, true))
                } else {
                    wolf_jolion_binarize(luma, width, height, wolf_config).map(|img| (img, false))
                }
            }
            BinarizeMode::WolfJolion => {
                wolf_jolion_binarize(luma, width, height, wolf_config).map(|img| (img, false))
            }
            BinarizeMode::Threshold => {
                fixed_threshold_binarize(luma, width, height, self.threshold)
                    .map(|img| (img, false))
            }
        };
        res.map_err(|err| SessionError::BinarizationFailed(err.to_string()))
    }

    /// Encodes all added pages into a single lossless JBIG2 PDF/A-2b document using `fallback_now`
    /// when no explicit creation timestamp was configured.
    ///
    /// # Errors
    ///
    /// Returns [`SessionError::EmptySession`] if no pages were added.
    pub fn finish_with_timestamp(
        self,
        fallback_now: PdfTimestamp,
    ) -> Result<Vec<u8>, SessionError> {
        if self.pages.is_empty() {
            return Err(SessionError::EmptySession);
        }

        let default_app = concat!("sambig2-lossless ", env!("CARGO_PKG_VERSION"));
        let creation_date = self.creation_date.unwrap_or(fallback_now);
        let mut metadata = PdfMetadata::new()
            .with_creator(self.creator.as_deref().unwrap_or(default_app))
            .with_producer(self.producer.as_deref().unwrap_or(default_app))
            .with_creation_date(creation_date)
            .with_mod_date(creation_date);
        if let Some(title) = self.title {
            metadata = metadata.with_title(title);
        }
        if let Some(author) = self.author {
            metadata = metadata.with_author(author);
        }

        Ok(encode_pdf_document_with_metadata(&self.pages, &self.encoder_config, &metadata))
    }
}

fn current_utc_timestamp() -> PdfTimestamp {
    #[cfg(target_arch = "wasm32")]
    {
        let ms = js_sys::Date::now();
        let secs = if ms.is_finite() && ms >= 0.0 { (ms / 1000.0) as u64 } else { 0 };
        PdfTimestamp::from_unix_secs_utc(secs)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        PdfTimestamp::now_utc()
    }
}

fn to_js_error(err: &SessionError) -> JsValue {
    let js_err = js_sys::Error::new(&err.to_string());
    let _ =
        js_sys::Reflect::set(&js_err, &JsValue::from_str("code"), &JsValue::from_str(err.code()));
    js_err.into()
}

/// Stateful streaming PDF/A-2b builder exposed to JavaScript via `wasm-bindgen`.
///
/// Each call to [`PdfSession::add_page`] binarizes the incoming pixel buffer immediately into
/// a compact 1-bit bitmap and drops the raw buffer before the next page is decoded.
#[wasm_bindgen]
pub struct PdfSession {
    core: SessionCore,
}

#[wasm_bindgen]
impl PdfSession {
    /// Creates a new PDF encoding session from an optional JSON options string.
    ///
    /// # Errors
    ///
    /// Rejects with a JS `Error` (with `.code = "INVALID_OPTIONS"`) if JSON or options fail
    /// validation.
    #[wasm_bindgen(constructor)]
    pub fn new(options_json: Option<String>) -> Result<Self, JsValue> {
        let core =
            SessionCore::from_options_json(options_json.as_deref()).map_err(|e| to_js_error(&e))?;
        Ok(Self { core })
    }

    /// Returns the number of pages currently buffered in this session.
    #[must_use]
    #[wasm_bindgen(getter)]
    pub fn page_count(&self) -> u32 {
        u32::try_from(self.core.page_count()).unwrap_or(u32::MAX)
    }

    /// Returns total packed 1-bit bitmap bytes currently held across added pages.
    #[must_use]
    #[wasm_bindgen(getter)]
    pub fn raw_bitmap_bytes(&self) -> u32 {
        u32::try_from(self.core.raw_bitmap_bytes()).unwrap_or(u32::MAX)
    }

    /// Returns the camelCase grayscale mode selected by `grayscaleMode == "auto"` for the
    /// most recently added page, or `undefined` when an explicit grayscale mode was configured.
    #[must_use]
    #[wasm_bindgen(getter)]
    pub fn last_detected_grayscale_mode(&self) -> Option<String> {
        self.core.last_detected_grayscale_mode().map(|m| m.as_camel_case().to_owned())
    }

    /// Accepts upright decoded raw pixels (`width * height` 8-bit grayscale luma or
    /// `width * height * 4` RGBA) from the browser, immediately binarizes the page to 1-bit,
    /// and drops the temporary buffer.
    ///
    /// # Errors
    ///
    /// Rejects with a JS `Error` carrying `.code` (`INVALID_DIMENSIONS`, `INVALID_PIXEL_BUFFER`,
    /// or `BINARIZATION_FAILED`) on invalid input.
    pub fn add_page(&mut self, pixels: &[u8], width: u32, height: u32) -> Result<(), JsValue> {
        self.core.add_page(pixels, width, height).map_err(|e| to_js_error(&e))
    }

    /// Runs JBIG2 encoding (including cross-page `/JBIG2Globals` dictionary sharing when
    /// beneficial) and returns the finished PDF/A-2b document bytes.
    ///
    /// # Errors
    ///
    /// Rejects with a JS `Error` (`.code = "EMPTY_SESSION"`) if no pages were added.
    pub fn finish(self) -> Result<Vec<u8>, JsValue> {
        self.core.finish_with_timestamp(current_utc_timestamp()).map_err(|e| to_js_error(&e))
    }
}

/// Binarized 1-bit preview bitmap and diagnostics returned by [`preview_binarize`].
#[wasm_bindgen]
pub struct PreviewBitmap {
    bitmap: BitImage,
    foreground_pixels: u32,
    used_exact_binary: bool,
    despeckled_pixels: u32,
    detected_grayscale_mode: Option<GrayscaleMode>,
}

#[wasm_bindgen]
impl PreviewBitmap {
    /// Returns the preview width in pixels.
    #[must_use]
    #[wasm_bindgen(getter)]
    pub fn width(&self) -> u32 {
        self.bitmap.width()
    }

    /// Returns the preview height in pixels.
    #[must_use]
    #[wasm_bindgen(getter)]
    pub fn height(&self) -> u32 {
        self.bitmap.height()
    }

    /// Returns the row stride in bytes (`ceil(width / 8)`).
    #[must_use]
    #[wasm_bindgen(getter)]
    pub fn stride(&self) -> u32 {
        u32::try_from(self.bitmap.stride()).unwrap_or(u32::MAX)
    }

    /// Returns the number of foreground (`1` / black) pixels after binarization and despeckling.
    #[must_use]
    #[wasm_bindgen(getter)]
    pub fn foreground_pixels(&self) -> u32 {
        self.foreground_pixels
    }

    /// Returns `true` when `binarize == "auto"` preserved strictly `{0, 255}` input without Wolf-Jolion.
    #[must_use]
    #[wasm_bindgen(getter)]
    pub fn used_exact_binary(&self) -> bool {
        self.used_exact_binary
    }

    /// Returns the number of foreground pixels removed by small-component despeckling.
    #[must_use]
    #[wasm_bindgen(getter)]
    pub fn despeckled_pixels(&self) -> u32 {
        self.despeckled_pixels
    }

    /// Returns the camelCase grayscale mode selected when `grayscaleMode == "auto"`, or `undefined`.
    #[must_use]
    #[wasm_bindgen(getter)]
    pub fn detected_grayscale_mode(&self) -> Option<String> {
        self.detected_grayscale_mode.map(|m| m.as_camel_case().to_owned())
    }

    /// Consumes this preview bitmap and returns its packed MSB-first 1-bit rows (`1` = black, `0` = white).
    #[must_use]
    pub fn into_packed_bits(self) -> Vec<u8> {
        self.bitmap.as_bytes().to_vec()
    }
}

/// Lossless WebP (`VP8L`) image and diagnostics returned by [`encode_lossless_webp`].
#[wasm_bindgen]
pub struct WebpResult {
    bytes: Vec<u8>,
    width: u32,
    height: u32,
    raw_bytes: u32,
    detected_grayscale_mode: Option<GrayscaleMode>,
}

#[wasm_bindgen]
impl WebpResult {
    /// Returns the encoded WebP image width in pixels.
    #[must_use]
    #[wasm_bindgen(getter)]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Returns the encoded WebP image height in pixels.
    #[must_use]
    #[wasm_bindgen(getter)]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Returns the uncompressed reference byte size (`BitImage` packed bytes or 8-bit grayscale bytes).
    #[must_use]
    #[wasm_bindgen(getter)]
    pub fn raw_bytes(&self) -> u32 {
        self.raw_bytes
    }

    /// Returns the camelCase grayscale mode selected when `grayscaleMode == "auto"`, or `undefined`.
    #[must_use]
    #[wasm_bindgen(getter)]
    pub fn detected_grayscale_mode(&self) -> Option<String> {
        self.detected_grayscale_mode.map(|m| m.as_camel_case().to_owned())
    }

    /// Consumes this result and returns the complete lossless WebP (`VP8L`) file bytes.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

/// Binarizes a single raw pixel buffer (`width * height` 8-bit luma or `width * height * 4` RGBA)
/// using the same pipeline and [`SessionOptions`] as [`PdfSession::add_page`].
///
/// # Errors
///
/// Rejects with a JS `Error` carrying `.code` (`INVALID_OPTIONS`, `INVALID_DIMENSIONS`,
/// `INVALID_PIXEL_BUFFER`, or `BINARIZATION_FAILED`) on invalid input.
#[wasm_bindgen]
pub fn preview_binarize(
    pixels: &[u8],
    width: u32,
    height: u32,
    options_json: Option<String>,
) -> Result<PreviewBitmap, JsValue> {
    let session =
        SessionCore::from_options_json(options_json.as_deref()).map_err(|e| to_js_error(&e))?;
    let outcome = session.binarize_pixels(pixels, width, height).map_err(|e| to_js_error(&e))?;
    let foreground_pixels = u32::try_from(outcome.bitmap.count_ones()).unwrap_or(u32::MAX);
    let despeckled_pixels = u32::try_from(outcome.despeckled_pixels).unwrap_or(u32::MAX);
    Ok(PreviewBitmap {
        bitmap: outcome.bitmap,
        foreground_pixels,
        used_exact_binary: outcome.used_exact_binary,
        despeckled_pixels,
        detected_grayscale_mode: outcome.detected_grayscale_mode,
    })
}

/// Encodes a single raw pixel buffer (`width * height` 8-bit luma or `width * height * 4` RGBA)
/// into a lossless WebP (`VP8L`) image using [`SessionOptions`] (`webpMode`: `"binarized"` or `"grayscale"`).
///
/// # Errors
///
/// Rejects with a JS `Error` carrying `.code` (`INVALID_OPTIONS`, `INVALID_DIMENSIONS`,
/// `INVALID_PIXEL_BUFFER`, `BINARIZATION_FAILED`, or `WEBP_ENCODING_FAILED`) on invalid input.
#[wasm_bindgen]
pub fn encode_lossless_webp(
    pixels: &[u8],
    width: u32,
    height: u32,
    options_json: Option<String>,
) -> Result<WebpResult, JsValue> {
    let session =
        SessionCore::from_options_json(options_json.as_deref()).map_err(|e| to_js_error(&e))?;
    let outcome = session.encode_webp_pixels(pixels, width, height).map_err(|e| to_js_error(&e))?;
    let raw_bytes = u32::try_from(outcome.raw_bytes).unwrap_or(u32::MAX);
    Ok(WebpResult {
        bytes: outcome.bytes,
        width: outcome.width,
        height: outcome.height,
        raw_bytes,
        detected_grayscale_mode: outcome.detected_grayscale_mode,
    })
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use sambig2_pdf_core::{BitImage, PdfTimestamp};

    use super::{SessionCore, SessionError};

    fn has_tool(prog: &str) -> bool {
        Command::new(prog)
            .arg("--version")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok()
            || Command::new(prog)
                .arg("-v")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok()
    }

    #[test]
    fn validates_options_dimensions_and_empty_session() {
        let bad_json = SessionCore::from_options_json(Some("{bad"));
        assert!(matches!(bad_json, Err(SessionError::InvalidOptions(_))));

        let unknown_field = SessionCore::from_options_json(Some(r#"{"unknownKey": 1}"#));
        assert!(matches!(unknown_field, Err(SessionError::InvalidOptions(_))));

        let bad_win = SessionCore::from_options_json(Some(r#"{"wolfWindowSize": 0}"#));
        assert!(matches!(bad_win, Err(SessionError::InvalidOptions(_))));

        let bad_ts = SessionCore::from_options_json(Some(r#"{"creationDate": "not-a-date"}"#));
        assert!(matches!(bad_ts, Err(SessionError::InvalidOptions(_))));

        let Ok(mut sess) = SessionCore::from_options_json(None) else {
            unreachable!("default options must parse");
        };
        assert!(matches!(
            sess.add_page(&[], 0, 10),
            Err(SessionError::InvalidDimensions { width: 0, height: 10 })
        ));
        assert!(matches!(
            sess.add_page(&[255u8; 5], 4, 4),
            Err(SessionError::InvalidPixelBuffer {
                expected_luma: 16,
                expected_rgba: 64,
                actual: 5
            })
        ));
        assert!(matches!(
            sess.finish_with_timestamp(PdfTimestamp::from_unix_secs_utc(0)),
            Err(SessionError::EmptySession)
        ));
    }

    #[test]
    fn transparent_rgba_flattens_to_white_and_luma_encodes_multipage_pdfa2b()
    -> Result<(), SessionError> {
        let w = 48u32;
        let h = 48u32;

        // Page 1: RGBA with completely transparent background (0,0,0,0) and opaque black square.
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 12..36 {
            for x in 12..36 {
                let base = ((y * w + x) * 4) as usize;
                if let Some(px) = rgba.get_mut(base..base + 4) {
                    px.copy_from_slice(&[0, 0, 0, 255]);
                }
            }
        }

        // Page 2: 8-bit luma with repeated glyph patterns.
        let mut luma = vec![255u8; (w * h) as usize];
        for k in 0..3u32 {
            let ox = 4 + k * 14;
            for y in 10..22 {
                for x in 0..6 {
                    if (x == 0 || x == 5 || y == 10 || y == 16)
                        && let Some(slot) = luma.get_mut((y * w + ox + x) as usize)
                    {
                        *slot = 0;
                    }
                }
            }
        }

        let opts = r#"{
            "binarize": "auto",
            "mode": "symbolText",
            "dpi": 144,
            "title": "Wasm Session Test",
            "author": "Extension Test",
            "creationDate": "2026-12-16T10:00:00Z"
        }"#;
        let mut session = SessionCore::from_options_json(Some(opts))?;
        session.add_page(&rgba, w, h)?;
        session.add_page(&luma, w, h)?;
        assert_eq!(session.page_count(), 2);
        assert!(session.raw_bitmap_bytes() > 0);

        let pdf = session.finish_with_timestamp(PdfTimestamp::from_unix_secs_utc(0))?;
        assert!(pdf.starts_with(b"%PDF-1.7\n"));
        assert!(pdf.ends_with(b"%%EOF"));
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("<pdfaid:part>2</pdfaid:part>"));
        assert!(text.contains("<pdfaid:conformance>B</pdfaid:conformance>"));
        assert!(text.contains("/CalGray"));

        let path =
            std::env::temp_dir().join(format!("sambig2_wasm_unit_{}.pdf", std::process::id()));
        if std::fs::write(&path, &pdf).is_ok() {
            if has_tool("qpdf")
                && let Ok(out) = Command::new("qpdf").arg("--check").arg(&path).output()
            {
                assert!(
                    out.status.success(),
                    "qpdf --check failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
            if has_tool("pdfinfo")
                && let Ok(out) = Command::new("pdfinfo").arg("-meta").arg(&path).output()
            {
                let meta_out = String::from_utf8_lossy(&out.stdout);
                assert!(out.status.success());
                assert!(meta_out.contains("<pdfaid:part>2</pdfaid:part>"));
                assert!(meta_out.contains("<pdfaid:conformance>B</pdfaid:conformance>"));
            }
            if has_tool("pdfimages") {
                let prefix =
                    std::env::temp_dir().join(format!("sambig2_wasm_img_{}", std::process::id()));
                let pbm0 = std::env::temp_dir()
                    .join(format!("sambig2_wasm_img_{}-000.pbm", std::process::id()));
                let pbm1 = std::env::temp_dir()
                    .join(format!("sambig2_wasm_img_{}-001.pbm", std::process::id()));
                if let Ok(out) = Command::new("pdfimages").arg(&path).arg(&prefix).output() {
                    assert!(
                        out.status.success(),
                        "pdfimages failed: {}",
                        String::from_utf8_lossy(&out.stderr)
                    );
                    if let Ok(bytes0) = std::fs::read(&pbm0)
                        && let Ok(decoded) = BitImage::from_pbm(&bytes0)
                    {
                        assert_eq!(decoded.width(), w);
                        assert_eq!(decoded.height(), h);
                        assert_eq!(decoded.pixel(0, 0), 0, "transparent corner must be white");
                        assert_eq!(decoded.pixel(20, 20), 1, "opaque black center must be black");
                    }
                    if let Ok(bytes1) = std::fs::read(&pbm1)
                        && let Ok(decoded1) = BitImage::from_pbm(&bytes1)
                    {
                        assert_eq!(decoded1.width(), w);
                        assert_eq!(decoded1.height(), h);
                        assert_eq!(decoded1.pixel(4, 10), 1);
                    }
                }
                let _ = std::fs::remove_file(&pbm0);
                let _ = std::fs::remove_file(&pbm1);
            }
            let _ = std::fs::remove_file(&path);
        }
        Ok(())
    }

    #[test]
    fn despeckle_removes_isolated_noise() -> Result<(), SessionError> {
        let w = 32u32;
        let h = 32u32;
        let mut luma = vec![255u8; (w * h) as usize];
        // Single 1-pixel noise dot.
        if let Some(p) = luma.get_mut((5 * w + 5) as usize) {
            *p = 0;
        }
        let mut session = SessionCore::from_options_json(Some(r#"{"despeckleArea": 4}"#))?;
        session.add_page(&luma, w, h)?;
        let pdf = session.finish_with_timestamp(PdfTimestamp::from_unix_secs_utc(0))?;
        assert!(pdf.starts_with(b"%PDF-1.7\n"));
        Ok(())
    }

    #[test]
    fn preview_binarization_reports_exact_binary_wolf_jolion_and_despeckle()
    -> Result<(), SessionError> {
        // 1. Strictly 2-color {0, 255} input under "auto" must bypass Wolf-Jolion.
        let w = 32u32;
        let h = 32u32;
        let mut exact_luma = vec![255u8; (w * h) as usize];
        for y in 8..20 {
            for x in 8..20 {
                if let Some(px) = exact_luma.get_mut((y * w + x) as usize) {
                    *px = 0;
                }
            }
        }
        let exact_sess = SessionCore::from_options_json(Some(r#"{"binarize":"auto"}"#))?;
        let exact_out = exact_sess.binarize_pixels(&exact_luma, w, h)?;
        assert!(exact_out.used_exact_binary);
        assert_eq!(exact_out.despeckled_pixels, 0);
        assert_eq!(exact_out.bitmap.count_ones(), 144);

        // 2. Grayscale shaded input under "auto" runs Wolf-Jolion, and changing wolfK alters ink.
        let gw = 48u32;
        let gh = 48u32;
        let mut gray_luma = vec![255u8; (gw * gh) as usize];
        for y in 0..gh {
            let bg = u8::try_from(120 + (y * 120) / gh).unwrap_or(240);
            for x in 0..gw {
                let is_stroke = (10..38).contains(&y) && (12..18).contains(&x);
                let is_soft_halo = (9..39).contains(&y) && (x == 11 || x == 18);
                let val = if is_stroke {
                    bg.saturating_sub(65)
                } else if is_soft_halo {
                    bg.saturating_sub(25)
                } else {
                    bg
                };
                if let Some(px) = gray_luma.get_mut((y * gw + x) as usize) {
                    *px = val;
                }
            }
        }
        let low_k = SessionCore::from_options_json(Some(
            r#"{"binarize":"auto","wolfWindowSize":15,"wolfK":0.1}"#,
        ))?
        .binarize_pixels(&gray_luma, gw, gh)?;
        let high_k = SessionCore::from_options_json(Some(
            r#"{"binarize":"auto","wolfWindowSize":15,"wolfK":0.9}"#,
        ))?
        .binarize_pixels(&gray_luma, gw, gh)?;
        assert!(!low_k.used_exact_binary);
        assert!(!high_k.used_exact_binary);
        assert_ne!(low_k.bitmap.count_ones(), high_k.bitmap.count_ones());

        // 3. Despeckle clears isolated 1-pixel noise and reports removed pixel count.
        let mut speck_luma = vec![255u8; (w * h) as usize];
        if let Some(px) = speck_luma.get_mut((5 * w + 5) as usize) {
            *px = 0;
        }
        let despeck_out =
            SessionCore::from_options_json(Some(r#"{"binarize":"auto","despeckleArea":4}"#))?
                .binarize_pixels(&speck_luma, w, h)?;
        assert!(despeck_out.used_exact_binary);
        assert_eq!(despeck_out.despeckled_pixels, 1);
        assert_eq!(despeck_out.bitmap.pixel(5, 5), 0);
        Ok(())
    }

    #[test]
    fn dcci_and_grayscale_options_validate_and_upscale_before_binarizing()
    -> Result<(), SessionError> {
        // Unsupported zoom ratios and invalid threshold must fail option validation.
        assert!(matches!(
            SessionCore::from_options_json(Some(r#"{"dcci":{"zoomRatio":3}}"#)),
            Err(SessionError::InvalidOptions(_))
        ));
        assert!(matches!(
            SessionCore::from_options_json(Some(r#"{"dcci":{"zoomRatio":1}}"#)),
            Err(SessionError::InvalidOptions(_))
        ));
        assert!(matches!(
            SessionCore::from_options_json(Some(r#"{"dcci":{"threshold":0.9}}"#)),
            Err(SessionError::InvalidOptions(_))
        ));

        // Isoluminant red-orange stroke on teal background converted via AutoPCA then 2x DCCI.
        let (w, h) = (24u32, 24u32);
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                if (6..18).contains(&y) && (9..14).contains(&x) {
                    rgba.extend_from_slice(&[228, 114, 15, 255]);
                } else {
                    rgba.extend_from_slice(&[60, 150, 140, 255]);
                }
            }
        }

        let opts = r#"{
            "grayscaleMode": "autoPca",
            "dcci": { "threshold": 1.25, "exponent": 3, "zoomRatio": 2 },
            "binarize": "wolfJolion",
            "wolfWindowSize": 15,
            "wolfK": 0.5
        }"#;
        let sess = SessionCore::from_options_json(Some(opts))?;
        let out = sess.binarize_pixels(&rgba, w, h)?;
        assert_eq!(out.bitmap.width(), w * 2);
        assert_eq!(out.bitmap.height(), h * 2);
        assert_eq!(out.bitmap.pixel(2, 2), 0, "background corner must be white");
        assert_eq!(out.bitmap.pixel(22, 24), 1, "upscaled stroke core must be black");

        // Light-on-dark transparent RGBA with black alpha matte and invert.
        let dark_rgba = [255, 255, 255, 255, 255, 255, 255, 0, 0, 0, 0, 255, 255, 255, 255, 255];
        let inv_sess = SessionCore::from_options_json(Some(
            r#"{"alphaMatte":0,"invert":true,"binarize":"auto"}"#,
        ))?;
        let inv_out = inv_sess.binarize_pixels(&dark_rgba, 2, 2)?;
        assert_eq!(inv_out.bitmap.pixel(0, 0), 1);
        assert_eq!(inv_out.bitmap.pixel(1, 0), 0);
        assert_eq!(inv_out.bitmap.pixel(0, 1), 0);
        assert_eq!(inv_out.bitmap.pixel(1, 1), 1);
        Ok(())
    }

    #[test]
    fn auto_grayscale_reports_detected_mode_and_encodes_lossless_webp() -> Result<(), SessionError>
    {
        let (w, h) = (32u32, 24u32);
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                if (6..18).contains(&y) && (12..18).contains(&x) {
                    rgba.extend_from_slice(&[228, 114, 15, 255]);
                } else {
                    rgba.extend_from_slice(&[60, 150, 140, 255]);
                }
            }
        }

        // Auto grayscale detects AutoPca while respecting user alphaMatte/invert.
        let bin_sess = SessionCore::from_options_json(Some(
            r#"{"grayscaleMode":"auto","dcci":{},"webpMode":"binarized"}"#,
        ))?;
        let bin_webp = bin_sess.encode_webp_pixels(&rgba, w, h)?;
        assert_eq!(bin_webp.width, w * 2);
        assert_eq!(bin_webp.height, h * 2);
        assert_eq!(
            bin_webp.detected_grayscale_mode,
            Some(sambig2_pdf_core::GrayscaleMode::AutoPca)
        );
        assert!(bin_webp.bytes.starts_with(b"RIFF"));
        assert_eq!(bin_webp.bytes.get(8..16), Some(&b"WEBPVP8L"[..]));

        // Grayscale lossless WebP skips binarization.
        let gray_sess = SessionCore::from_options_json(Some(
            r#"{"grayscaleMode":"auto","webpMode":"grayscale"}"#,
        ))?;
        let gray_webp = gray_sess.encode_webp_pixels(&rgba, w, h)?;
        assert_eq!(gray_webp.width, w);
        assert_eq!(gray_webp.height, h);
        assert_eq!(gray_webp.raw_bytes, (w * h) as usize);
        assert_eq!(
            gray_webp.detected_grayscale_mode,
            Some(sambig2_pdf_core::GrayscaleMode::AutoPca)
        );
        assert!(gray_webp.bytes.starts_with(b"RIFF"));
        assert_eq!(gray_webp.bytes.get(8..16), Some(&b"WEBPVP8L"[..]));

        // Dark-mode input under Auto selects MaxChannel while respecting invert=false.
        let mut dark = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                if (4..20).contains(&y) && (x == 8 || x == 16 || x == 24) {
                    dark.extend_from_slice(&[210, 210, 215, 255]);
                } else {
                    dark.extend_from_slice(&[24, 26, 32, 255]);
                }
            }
        }
        let mut pdf_sess = SessionCore::from_options_json(Some(
            r#"{"grayscaleMode":"auto","invert":false,"alphaMatte":255}"#,
        ))?;
        pdf_sess.add_page(&dark, w, h)?;
        assert_eq!(
            pdf_sess.last_detected_grayscale_mode(),
            Some(sambig2_pdf_core::GrayscaleMode::MaxChannel)
        );
        Ok(())
    }
}
