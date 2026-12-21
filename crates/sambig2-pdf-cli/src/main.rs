//! Command-line lossless JBIG2 encoder supporting `.jb2` and `.pdf` outputs.
//!
//! Loads any image format supported by the `image` crate (PNG, JPEG, TIFF, BMP,
//! GIF, PNM/PBM/PGM/PPM, WebP), automatically converts non-binary images to
//! bi-level using Wolf-Jolion local adaptive thresholding while preserving
//! already-binary inputs bit-identically, and emits structured `tracing` logs.

#![forbid(unsafe_code)]

use std::{
    error::Error,
    fmt,
    io::Write,
    path::{Path, PathBuf},
    process::ExitCode,
    time::Instant,
};

use clap::{ArgAction, Parser, ValueEnum};
use sambig2_pdf_core::{
    BitImage, ConnectedComponentsConfig, DcciError, DcciParams, EncoderConfig, EncodingMode,
    GenericTemplate, GrayscaleError, GrayscaleMode, GrayscaleOptions, PdfMetadata, PdfTimestamp,
    ReferenceCorner, RefinementTemplate, ResidualStrategy, StripSize, WebpError, WolfJolionConfig,
    detect_grayscale_options, detect_rgb_grayscale_options, encode_bitimage_lossless_webp,
    encode_luma_lossless_webp, encode_pdf_document_with_metadata, encode_standalone,
    encode_standalone_multipage, fixed_threshold_binarize, remove_small_components,
    rgb_to_grayscale, rgba_to_grayscale, try_convert_already_binary_luma,
    upscale_dcci_2x_with_params, wolf_jolion_binarize, write_atomic,
};
use tracing::{debug, error, info};
use tracing_subscriber::EnvFilter;

/// Output container format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum OutputFormat {
    /// Standalone sequential JBIG2 file (`.jb2`).
    Jb2,
    /// Self-contained PDF/A-2b (PDF 1.7) wrapping `/Filter /JBIG2Decode` (+ shared `/JBIG2Globals`).
    Pdf,
    /// Lossless WebP (`VP8L`) single-image output (`.webp`).
    Webp,
}

/// Pixel stage written when `--format webp` is selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliWebpMode {
    /// Save final binarized 1-bit monochrome output (after optional DCCI, binarization, and `--cc`).
    Binarized,
    /// Save pre-binarization 8-bit grayscale output (after grayscale conversion and optional DCCI).
    Grayscale,
}

/// Source-image binarization strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum BinarizeMode {
    /// Keep already 2-color images bit-exact; automatically binarize grayscale/color via Wolf-Jolion.
    Auto,
    /// Always apply Wolf-Jolion local adaptive thresholding.
    WolfJolion,
    /// Apply a fixed global luminance threshold (`--threshold`).
    Threshold,
}

/// CLI mirror of [`EncodingMode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliEncodingMode {
    /// Compare Symbol Dictionary + Text + Residual against raw Generic Region and keep the smaller.
    Auto,
    /// Always emit Symbol Dictionary + Text Region + Residual when symbol clusters exist.
    SymbolText,
    /// Emit a single lossless Generic Region (Type 38).
    Generic,
}

/// CLI mirror of [`ResidualStrategy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliResidualStrategy {
    /// Compare cropped Type 38 (`OR`/`XOR`) against full-page Type 42 refinement and keep smaller.
    Auto,
    /// Always encode non-empty residuals as cropped Generic Region (Type 38).
    Generic,
    /// Always encode non-empty residuals as full-page Generic Refinement Region (Type 42).
    Refinement,
}

/// CLI color-to-grayscale conversion strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliGrayscaleMode {
    /// Automatically detect the best grayscale mode per image while respecting `--alpha-matte` and `--invert`.
    Auto,
    /// ITU-R BT.709 perceptual luma matching sRGB primaries.
    Bt709,
    /// ITU-R BT.601 luma matching legacy JPEG YCbCr.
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

impl CliGrayscaleMode {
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

/// CLI error type.
#[derive(Debug)]
enum CliError {
    Message(String),
    Io { path: PathBuf, source: std::io::Error },
    Image { path: PathBuf, source: image::ImageError },
    Grayscale { path: PathBuf, source: GrayscaleError },
    DcciConfig(DcciError),
    Dcci { path: PathBuf, source: DcciError },
    WolfJolion { path: PathBuf, source: sambig2_pdf_core::WolfJolionError },
    Webp { path: PathBuf, source: WebpError },
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message(msg) => f.write_str(msg),
            Self::Io { path, source } => write!(f, "i/o error for '{}': {source}", path.display()),
            Self::Image { path, source } => {
                write!(f, "failed to decode image '{}': {source}", path.display())
            }
            Self::Grayscale { path, source } => {
                write!(f, "failed to convert '{}' to grayscale: {source}", path.display())
            }
            Self::DcciConfig(source) => write!(f, "invalid --dcci configuration: {source}"),
            Self::Dcci { path, source } => {
                write!(f, "failed to upscale '{}' with DCCI: {source}", path.display())
            }
            Self::WolfJolion { path, source } => {
                write!(f, "failed to binarize '{}': {source}", path.display())
            }
            Self::Webp { path, source } => {
                write!(f, "failed to encode lossless WebP for '{}': {source}", path.display())
            }
        }
    }
}

