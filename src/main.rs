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
    path::{Path, PathBuf},
    process::ExitCode,
    time::Instant,
};

use clap::{ArgAction, Parser, ValueEnum};
use sambig2_lossless::{
    BitImage, ConnectedComponentsConfig, EncoderConfig, EncodingMode, GenericTemplate, PdfMetadata,
    PdfTimestamp, ReferenceCorner, RefinementTemplate, ResidualStrategy, StripSize,
    WolfJolionConfig, encode_pdf_document_with_metadata, encode_standalone,
    encode_standalone_multipage, fixed_threshold_binarize, remove_small_components,
    try_convert_already_binary_luma, wolf_jolion_binarize, write_atomic,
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

/// CLI error type.
#[derive(Debug)]
enum CliError {
    Message(String),
    Io { path: PathBuf, source: std::io::Error },
    Image { path: PathBuf, source: image::ImageError },
    WolfJolion { path: PathBuf, source: sambig2_lossless::WolfJolionError },
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Message(msg) => f.write_str(msg),
            Self::Io { path, source } => write!(f, "i/o error for '{}': {source}", path.display()),
            Self::Image { path, source } => {
                write!(f, "failed to decode image '{}': {source}", path.display())
            }
            Self::WolfJolion { path, source } => {
                write!(f, "failed to binarize '{}': {source}", path.display())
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
            Self::WolfJolion { source, .. } => Some(source),
        }
    }
}

/// Pure-Rust lossless JBIG2 (ITU-T T.88) encoder.
#[derive(Debug, Parser)]
#[command(name = env!("CARGO_PKG_NAME"), version, about)]
struct Cli {
    /// One or more input image paths (PNG, JPEG, TIFF, BMP, GIF, PNM, WebP).
    #[arg(required = true)]
    inputs: Vec<PathBuf>,

    /// Output file path (`.jb2` or `.pdf`).
    #[arg(short, long)]
    output: PathBuf,

    /// Output container format (inferred from `--output` extension when omitted).
    #[arg(short, long, value_enum)]
    format: Option<OutputFormat>,

    /// Encoding mode.
    #[arg(long, value_enum, default_value_t = CliEncodingMode::Auto)]
    mode: CliEncodingMode,

    /// Residual closure strategy.
    #[arg(long, value_enum, default_value_t = CliResidualStrategy::Auto)]
    residual: CliResidualStrategy,

    /// Source image binarization mode.
    #[arg(long, value_enum, default_value_t = BinarizeMode::Auto)]
    binarize: BinarizeMode,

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
        _ => Err(CliError::Message(format!(
            "cannot infer output format from '{}'; specify `--format jb2` or `--format pdf`",
            cli.output.display()
        ))),
    }
}

fn load_and_binarize(
    path: &Path,
    binarize_mode: BinarizeMode,
    wj_config: &WolfJolionConfig,
    threshold: u8,
) -> Result<BitImage, CliError> {
    let t0 = Instant::now();
    let dyn_img =
        image::open(path).map_err(|source| CliError::Image { path: path.to_path_buf(), source })?;
    let color = dyn_img.color();
    let luma = dyn_img.into_luma8();
    let (width, height) = luma.dimensions();
    let raw_luma = luma.as_raw();

    debug!(
        path = %path.display(),
        width,
        height,
        color_type = ?color,
        load_ms = t0.elapsed().as_secs_f64() * 1000.0,
        "loaded source image"
    );

    let t_bin = Instant::now();
    let (bit_img, method) = match binarize_mode {
        BinarizeMode::Auto => {
            if let Some(exact) = try_convert_already_binary_luma(raw_luma, width, height)
                .map_err(|source| CliError::WolfJolion { path: path.to_path_buf(), source })?
            {
                (exact, "exact_binary")
            } else {
                let bw = wolf_jolion_binarize(raw_luma, width, height, wj_config)
                    .map_err(|source| CliError::WolfJolion { path: path.to_path_buf(), source })?;
                (bw, "wolf_jolion_auto")
            }
        }
        BinarizeMode::WolfJolion => {
            let bw = wolf_jolion_binarize(raw_luma, width, height, wj_config)
                .map_err(|source| CliError::WolfJolion { path: path.to_path_buf(), source })?;
            (bw, "wolf_jolion")
        }
        BinarizeMode::Threshold => {
            let bw = fixed_threshold_binarize(raw_luma, width, height, threshold)
                .map_err(|source| CliError::WolfJolion { path: path.to_path_buf(), source })?;
            (bw, "fixed_threshold")
        }
    };

    let total_px = u64::from(width) * u64::from(height);
    let fg_px = bit_img.count_ones();
    let density_pct = if total_px > 0 { (fg_px as f64) * 100.0 / (total_px as f64) } else { 0.0 };
    debug!(
        path = %path.display(),
        method,
        window_size = wj_config.window_size,
        k = wj_config.k,
        fg_pixels = fg_px,
        density_pct = format_args!("{density_pct:.2}"),
        binarize_ms = t_bin.elapsed().as_secs_f64() * 1000.0,
        "prepared 1-bit page bitmap"
    );

    Ok(bit_img)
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
    let default_app = format!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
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
    let config = build_encoder_config(cli);
    debug!(?format, ?config, inputs = cli.inputs.len(), "starting jbig2 encoding");

    let mut pages = Vec::with_capacity(cli.inputs.len());
    let mut raw_bytes = 0usize;
    for path in &cli.inputs {
        let mut img = load_and_binarize(path, cli.binarize, &cli.wolf_jolion, cli.threshold)?;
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
    use sambig2_lossless::ConnectedComponentsConfig;

    use super::Cli;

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
}