impl Error for CliError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Message(_) => None,
            Self::Io { source, .. } => Some(source),
            Self::Image { source, .. } => Some(source),
            Self::Grayscale { source, .. } => Some(source),
            Self::DcciConfig(source) => Some(source),
            Self::Dcci { source, .. } => Some(source),
            Self::WolfJolion { source, .. } => Some(source),
            Self::Webp { source, .. } => Some(source),
        }
    }
}

/// Pure-Rust lossless JBIG2 (ITU-T T.88) encoder.
#[derive(Debug, Parser)]
#[command(name = "sambig2-lossless", version, about)]
struct Cli {
    /// One or more input image paths (PNG, JPEG, TIFF, BMP, GIF, PNM, WebP).
    #[arg(required = true)]
    inputs: Vec<PathBuf>,

    /// Output file path (`.jb2`, `.pdf`, or `.webp`).
    #[arg(short, long)]
    output: PathBuf,

    /// Output container format (inferred from `--output` extension when omitted).
    #[arg(short, long, value_enum)]
    format: Option<OutputFormat>,

    /// Lossless WebP pixel content when `--format webp` is used (`binarized` 1-bit or `grayscale` 8-bit).
    #[arg(long, value_enum)]
    webp_mode: Option<CliWebpMode>,

    /// Encoding mode.
    #[arg(long, value_enum, default_value_t = CliEncodingMode::Auto)]
    mode: CliEncodingMode,

    /// Residual closure strategy.
    #[arg(long, value_enum, default_value_t = CliResidualStrategy::Auto)]
    residual: CliResidualStrategy,

    /// Source image binarization mode.
    #[arg(long, value_enum, default_value_t = BinarizeMode::Auto)]
    binarize: BinarizeMode,

    /// Color-to-grayscale conversion strategy applied before upscaling and binarization.
    #[arg(long, value_enum, default_value_t = CliGrayscaleMode::Bt709)]
    grayscale: CliGrayscaleMode,

    /// Background matte gray level (`0..=255`) used when compositing translucent RGBA images.
    #[arg(long, default_value_t = 255)]
    alpha_matte: u8,

    /// Invert grayscale luminance (`255 - y`) for light-on-dark images before upscaling/binarization.
    #[arg(long)]
    invert: bool,

    /// Upscale grayscale 2x using DCCI prior to binarization (`default`, `<zoom>`,
    /// `<threshold>,<exponent>[,<zoom>]`, or `threshold=T,exponent=K,zoom=2`;
    /// only zoom ratio `2` is supported).
    #[arg(long, num_args = 0..=1, default_missing_value = "default", value_name = "SPEC")]
    dcci: Option<DcciParams>,

    /// Override DCCI edge-dominance ratio threshold `T` (`>= 1.0`, default `1.15`).
    #[arg(long, requires = "dcci", value_parser = parse_dcci_threshold, value_name = "THRESHOLD")]
    dcci_threshold: Option<f32>,

    /// Override DCCI gradient weighting exponent `k` (default `5`).
    #[arg(long, requires = "dcci", value_name = "EXPONENT")]
    dcci_exponent: Option<u32>,

    /// Override DCCI upscaling zoom ratio (currently only `2` is supported).
    #[arg(
        long,
        visible_alias = "dcci-zoom-ratio",
        requires = "dcci",
        value_parser = parse_dcci_zoom,
        value_name = "RATIO"
    )]
    dcci_zoom: Option<u32>,

    /// Wolf-Jolion parameters: `default` or `window_size,k` (e.g. `15,0.5`).
    #[arg(long, default_value = "default")]
    wolf_jolion: WolfJolionConfig,

    /// Fixed global luminance threshold (`0..=255`) used with `--binarize threshold`.
    #[arg(long, default_value_t = 128)]
    threshold: u8,

    /// Remove 4-connected foreground components smaller than `AREA` pixels after binarization
    /// (`default` = `10`, or a non-negative integer; omit to preserve all pixels bit-exactly).
    #[arg(long, num_args = 0..=1, default_missing_value = "default", value_name = "AREA")]
    cc: Option<ConnectedComponentsConfig>,

    /// Symbol Dictionary generic template (`0..=3`).
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u8).range(0..=3))]
    symdict_template: u8,

    /// Generic Region template (`0..=3`).
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u8).range(0..=3))]
    generic_template: u8,

    /// Inline Text Region refinement template (`0` or `1`).
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u8).range(0..=1))]
    refinement_template: u8,

    /// Text Region strip height (`1`, `2`, `4`, or `8`).
    #[arg(long, default_value = "4", value_parser = parse_strip_size)]
    strip_size: StripSize,

    /// Disable `TPGDON` typical prediction in Generic Region segments.
    #[arg(long)]
    no_tpgdon: bool,

    /// Disable near-match clustering and inline symbol refinement (`R_I = 1`).
    #[arg(long)]
    no_inline_refinement: bool,

    /// Page resolution in DPI (stored in `.jb2` Page Info and PDF `/MediaBox`).
    #[arg(long)]
    dpi: Option<u32>,

    /// PDF document title written to `/Info /Title` and XMP `dc:title`.
    #[arg(long)]
    title: Option<String>,

    /// PDF document author written to `/Info /Author` and XMP `dc:creator`.
    #[arg(long)]
    author: Option<String>,

    /// PDF creating application written to `/Info /Creator` and XMP `xmp:CreatorTool`.
    #[arg(long)]
    creator: Option<String>,

    /// PDF producer written to `/Info /Producer` and XMP `pdf:Producer`.
    #[arg(long)]
    producer: Option<String>,

    /// PDF creation timestamp (`YYYY-MM-DDTHH:MM:SSZ` or `YYYY-MM-DDTHH:MM:SS±HH:MM`; defaults to current UTC time).
    #[arg(long)]
    creation_date: Option<PdfTimestamp>,

    /// PDF modification timestamp (`YYYY-MM-DDTHH:MM:SSZ` or `YYYY-MM-DDTHH:MM:SS±HH:MM`; defaults to `--creation-date`).
    #[arg(long)]
    mod_date: Option<PdfTimestamp>,

    /// Increase log verbosity (`-v` info, `-vv` debug, `-vvv` trace; overridden by `RUST_LOG`).
    #[arg(short, long, action = ArgAction::Count)]
    verbose: u8,
}

fn parse_dcci_threshold(s: &str) -> Result<f32, String> {
    let val = s
        .trim()
        .parse::<f32>()
        .map_err(|_| format!("invalid dcci threshold '{s}': expected a finite float >= 1.0"))?;
    if !val.is_finite() || val < 1.0 {
        return Err(DcciError::InvalidThreshold.to_string());
    }
    Ok(val)
}

fn parse_dcci_zoom(s: &str) -> Result<u32, String> {
    let zoom = s
        .trim()
        .parse::<u32>()
        .map_err(|_| format!("invalid dcci zoom ratio '{s}': only zoom ratio 2 is supported"))?;
    if zoom != DcciParams::SUPPORTED_ZOOM_RATIO {
        return Err(DcciError::UnsupportedZoomRatio(zoom).to_string());
    }
    Ok(zoom)
}

fn resolve_dcci_params(cli: &Cli) -> Result<Option<DcciParams>, CliError> {
    let Some(base) = cli.dcci else {
        return Ok(None);
    };
    let threshold = cli.dcci_threshold.unwrap_or(base.threshold);
    let exponent = cli.dcci_exponent.unwrap_or(base.exponent);
    let zoom_ratio = cli.dcci_zoom.unwrap_or(base.zoom_ratio);
    DcciParams::new(threshold, exponent, zoom_ratio).map(Some).map_err(CliError::DcciConfig)
}

fn parse_strip_size(s: &str) -> Result<StripSize, String> {
    match s.trim() {
        "1" => Ok(StripSize::One),
        "2" => Ok(StripSize::Two),
        "4" => Ok(StripSize::Four),
        "8" => Ok(StripSize::Eight),
        other => Err(format!("invalid strip size '{other}': expected 1, 2, 4, or 8")),
    }
}

fn parse_generic_template(v: u8) -> GenericTemplate {
    match v {
        1 => GenericTemplate::Template1,
        2 => GenericTemplate::Template2,
        3 => GenericTemplate::Template3,
        _ => GenericTemplate::Template0,
    }
}

fn init_tracing(verbosity: u8) {
    let default_level = match verbosity {
        0 => "warn",
        1 => "info",
        2 => "debug",
        _ => "trace",
    };
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_level));
    tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).init();
}

fn resolve_format(cli: &Cli) -> Result<OutputFormat, CliError> {
    if let Some(fmt) = cli.format {
        return Ok(fmt);
    }
    let ext = cli.output.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("jb2" | "jbig2") => Ok(OutputFormat::Jb2),
        Some("pdf") => Ok(OutputFormat::Pdf),
        Some("webp") => Ok(OutputFormat::Webp),
        _ => Err(CliError::Message(format!(
            "cannot infer output format from '{}'; specify `--format jb2`, `--format pdf`, or `--format webp`",
            cli.output.display()
        ))),
    }
}

fn write_atomic_tempfile(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let parent = match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(data)?;
    tmp.flush()?;
    tmp.persist(path).map_err(|err| err.error)?;
    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct GrayscaleRequest {
    mode: CliGrayscaleMode,
    alpha_matte: u8,
    invert: bool,
}

struct PreparedGrayscale {
    luma: Vec<u8>,
    width: u32,
    height: u32,
    effective_wj: WolfJolionConfig,
}

fn convert_dynamic_image_to_grayscale(
    dyn_img: image::DynamicImage,
    path: &Path,
    request: GrayscaleRequest,
) -> Result<(Vec<u8>, u32, u32, GrayscaleOptions), CliError> {
    let explicit_mode = request.mode.to_explicit_mode();
    let alpha_matte = request.alpha_matte;
    let invert = request.invert;
    match dyn_img {
        image::DynamicImage::ImageLuma8(gray) if explicit_mode != Some(GrayscaleMode::AutoPca) => {
            let (width, height) = gray.dimensions();
            let resolved_mode = explicit_mode.unwrap_or(GrayscaleMode::Bt709);
            if explicit_mode.is_none() {
                info!(
                    path = %path.display(),
                    selected_mode = %resolved_mode,
                    alpha_matte,
                    invert,
                    "auto-detected grayscale mode"
                );
            }
            let mut luma = gray.into_raw();
            if invert {
                for px in &mut luma {
                    *px ^= 0xFF;
                }
            }
            let opts = GrayscaleOptions::new()
                .with_mode(resolved_mode)
                .with_alpha_matte(alpha_matte)
                .with_invert(invert);
            Ok((luma, width, height, opts))
        }
        image::DynamicImage::ImageRgb8(rgb) => {
            let (width, height) = rgb.dimensions();
            let resolved_mode = match explicit_mode {
                Some(m) => m,
                None => {
                    let detected =
                        detect_rgb_grayscale_options(rgb.as_raw(), width as usize, height as usize)
                            .map_err(|source| CliError::Grayscale {
                                path: path.to_path_buf(),
                                source,
                            })?;
                    info!(
                        path = %path.display(),
                        selected_mode = %detected.mode,
                        alpha_matte,
                        invert,
                        "auto-detected grayscale mode"
                    );
                    detected.mode
                }
            };
            let opts = GrayscaleOptions::new()
                .with_mode(resolved_mode)
                .with_alpha_matte(alpha_matte)
                .with_invert(invert);
            let luma = rgb_to_grayscale(rgb.as_raw(), opts)
                .map_err(|source| CliError::Grayscale { path: path.to_path_buf(), source })?;
            Ok((luma, width, height, opts))
        }
        other => {
            let rgba = other.into_rgba8();
            let (width, height) = rgba.dimensions();
            let resolved_mode = match explicit_mode {
                Some(m) => m,
                None => {
                    let detected =
                        detect_grayscale_options(rgba.as_raw(), width as usize, height as usize)
                            .map_err(|source| CliError::Grayscale {
                                path: path.to_path_buf(),
                                source,
                            })?;
                    info!(
                        path = %path.display(),
                        selected_mode = %detected.mode,
                        alpha_matte,
                        invert,
                        "auto-detected grayscale mode"
                    );
                    detected.mode
                }
            };
            let opts = GrayscaleOptions::new()
                .with_mode(resolved_mode)
                .with_alpha_matte(alpha_matte)
                .with_invert(invert);
            let luma = rgba_to_grayscale(rgba.as_raw(), opts)
                .map_err(|source| CliError::Grayscale { path: path.to_path_buf(), source })?;
            Ok((luma, width, height, opts))
        }
    }
}

fn load_and_prepare_grayscale(
    path: &Path,
    gray_request: GrayscaleRequest,
    dcci_params: Option<DcciParams>,
    wj_config: &WolfJolionConfig,
) -> Result<PreparedGrayscale, CliError> {
    let t0 = Instant::now();
    let dyn_img =
        image::open(path).map_err(|source| CliError::Image { path: path.to_path_buf(), source })?;
    let color = dyn_img.color();
    let (mut raw_luma, mut width, mut height, gray_options) =
        convert_dynamic_image_to_grayscale(dyn_img, path, gray_request)?;

    debug!(
        path = %path.display(),
        width,
        height,
        color_type = ?color,
        grayscale_mode = %gray_options.mode,
        alpha_matte = gray_options.alpha_matte,
        invert = gray_options.invert,
        load_ms = t0.elapsed().as_secs_f64() * 1000.0,
        "loaded and converted source image to grayscale"
    );

    let effective_wj = if let Some(dcci) = dcci_params {
        let t_dcci = Instant::now();
        let up_w = width.checked_mul(dcci.zoom_ratio).ok_or_else(|| CliError::Dcci {
            path: path.to_path_buf(),
            source: DcciError::DimensionOverflow { width: width as usize, height: height as usize },
        })?;
        let up_h = height.checked_mul(dcci.zoom_ratio).ok_or_else(|| CliError::Dcci {
            path: path.to_path_buf(),
            source: DcciError::DimensionOverflow { width: width as usize, height: height as usize },
        })?;
        raw_luma = upscale_dcci_2x_with_params(&raw_luma, width as usize, height as usize, dcci)
            .map_err(|source| CliError::Dcci { path: path.to_path_buf(), source })?;
        width = up_w;
        height = up_h;

        let scaled_win = dcci.scaled_wolf_window_size(wj_config.window_size);
        let scaled_wj = WolfJolionConfig::new(scaled_win, wj_config.k)
            .map_err(|source| CliError::WolfJolion { path: path.to_path_buf(), source })?;
        debug!(
            path = %path.display(),
            upscaled_width = width,
            upscaled_height = height,
            threshold = dcci.threshold,
            exponent = dcci.exponent,
            zoom_ratio = dcci.zoom_ratio,
            scaled_wolf_window = scaled_wj.window_size,
            dcci_ms = format_args!("{:.2}", t_dcci.elapsed().as_secs_f64() * 1000.0),
            "upscaled grayscale image with DCCI"
        );
        scaled_wj
    } else {
        *wj_config
    };

    Ok(PreparedGrayscale { luma: raw_luma, width, height, effective_wj })
}

fn binarize_prepared(
    path: &Path,
    prepared: &PreparedGrayscale,
    binarize_mode: BinarizeMode,
    threshold: u8,
) -> Result<BitImage, CliError> {
    let t_bin = Instant::now();
    let (bit_img, method) = match binarize_mode {
        BinarizeMode::Auto => {
            if let Some(exact) =
                try_convert_already_binary_luma(&prepared.luma, prepared.width, prepared.height)
                    .map_err(|source| CliError::WolfJolion { path: path.to_path_buf(), source })?
            {
                (exact, "exact_binary")
            } else {
                let bw = wolf_jolion_binarize(
                    &prepared.luma,
                    prepared.width,
                    prepared.height,
                    &prepared.effective_wj,
                )
                .map_err(|source| CliError::WolfJolion { path: path.to_path_buf(), source })?;
                (bw, "wolf_jolion_auto")
            }
        }
        BinarizeMode::WolfJolion => {
            let bw = wolf_jolion_binarize(
                &prepared.luma,
                prepared.width,
                prepared.height,
                &prepared.effective_wj,
            )
            .map_err(|source| CliError::WolfJolion { path: path.to_path_buf(), source })?;
            (bw, "wolf_jolion")
        }
        BinarizeMode::Threshold => {
            let bw = fixed_threshold_binarize(
                &prepared.luma,
                prepared.width,
                prepared.height,
                threshold,
            )
            .map_err(|source| CliError::WolfJolion { path: path.to_path_buf(), source })?;
            (bw, "fixed_threshold")
        }
    };

    let total_px = u64::from(prepared.width) * u64::from(prepared.height);
    let fg_px = bit_img.count_ones();
    let density_pct = if total_px > 0 { (fg_px as f64) * 100.0 / (total_px as f64) } else { 0.0 };
    debug!(
        path = %path.display(),
        method,
        window_size = prepared.effective_wj.window_size,
        k = prepared.effective_wj.k,
        fg_pixels = fg_px,
        density_pct = format_args!("{density_pct:.2}"),
        binarize_ms = t_bin.elapsed().as_secs_f64() * 1000.0,
        "prepared 1-bit page bitmap"
    );

    Ok(bit_img)
}

fn load_and_binarize(
    path: &Path,
    gray_request: GrayscaleRequest,
    dcci_params: Option<DcciParams>,
    binarize_mode: BinarizeMode,
    wj_config: &WolfJolionConfig,
    threshold: u8,
) -> Result<BitImage, CliError> {
    let prepared = load_and_prepare_grayscale(path, gray_request, dcci_params, wj_config)?;
    binarize_prepared(path, &prepared, binarize_mode, threshold)
}

fn build_encoder_config(cli: &Cli) -> EncoderConfig {
    let mode = match cli.mode {
        CliEncodingMode::Auto => EncodingMode::Auto,
        CliEncodingMode::SymbolText => EncodingMode::SymbolText,
        CliEncodingMode::Generic => EncodingMode::GenericOnly,
    };
    let residual = match cli.residual {
        CliResidualStrategy::Auto => ResidualStrategy::Auto,
        CliResidualStrategy::Generic => ResidualStrategy::GenericRegion,
        CliResidualStrategy::Refinement => ResidualStrategy::RefinementRegion,
    };
    let ref_tpl = if cli.refinement_template == 0 {
        RefinementTemplate::Template0
    } else {
        RefinementTemplate::Template1
    };

    let mut cfg = EncoderConfig::new()
        .with_mode(mode)
        .with_residual_strategy(residual)
        .with_symdict_template(parse_generic_template(cli.symdict_template))
        .with_generic_template(parse_generic_template(cli.generic_template))
        .with_inline_refinement_template(ref_tpl)
        .with_strip_size(cli.strip_size)
        .with_ref_corner(ReferenceCorner::TopLeft)
        .with_tpgdon(!cli.no_tpgdon)
        .with_inline_refinement(!cli.no_inline_refinement);

    if let Some(dpi) = cli.dpi
        && dpi > 0
    {
        cfg = cfg.with_dpi(dpi, dpi);
    }
    cfg
}

fn build_pdf_metadata(cli: &Cli) -> PdfMetadata {
    let default_app = format!("sambig2-lossless {}", env!("CARGO_PKG_VERSION"));
    let creation_date = cli.creation_date.unwrap_or_else(PdfTimestamp::now_utc);
    let mod_date = cli.mod_date.unwrap_or(creation_date);

    let mut meta = PdfMetadata::new()
        .with_creator(cli.creator.clone().unwrap_or_else(|| default_app.clone()))
        .with_producer(cli.producer.clone().unwrap_or(default_app))
        .with_creation_date(creation_date)
        .with_mod_date(mod_date);
    if let Some(title) = &cli.title {
        meta = meta.with_title(title.clone());
    }
    if let Some(author) = &cli.author {
        meta = meta.with_author(author.clone());
    }
    meta
}

fn run(cli: &Cli) -> Result<(), CliError> {
    let format = resolve_format(cli)?;
    let dcci_params = resolve_dcci_params(cli)?;

    if format != OutputFormat::Webp && cli.webp_mode.is_some() {
        return Err(CliError::Message(
            "`--webp-mode` is only supported with `--format webp` (or `.webp` output)".to_owned(),
        ));
    }

    if format == OutputFormat::Webp {
        let [input_path] = cli.inputs.as_slice() else {
            return Err(CliError::Message(
                "`--format webp` accepts exactly one input image per output `.webp` file"
                    .to_owned(),
            ));
        };
        let webp_mode = cli.webp_mode.unwrap_or(CliWebpMode::Binarized);
        debug!(
            ?format,
            ?webp_mode,
            grayscale = ?cli.grayscale,
            alpha_matte = cli.alpha_matte,
            invert = cli.invert,
            ?dcci_params,
            "starting lossless WebP encoding"
        );

        let prepared = load_and_prepare_grayscale(
            input_path,
            GrayscaleRequest {
                mode: cli.grayscale,
                alpha_matte: cli.alpha_matte,
                invert: cli.invert,
            },
            dcci_params,
            &cli.wolf_jolion,
        )?;
        let t_enc = Instant::now();
        let (encoded, raw_bytes) = match webp_mode {
            CliWebpMode::Grayscale => {
                let bytes =
                    encode_luma_lossless_webp(&prepared.luma, prepared.width, prepared.height)
                        .map_err(|source| CliError::Webp { path: input_path.clone(), source })?;
                (bytes, prepared.luma.len())
            }
            CliWebpMode::Binarized => {
                let mut img =
                    binarize_prepared(input_path, &prepared, cli.binarize, cli.threshold)?;
                if let Some(cc_config) = &cli.cc {
                    let t_cc = Instant::now();
                    let removed_pixels = remove_small_components(&mut img, cc_config);
                    debug!(
                        path = %input_path.display(),
                        area_threshold = cc_config.area_threshold,
                        removed_pixels,
                        fg_pixels = img.count_ones(),
                        cc_ms = format_args!("{:.2}", t_cc.elapsed().as_secs_f64() * 1000.0),
                        "removed small connected components"
                    );
                }
                let bytes = encode_bitimage_lossless_webp(&img)
                    .map_err(|source| CliError::Webp { path: input_path.clone(), source })?;
                (bytes, img.as_bytes().len())
            }
        };
        let enc_ms = t_enc.elapsed().as_secs_f64() * 1000.0;

        write_atomic_tempfile(&cli.output, &encoded)
            .map_err(|source| CliError::Io { path: cli.output.clone(), source })?;

        let ratio =
            if !encoded.is_empty() { (raw_bytes as f64) / (encoded.len() as f64) } else { 0.0 };
        info!(
            output = %cli.output.display(),
            ?format,
            ?webp_mode,
            width = prepared.width,
            height = prepared.height,
            raw_bytes,
            output_bytes = encoded.len(),
            ratio = format_args!("{ratio:.2}x"),
            encode_ms = format_args!("{enc_ms:.2}"),
            "wrote lossless WebP output"
        );
        return Ok(());
    }

    let config = build_encoder_config(cli);
    debug!(
        ?format,
        ?config,
        grayscale = ?cli.grayscale,
        alpha_matte = cli.alpha_matte,
        invert = cli.invert,
        ?dcci_params,
        inputs = cli.inputs.len(),
        "starting jbig2 encoding"
    );

    let gray_request =
        GrayscaleRequest { mode: cli.grayscale, alpha_matte: cli.alpha_matte, invert: cli.invert };
    let mut pages = Vec::with_capacity(cli.inputs.len());
    let mut raw_bytes = 0usize;
    for path in &cli.inputs {
        let mut img = load_and_binarize(
            path,
            gray_request,
            dcci_params,
            cli.binarize,
            &cli.wolf_jolion,
            cli.threshold,
        )?;
        if let Some(cc_config) = &cli.cc {
            let t_cc = Instant::now();
            let removed_pixels = remove_small_components(&mut img, cc_config);
            let cc_ms = t_cc.elapsed().as_secs_f64() * 1000.0;
            debug!(
                path = %path.display(),
                area_threshold = cc_config.area_threshold,
                removed_pixels,
                fg_pixels = img.count_ones(),
                cc_ms = format_args!("{cc_ms:.2}"),
                "removed small connected components"
            );
        }
        raw_bytes += img.as_bytes().len();
        pages.push(img);
    }

    let t_enc = Instant::now();
    let encoded = match format {
        OutputFormat::Jb2 => {
            if pages.len() == 1
                && let Some(first) = pages.first()
            {
                encode_standalone(first, &config)
            } else {
                encode_standalone_multipage(&pages, &config)
            }
        }
        OutputFormat::Pdf => {
            let metadata = build_pdf_metadata(cli);
            encode_pdf_document_with_metadata(&pages, &config, &metadata)
        }
        OutputFormat::Webp => unreachable!("webp format handled above"),
    };
    let enc_ms = t_enc.elapsed().as_secs_f64() * 1000.0;

    write_atomic(&cli.output, &encoded)
        .map_err(|source| CliError::Io { path: cli.output.clone(), source })?;

    let ratio = if !encoded.is_empty() { (raw_bytes as f64) / (encoded.len() as f64) } else { 0.0 };
    info!(
        output = %cli.output.display(),
        ?format,
        pages = pages.len(),
        raw_bytes,
        output_bytes = encoded.len(),
        ratio = format_args!("{ratio:.2}x"),
        encode_ms = format_args!("{enc_ms:.2}"),
        "wrote jbig2 output"
    );
    Ok(())
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    init_tracing(cli.verbose);
    match run(&cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            error!(%err, "encoding failed");
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;
    use sambig2_pdf_core::{ConnectedComponentsConfig, DcciParams, GrayscaleMode};

    use super::{Cli, resolve_dcci_params};

    #[test]
    fn cli_parses_cc_flag_variants() -> Result<(), clap::Error> {
        let none = Cli::try_parse_from(["sambig2-lossless", "in.png", "-o", "out.jb2"])?;
        assert_eq!(none.cc, None);

        let bare = Cli::try_parse_from(["sambig2-lossless", "in.png", "-o", "out.jb2", "--cc"])?;
        assert_eq!(bare.cc, Some(ConnectedComponentsConfig::default()));

        let bare_before_flag =
            Cli::try_parse_from(["sambig2-lossless", "--cc", "-o", "out.jb2", "in.png"])?;
        assert_eq!(bare_before_flag.cc, Some(ConnectedComponentsConfig::default()));

        let explicit_default = Cli::try_parse_from([
            "sambig2-lossless",
            "in.png",
            "-o",
            "out.jb2",
            "--cc",
            "default",
        ])?;
        assert_eq!(explicit_default.cc, Some(ConnectedComponentsConfig::new(10)));

        let explicit_num =
            Cli::try_parse_from(["sambig2-lossless", "in.png", "-o", "out.jb2", "--cc", "24"])?;
        assert_eq!(explicit_num.cc, Some(ConnectedComponentsConfig::new(24)));

        let equals_num =
            Cli::try_parse_from(["sambig2-lossless", "in.png", "-o", "out.jb2", "--cc=7"])?;
        assert_eq!(equals_num.cc, Some(ConnectedComponentsConfig::new(7)));

        assert!(
            Cli::try_parse_from(["sambig2-lossless", "in.png", "-o", "out.jb2", "--cc", "abc"])
                .is_err()
        );
        assert!(
            Cli::try_parse_from(["sambig2-lossless", "in.png", "-o", "out.jb2", "--cc=-5"])
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn cli_parses_dcci_and_grayscale_flag_variants() -> Result<(), Box<dyn std::error::Error>> {
        let none = Cli::try_parse_from(["sambig2-lossless", "in.png", "-o", "out.pdf"])?;
        assert_eq!(resolve_dcci_params(&none)?, None);
        assert_eq!(none.grayscale, super::CliGrayscaleMode::Bt709);
        assert_eq!(none.alpha_matte, 255);
        assert!(!none.invert);
        assert_eq!(none.webp_mode, None);

        let auto_gray = Cli::try_parse_from([
            "sambig2-lossless",
            "in.png",
            "-o",
            "out.webp",
            "--grayscale",
            "auto",
            "--webp-mode",
            "grayscale",
        ])?;
        assert_eq!(auto_gray.grayscale, super::CliGrayscaleMode::Auto);
        assert_eq!(auto_gray.webp_mode, Some(super::CliWebpMode::Grayscale));
        assert_eq!(super::resolve_format(&auto_gray)?, super::OutputFormat::Webp);

        let bare = Cli::try_parse_from(["sambig2-lossless", "in.png", "-o", "out.pdf", "--dcci"])?;
        assert_eq!(resolve_dcci_params(&bare)?, Some(DcciParams::default()));

        let kv = Cli::try_parse_from([
            "sambig2-lossless",
            "in.png",
            "-o",
            "out.pdf",
            "--dcci=threshold=1.3,exponent=3,zoom=2",
            "--grayscale",
            "auto-pca",
            "--alpha-matte",
            "0",
            "--invert",
        ])?;
        assert_eq!(
            resolve_dcci_params(&kv)?,
            Some(DcciParams { threshold: 1.3, exponent: 3, zoom_ratio: 2 })
        );
        assert_eq!(kv.grayscale.to_explicit_mode(), Some(GrayscaleMode::AutoPca));
        assert_eq!(kv.alpha_matte, 0);
        assert!(kv.invert);

        let positional = Cli::try_parse_from([
            "sambig2-lossless",
            "in.png",
            "-o",
            "out.pdf",
            "--dcci",
            "1.25,4,2",
        ])?;
        assert_eq!(
            resolve_dcci_params(&positional)?,
            Some(DcciParams { threshold: 1.25, exponent: 4, zoom_ratio: 2 })
        );

        let overrides = Cli::try_parse_from([
            "sambig2-lossless",
            "in.png",
            "-o",
            "out.pdf",
            "--dcci",
            "--dcci-threshold",
            "1.35",
            "--dcci-exponent",
            "3",
            "--dcci-zoom-ratio",
            "2",
        ])?;
        assert_eq!(
            resolve_dcci_params(&overrides)?,
            Some(DcciParams { threshold: 1.35, exponent: 3, zoom_ratio: 2 })
        );

        // Unsupported zoom ratios and invalid thresholds must error.
        for bad_args in [
            vec!["sambig2-lossless", "in.png", "-o", "out.pdf", "--dcci", "3"],
            vec!["sambig2-lossless", "in.png", "-o", "out.pdf", "--dcci", "1"],
            vec!["sambig2-lossless", "in.png", "-o", "out.pdf", "--dcci", "1.15,5,4"],
            vec!["sambig2-lossless", "in.png", "-o", "out.pdf", "--dcci=zoom=3"],
            vec!["sambig2-lossless", "in.png", "-o", "out.pdf", "--dcci", "--dcci-zoom", "4"],
            vec!["sambig2-lossless", "in.png", "-o", "out.pdf", "--dcci", "--dcci-zoom-ratio", "1"],
            vec!["sambig2-lossless", "in.png", "-o", "out.pdf", "--dcci=threshold=0.9"],
            vec![
                "sambig2-lossless",
                "in.png",
                "-o",
                "out.pdf",
                "--dcci",
                "--dcci-threshold",
                "0.5",
            ],
            vec!["sambig2-lossless", "in.png", "-o", "out.pdf", "--dcci-threshold", "1.25"],
        ] {
            assert!(Cli::try_parse_from(&bad_args).is_err(), "expected error for {bad_args:?}");
        }
        Ok(())
    }

    #[test]
    fn cli_load_and_binarize_converts_color_before_2x_dcci()
    -> Result<(), Box<dyn std::error::Error>> {
        use sambig2_pdf_core::WolfJolionConfig;

        let (w, h) = (16u32, 16u32);

        // 1. Transparent PNG composites onto white matte (not black) before 2x DCCI.
        let mut trans = image::RgbaImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let px = if (4..12).contains(&y) && (6..10).contains(&x) {
                    image::Rgba([0, 0, 0, 255])
                } else {
                    image::Rgba([0, 0, 0, 0])
                };
                trans.put_pixel(x, y, px);
            }
        }
        let trans_path =
            std::env::temp_dir().join(format!("sambig2_cli_trans_{}.png", std::process::id()));
        trans.save(&trans_path)?;
        let trans_res = super::load_and_binarize(
            &trans_path,
            super::GrayscaleRequest {
                mode: super::CliGrayscaleMode::Bt709,
                alpha_matte: 255,
                invert: false,
            },
            Some(DcciParams::default()),
            super::BinarizeMode::WolfJolion,
            &WolfJolionConfig::default(),
            128,
        );
        let _ = std::fs::remove_file(&trans_path);
        let trans_img = trans_res?;
        assert_eq!(trans_img.width(), w * 2);
        assert_eq!(trans_img.height(), h * 2);
        assert_eq!(trans_img.pixel(0, 0), 0, "transparent corner must composite to white");
        assert_eq!(trans_img.pixel(16, 16), 1, "upscaled stroke center must binarize to black");

        // 2. Isoluminant red-on-teal color image auto-detected as AutoPca prior to 2x DCCI.
        let mut color = image::RgbaImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let px = if (4..12).contains(&y) && (6..10).contains(&x) {
                    image::Rgba([228, 114, 15, 255])
                } else {
                    image::Rgba([60, 150, 140, 255])
                };
                color.put_pixel(x, y, px);
            }
        }
        let color_path =
            std::env::temp_dir().join(format!("sambig2_cli_pca_{}.png", std::process::id()));
        color.save(&color_path)?;
        let color_res = super::load_and_binarize(
            &color_path,
            super::GrayscaleRequest {
                mode: super::CliGrayscaleMode::Auto,
                alpha_matte: 255,
                invert: false,
            },
            Some(DcciParams::new(1.25, 3, 2)?),
            super::BinarizeMode::WolfJolion,
            &WolfJolionConfig::default(),
            128,
        );
        let _ = std::fs::remove_file(&color_path);
        let color_img = color_res?;
        assert_eq!(color_img.width(), w * 2);
        assert_eq!(color_img.height(), h * 2);
        assert_eq!(color_img.pixel(0, 0), 0, "majority teal background must map to white");
        assert_eq!(color_img.pixel(16, 16), 1, "upscaled red stroke center must map to black");
        Ok(())
    }
}
