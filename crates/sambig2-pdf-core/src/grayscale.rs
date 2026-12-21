//! Fast, dependency-free color-to-grayscale conversion prior to DCCI upscaling
//! and Wolf-Jolion adaptive binarization.
//!
//! Supports perceptual luma ([`GrayscaleMode::Bt709`], [`GrayscaleMode::Bt601`]),
//! channel projections ([`GrayscaleMode::MinChannel`], [`GrayscaleMode::MaxChannel`],
//! [`GrayscaleMode::RedChannel`], [`GrayscaleMode::GreenChannel`], [`GrayscaleMode::BlueChannel`]),
//! and dominant principal-component separation ([`GrayscaleMode::AutoPca`]) with
//! division-free alpha compositing onto a configurable background matte.

use std::{fmt, str::FromStr};

/// Errors returned when validating grayscale conversion options or buffers.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum GrayscaleError {
    /// Failed to parse a [`GrayscaleMode`] argument string.
    InvalidMode(String),
    /// Supplied `RGBA8` buffer length is not a multiple of 4 bytes.
    InvalidRgbaLength {
        /// Actual byte length supplied.
        actual: usize,
    },
    /// Supplied `RGB8` buffer length is not a multiple of 3 bytes.
    InvalidRgbLength {
        /// Actual byte length supplied.
        actual: usize,
    },
    /// Destination grayscale buffer is smaller than the source pixel count.
    DestinationTooSmall {
        /// Required minimum length in bytes.
        expected: usize,
        /// Actual destination slice length.
        actual: usize,
    },
    /// Supplied image dimensions overflow byte-size calculations.
    InvalidDimensions {
        /// Image width in pixels.
        width: usize,
        /// Image height in pixels.
        height: usize,
    },
    /// Source pixel buffer is smaller than required for `width * height`.
    SourceTooSmall {
        /// Required minimum byte length.
        expected: usize,
        /// Actual source slice length.
        actual: usize,
    },
}

impl fmt::Display for GrayscaleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMode(raw) => write!(
                f,
                "invalid grayscale mode '{raw}': expected bt709, bt601, min-channel, max-channel, \
                 red-channel, green-channel, blue-channel, or auto-pca"
            ),
            Self::InvalidRgbaLength { actual } => {
                write!(f, "invalid RGBA buffer length {actual}: must be a multiple of 4")
            }
            Self::InvalidRgbLength { actual } => {
                write!(f, "invalid RGB buffer length {actual}: must be a multiple of 3")
            }
            Self::DestinationTooSmall { expected, actual } => write!(
                f,
                "grayscale destination buffer too small: expected at least {expected} bytes, got {actual}"
            ),
            Self::InvalidDimensions { width, height } => {
                write!(f, "grayscale detection dimensions overflow for {width}x{height} input")
            }
            Self::SourceTooSmall { expected, actual } => write!(
                f,
                "grayscale source buffer too small: expected at least {expected} bytes, got {actual}"
            ),
        }
    }
}

impl std::error::Error for GrayscaleError {}

/// Color-to-grayscale conversion strategy prior to 2x DCCI and Wolf-Jolion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GrayscaleMode {
    /// ITU-R BT.709 perceptual luma matching sRGB and browser Canvas primaries.
    #[default]
    Bt709,
    /// ITU-R BT.601 luma matching legacy JPEG `YCbCr`.
    Bt601,
    /// `min(R, G, B)` — boosts contrast of colored inks (blue pen, red/green ink) on white paper.
    MinChannel,
    /// `max(R, G, B)` — drops out colored highlighters/stamps over black ink; pair with `invert` for dark-mode UI.
    MaxChannel,
    /// Red channel only — drops out red form lines/stamps while darkening blue/cyan ink.
    RedChannel,
    /// Green channel only — fast luma approximation with low Bayer-sensor noise on phone photos.
    GreenChannel,
    /// Blue channel only — drops out blue ruled lines while darkening red/yellow ink.
    BlueChannel,
    /// Projects RGB onto its 1st principal component and orients the majority background toward 255.
    AutoPca,
}

impl GrayscaleMode {
    /// Returns the canonical kebab-case name of this mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bt709 => "bt709",
            Self::Bt601 => "bt601",
            Self::MinChannel => "min-channel",
            Self::MaxChannel => "max-channel",
            Self::RedChannel => "red-channel",
            Self::GreenChannel => "green-channel",
            Self::BlueChannel => "blue-channel",
            Self::AutoPca => "auto-pca",
        }
    }

    /// Returns the canonical camelCase identifier matching JSON/JS options.
    #[must_use]
    pub const fn as_camel_case(self) -> &'static str {
        match self {
            Self::Bt709 => "bt709",
            Self::Bt601 => "bt601",
            Self::MinChannel => "minChannel",
            Self::MaxChannel => "maxChannel",
            Self::RedChannel => "redChannel",
            Self::GreenChannel => "greenChannel",
            Self::BlueChannel => "blueChannel",
            Self::AutoPca => "autoPca",
        }
    }
}

impl fmt::Display for GrayscaleMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for GrayscaleMode {
    type Err = GrayscaleError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let normalized = s.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "bt709" | "bt-709" | "bt_709" | "rec709" => Ok(Self::Bt709),
            "bt601" | "bt-601" | "bt_601" | "rec601" => Ok(Self::Bt601),
            "min" | "min-channel" | "min_channel" | "minchannel" => Ok(Self::MinChannel),
            "max" | "max-channel" | "max_channel" | "maxchannel" => Ok(Self::MaxChannel),
            "red" | "red-channel" | "red_channel" | "redchannel" => Ok(Self::RedChannel),
            "green" | "green-channel" | "green_channel" | "greenchannel" => Ok(Self::GreenChannel),
            "blue" | "blue-channel" | "blue_channel" | "bluechannel" => Ok(Self::BlueChannel),
            "pca" | "auto-pca" | "auto_pca" | "autopca" => Ok(Self::AutoPca),
            _ => Err(GrayscaleError::InvalidMode(s.trim().to_owned())),
        }
    }
}

/// Configuration for RGB/RGBA-to-grayscale conversion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GrayscaleOptions {
    /// Color-to-grayscale conversion strategy.
    pub mode: GrayscaleMode,
    /// Background gray value (`0..=255`) used when compositing translucent `RGBA8` pixels.
    ///
    /// Typically `255` (white) for dark-on-light text, or `0` (black) before inverting
    /// light-on-dark PNGs.
    pub alpha_matte: u8,
    /// Inverts output (`255 - y`) so light-on-dark text becomes dark-on-light for Wolf-Jolion.
    pub invert: bool,
}

impl Default for GrayscaleOptions {
    fn default() -> Self {
        Self { mode: GrayscaleMode::Bt709, alpha_matte: 255, invert: false }
    }
}

impl GrayscaleOptions {
    /// Creates default grayscale conversion options (`Bt709`, white matte `255`, no inversion).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the color-to-grayscale conversion strategy.
    #[must_use]
    pub const fn with_mode(mut self, mode: GrayscaleMode) -> Self {
        self.mode = mode;
        self
    }

    /// Sets the background matte value (`0..=255`) for alpha compositing.
    #[must_use]
    pub const fn with_alpha_matte(mut self, alpha_matte: u8) -> Self {
        self.alpha_matte = alpha_matte;
        self
    }

    /// Enables or disables luminance inversion (`255 - y`).
    #[must_use]
    pub const fn with_invert(mut self, invert: bool) -> Self {
        self.invert = invert;
        self
    }
}

/// Allocates and returns an 8-bit grayscale buffer from unpremultiplied `RGBA8` input.
///
/// # Errors
///
/// Returns [`GrayscaleError::InvalidRgbaLength`] if `rgba.len()` is not a multiple of 4.
pub fn rgba_to_grayscale(
    rgba: &[u8],
    options: GrayscaleOptions,
) -> Result<Vec<u8>, GrayscaleError> {
    let (chunks, rem) = rgba.as_chunks::<4>();
    if !rem.is_empty() {
        return Err(GrayscaleError::InvalidRgbaLength { actual: rgba.len() });
    }
    let mut dst = vec![0u8; chunks.len()];
    rgba_to_grayscale_into(rgba, &mut dst, options)?;
    Ok(dst)
}

/// Converts unpremultiplied `RGBA8` pixels into `dst` without heap allocations, returning
/// the number of written grayscale pixels.
///
/// # Errors
///
/// Returns [`GrayscaleError::InvalidRgbaLength`] if `rgba.len()` is not a multiple of 4,
/// or [`GrayscaleError::DestinationTooSmall`] if `dst.len() < rgba.len() / 4`.
pub fn rgba_to_grayscale_into(
    rgba: &[u8],
    dst: &mut [u8],
    options: GrayscaleOptions,
) -> Result<usize, GrayscaleError> {
    let (chunks, rem) = rgba.as_chunks::<4>();
    if !rem.is_empty() {
        return Err(GrayscaleError::InvalidRgbaLength { actual: rgba.len() });
    }
    let pixel_count = chunks.len();
    let Some(dst) = dst.get_mut(..pixel_count) else {
        return Err(GrayscaleError::DestinationTooSmall {
            expected: pixel_count,
            actual: dst.len(),
        });
    };

    if pixel_count == 0 {
        return Ok(0);
    }

    let matte = u32::from(options.alpha_matte);
    let inv_mask = if options.invert { 0xFFu8 } else { 0x00u8 };

    match options.mode {
        GrayscaleMode::Bt709 => {
            for (&px, out) in chunks.iter().zip(dst.iter_mut()) {
                let (r, g, b) = composite_rgba(px, matte);
                let y = ((54 * r + 183 * g + 19 * b + 128) >> 8) as u8;
                *out = y ^ inv_mask;
            }
        }
        GrayscaleMode::Bt601 => {
            for (&px, out) in chunks.iter().zip(dst.iter_mut()) {
                let (r, g, b) = composite_rgba(px, matte);
                let y = ((77 * r + 150 * g + 29 * b + 128) >> 8) as u8;
                *out = y ^ inv_mask;
            }
        }
        GrayscaleMode::MinChannel => {
            for (&px, out) in chunks.iter().zip(dst.iter_mut()) {
                let (r, g, b) = composite_rgba(px, matte);
                let y = r.min(g).min(b) as u8;
                *out = y ^ inv_mask;
            }
        }
        GrayscaleMode::MaxChannel => {
            for (&px, out) in chunks.iter().zip(dst.iter_mut()) {
                let (r, g, b) = composite_rgba(px, matte);
                let y = r.max(g).max(b) as u8;
                *out = y ^ inv_mask;
            }
        }
        GrayscaleMode::RedChannel => {
            for (&[r, _, _, a], out) in chunks.iter().zip(dst.iter_mut()) {
                let y = composite_single(r, a, matte) as u8;
                *out = y ^ inv_mask;
            }
        }
        GrayscaleMode::GreenChannel => {
            for (&[_, g, _, a], out) in chunks.iter().zip(dst.iter_mut()) {
                let y = composite_single(g, a, matte) as u8;
                *out = y ^ inv_mask;
            }
        }
        GrayscaleMode::BlueChannel => {
            for (&[_, _, b, a], out) in chunks.iter().zip(dst.iter_mut()) {
                let y = composite_single(b, a, matte) as u8;
                *out = y ^ inv_mask;
            }
        }
        GrayscaleMode::AutoPca => {
            convert_auto_pca_rgba(chunks, dst, matte, inv_mask);
        }
    }

    Ok(pixel_count)
}

/// Allocates and returns an 8-bit grayscale buffer from opaque `RGB8` input.
///
/// # Errors
///
/// Returns [`GrayscaleError::InvalidRgbLength`] if `rgb.len()` is not a multiple of 3.
pub fn rgb_to_grayscale(rgb: &[u8], options: GrayscaleOptions) -> Result<Vec<u8>, GrayscaleError> {
    let (chunks, rem) = rgb.as_chunks::<3>();
    if !rem.is_empty() {
        return Err(GrayscaleError::InvalidRgbLength { actual: rgb.len() });
    }
    let mut dst = vec![0u8; chunks.len()];
    rgb_to_grayscale_into(rgb, &mut dst, options)?;
    Ok(dst)
}

/// Converts opaque `RGB8` pixels into `dst` without heap allocations, returning
/// the number of written grayscale pixels.
///
/// # Errors
///
/// Returns [`GrayscaleError::InvalidRgbLength`] if `rgb.len()` is not a multiple of 3,
/// or [`GrayscaleError::DestinationTooSmall`] if `dst.len() < rgb.len() / 3`.
pub fn rgb_to_grayscale_into(
    rgb: &[u8],
    dst: &mut [u8],
    options: GrayscaleOptions,
) -> Result<usize, GrayscaleError> {
    let (chunks, rem) = rgb.as_chunks::<3>();
    if !rem.is_empty() {
        return Err(GrayscaleError::InvalidRgbLength { actual: rgb.len() });
    }
    let pixel_count = chunks.len();
    let Some(dst) = dst.get_mut(..pixel_count) else {
        return Err(GrayscaleError::DestinationTooSmall {
            expected: pixel_count,
            actual: dst.len(),
        });
    };

    if pixel_count == 0 {
        return Ok(0);
    }

    let inv_mask = if options.invert { 0xFFu8 } else { 0x00u8 };

    match options.mode {
        GrayscaleMode::Bt709 => {
            for (&[r, g, b], out) in chunks.iter().zip(dst.iter_mut()) {
                let y =
                    ((54 * u32::from(r) + 183 * u32::from(g) + 19 * u32::from(b) + 128) >> 8) as u8;
                *out = y ^ inv_mask;
            }
        }
        GrayscaleMode::Bt601 => {
            for (&[r, g, b], out) in chunks.iter().zip(dst.iter_mut()) {
                let y =
                    ((77 * u32::from(r) + 150 * u32::from(g) + 29 * u32::from(b) + 128) >> 8) as u8;
                *out = y ^ inv_mask;
            }
        }
        GrayscaleMode::MinChannel => {
            for (&[r, g, b], out) in chunks.iter().zip(dst.iter_mut()) {
                *out = r.min(g).min(b) ^ inv_mask;
            }
        }
        GrayscaleMode::MaxChannel => {
            for (&[r, g, b], out) in chunks.iter().zip(dst.iter_mut()) {
                *out = r.max(g).max(b) ^ inv_mask;
            }
        }
        GrayscaleMode::RedChannel => {
            for (&[r, _, _], out) in chunks.iter().zip(dst.iter_mut()) {
                *out = r ^ inv_mask;
            }
        }
        GrayscaleMode::GreenChannel => {
            for (&[_, g, _], out) in chunks.iter().zip(dst.iter_mut()) {
                *out = g ^ inv_mask;
            }
        }
        GrayscaleMode::BlueChannel => {
            for (&[_, _, b], out) in chunks.iter().zip(dst.iter_mut()) {
                *out = b ^ inv_mask;
            }
        }
        GrayscaleMode::AutoPca => {
            convert_auto_pca_rgb(chunks, dst, inv_mask);
        }
    }

    Ok(pixel_count)
}

/// Fast division-free alpha compositing for all 3 RGB channels.
#[inline(always)]
fn composite_rgba(px: [u8; 4], matte: u32) -> (u32, u32, u32) {
    let [r, g, b, a] = px;
    if a == 255 {
        (u32::from(r), u32::from(g), u32::from(b))
    } else if a == 0 {
        (matte, matte, matte)
    } else {
        (
            composite_single(r, a, matte),
            composite_single(g, a, matte),
            composite_single(b, a, matte),
        )
    }
}

/// Exact rounded `(c * a + matte * (255 - a)) / 255` without hardware division.
#[inline(always)]
fn composite_single(c: u8, a: u8, matte: u32) -> u32 {
    let a32 = u32::from(a);
    let t = u32::from(c) * a32 + matte * (255 - a32) + 128;
    (t + (t >> 8)) >> 8
}

/// Q16 fixed-point projection weights computed by [`fit_auto_pca`].
struct PcaProjection {
    wr: i32,
    wg: i32,
    wb: i32,
    bias: i32,
}

/// Fits a dominant 1D RGB principal-component projection over a subsampled pixel sequence,
/// orienting the majority background cluster toward `255` (white). Returns `None` when
/// variance is below the fallback threshold so callers use BT.709.
fn fit_auto_pca<I, F>(sample_iter: F) -> Option<PcaProjection>
where
    I: Iterator<Item = (u32, u32, u32)>,
    F: Fn() -> I,
{
    let mut sum_r = 0.0_f64;
    let mut sum_g = 0.0_f64;
    let mut sum_b = 0.0_f64;
    let mut samples = 0usize;

    for (r, g, b) in sample_iter() {
        sum_r += f64::from(r);
        sum_g += f64::from(g);
        sum_b += f64::from(b);
        samples += 1;
    }
    if samples == 0 {
        return None;
    }

    let inv_n = 1.0 / (samples as f64);
    let mr = sum_r * inv_n;
    let mg = sum_g * inv_n;
    let mb = sum_b * inv_n;

    let mut c_rr = 0.0_f64;
    let mut c_rg = 0.0_f64;
    let mut c_rb = 0.0_f64;
    let mut c_gg = 0.0_f64;
    let mut c_gb = 0.0_f64;
    let mut c_bb = 0.0_f64;

    for (r, g, b) in sample_iter() {
        let dr = f64::from(r) - mr;
        let dg = f64::from(g) - mg;
        let db = f64::from(b) - mb;
        c_rr += dr * dr;
        c_rg += dr * dg;
        c_rb += dr * db;
        c_gg += dg * dg;
        c_gb += dg * db;
        c_bb += db * db;
    }

    let trace = (c_rr + c_gg + c_bb) * inv_n;
    // Near-uniform image: fall back to BT.709 rather than amplifying quantization noise.
    if trace < 16.0 {
        return None;
    }

    // Power iteration from all 3 basis axes avoids orthogonal dead-starts on isoluminant pairs.
    let mut best_v = (0.2126_f64, 0.7152_f64, 0.0722_f64);
    let mut best_rq = -1.0_f64;

    for start in [(1.0_f64, 0.0, 0.0), (0.0, 1.0, 0.0), (0.0, 0.0, 1.0)] {
        let (mut vx, mut vy, mut vz) = start;
        for _ in 0..12 {
            let nx = c_rr * vx + c_rg * vy + c_rb * vz;
            let ny = c_rg * vx + c_gg * vy + c_gb * vz;
            let nz = c_rb * vx + c_gb * vy + c_bb * vz;
            let norm_sq = nx * nx + ny * ny + nz * nz;
            if norm_sq <= 1e-18 {
                break;
            }
            let inv_norm = 1.0 / norm_sq.sqrt();
            vx = nx * inv_norm;
            vy = ny * inv_norm;
            vz = nz * inv_norm;
        }
        let cv0 = c_rr * vx + c_rg * vy + c_rb * vz;
        let cv1 = c_rg * vx + c_gg * vy + c_gb * vz;
        let cv2 = c_rb * vx + c_gb * vy + c_bb * vz;
        let rq = vx * cv0 + vy * cv1 + vz * cv2;
        if rq > best_rq {
            best_rq = rq;
            best_v = (vx, vy, vz);
        }
    }

    let (mut vr, mut vg, mut vb) = best_v;

    // Measure projected range and orient sign so majority (background) sits at the high end.
    let mut p_min = f64::INFINITY;
    let mut p_max = f64::NEG_INFINITY;
    for (r, g, b) in sample_iter() {
        let p = vr * f64::from(r) + vg * f64::from(g) + vb * f64::from(b);
        if p < p_min {
            p_min = p;
        }
        if p > p_max {
            p_max = p;
        }
    }

    let mid = 0.5 * (p_min + p_max);
    let mut above_mid = 0usize;
    for (r, g, b) in sample_iter() {
        let p = vr * f64::from(r) + vg * f64::from(g) + vb * f64::from(b);
        if p >= mid {
            above_mid += 1;
        }
    }

    // Orient assuming background occupies more than half of sampled pixels; invert if cropped tightly on thick ink.
    if above_mid * 2 < samples {
        vr = -vr;
        vg = -vg;
        vb = -vb;
        let old_min = p_min;
        p_min = -p_max;
        p_max = -old_min;
    }

    // Clamp minimum span to 32.0 anchored at `p_max` so low-contrast noise stays near white (255).
    let span = (p_max - p_min).max(32.0);
    let scale = 255.0 / span;
    const FP: f64 = 65536.0;

    Some(PcaProjection {
        wr: round_f64_to_i32(vr * scale * FP),
        wg: round_f64_to_i32(vg * scale * FP),
        wb: round_f64_to_i32(vb * scale * FP),
        bias: round_f64_to_i32((255.0 - p_max * scale) * FP) + 32768,
    })
}

fn convert_auto_pca_rgba(chunks: &[[u8; 4]], dst: &mut [u8], matte: u32, inv_mask: u8) {
    // Subsample up to ~16,384 pixels so covariance estimation stays sub-millisecond.
    let stride = (chunks.len() / 16_384).max(1);
    let Some(proj) =
        fit_auto_pca(|| chunks.iter().step_by(stride).map(|&px| composite_rgba(px, matte)))
    else {
        for (&px, out) in chunks.iter().zip(dst.iter_mut()) {
            let (r, g, b) = composite_rgba(px, matte);
            let y = ((54 * r + 183 * g + 19 * b + 128) >> 8) as u8;
            *out = y ^ inv_mask;
        }
        return;
    };

    for (&px, out) in chunks.iter().zip(dst.iter_mut()) {
        let (r, g, b) = composite_rgba(px, matte);
        let y = ((proj.bias + proj.wr * (r as i32) + proj.wg * (g as i32) + proj.wb * (b as i32))
            >> 16)
            .clamp(0, 255) as u8;
        *out = y ^ inv_mask;
    }
}

fn convert_auto_pca_rgb(chunks: &[[u8; 3]], dst: &mut [u8], inv_mask: u8) {
    let stride = (chunks.len() / 16_384).max(1);
    let Some(proj) = fit_auto_pca(|| {
        chunks.iter().step_by(stride).map(|&[r, g, b]| (u32::from(r), u32::from(g), u32::from(b)))
    }) else {
        for (&[r, g, b], out) in chunks.iter().zip(dst.iter_mut()) {
            let y = ((54 * u32::from(r) + 183 * u32::from(g) + 19 * u32::from(b) + 128) >> 8) as u8;
            *out = y ^ inv_mask;
        }
        return;
    };

    for (&[r, g, b], out) in chunks.iter().zip(dst.iter_mut()) {
        let y =
            ((proj.bias + proj.wr * i32::from(r) + proj.wg * i32::from(g) + proj.wb * i32::from(b))
                >> 16)
                .clamp(0, 255) as u8;
        *out = y ^ inv_mask;
    }
}

#[inline(always)]
fn round_f64_to_i32(x: f64) -> i32 {
    if x >= 0.0 { (x + 0.5) as i32 } else { (x - 0.5) as i32 }
}

/// Maximum number of 2D anchor points inspected across the image (~64x64 grid).
const TARGET_GRID_SAMPLES: usize = 4096;

/// Inspects an unpremultiplied `RGBA8` image on a subsampled 2D grid and chooses
/// [`GrayscaleOptions`] (`Bt709`, `MinChannel`, inverted `MaxChannel`, or `AutoPca`)
/// prior to 2x DCCI upscaling and Wolf-Jolion binarization.
///
/// # Errors
///
/// Returns [`GrayscaleError::InvalidDimensions`] if `width * height * 4` overflows, or
/// [`GrayscaleError::SourceTooSmall`] if `rgba.len() < width * height * 4`.
pub fn detect_grayscale_options(
    rgba: &[u8],
    width: usize,
    height: usize,
) -> Result<GrayscaleOptions, GrayscaleError> {
    let total_pixels =
        width.checked_mul(height).ok_or(GrayscaleError::InvalidDimensions { width, height })?;
    let required_bytes =
        total_pixels.checked_mul(4).ok_or(GrayscaleError::InvalidDimensions { width, height })?;
    let Some(rgba) = rgba.get(..required_bytes) else {
        return Err(GrayscaleError::SourceTooSmall {
            expected: required_bytes,
            actual: rgba.len(),
        });
    };
    if total_pixels == 0 {
        return Ok(GrayscaleOptions::default());
    }
    let (chunks, _) = rgba.as_chunks::<4>();
    Ok(detect_grayscale_options_impl(width, height, |x, y| {
        chunks.get(y * width + x).copied().unwrap_or([255, 255, 255, 255])
    }))
}

/// Inspects an opaque `RGB8` image on a subsampled 2D grid and chooses [`GrayscaleOptions`].
///
/// Produces the exact same result as [`detect_grayscale_options`] with `alpha = 255` without
/// expanding `RGB8` into `RGBA8`.
///
/// # Errors
///
/// Returns [`GrayscaleError::InvalidDimensions`] if `width * height * 3` overflows, or
/// [`GrayscaleError::SourceTooSmall`] if `rgb.len() < width * height * 3`.
pub fn detect_rgb_grayscale_options(
    rgb: &[u8],
    width: usize,
    height: usize,
) -> Result<GrayscaleOptions, GrayscaleError> {
    let total_pixels =
        width.checked_mul(height).ok_or(GrayscaleError::InvalidDimensions { width, height })?;
    let required_bytes =
        total_pixels.checked_mul(3).ok_or(GrayscaleError::InvalidDimensions { width, height })?;
    let Some(rgb) = rgb.get(..required_bytes) else {
        return Err(GrayscaleError::SourceTooSmall { expected: required_bytes, actual: rgb.len() });
    };
    if total_pixels == 0 {
        return Ok(GrayscaleOptions::default());
    }
    let (chunks, _) = rgb.as_chunks::<3>();
    Ok(detect_grayscale_options_impl(width, height, |x, y| {
        let [r, g, b] = chunks.get(y * width + x).copied().unwrap_or([255, 255, 255]);
        [r, g, b, 255]
    }))
}

fn detect_grayscale_options_impl<F>(width: usize, height: usize, read_px: F) -> GrayscaleOptions
where
    F: Copy + Fn(usize, usize) -> [u8; 4],
{
    let total_pixels = width * height;
    // Compute O(1) integer grid stride targeting at most ~4,096 anchor points.
    let ratio = total_pixels / TARGET_GRID_SAMPLES;
    let mut stride = if ratio <= 1 {
        1
    } else {
        let mut s = 1usize << ((usize::BITS - 1 - ratio.leading_zeros()) / 2);
        s = (s + ratio / s) >> 1;
        s = (s + ratio / s) >> 1;
        s.max(1)
    };
    while width.div_ceil(stride) * height.div_ceil(stride) > TARGET_GRID_SAMPLES {
        stride += 1;
    }

    // -------------------------------------------------------------------------
    // Pre-pass: Check alpha coverage to avoid merging transparent PNGs into ink.
    // -------------------------------------------------------------------------
    let mut grid_total = 0usize;
    let mut transparent_count = 0usize;
    let mut opaque_count = 0usize;
    let mut opaque_luma_sum = 0u64;

    let mut y = 0;
    while y < height {
        let mut x = 0;
        while x < width {
            let [r, g, b, a] = read_px(x, y);
            grid_total += 1;
            if a < 64 {
                transparent_count += 1;
            }
            if a >= 128 {
                opaque_count += 1;
                let luma = (54 * u32::from(r) + 183 * u32::from(g) + 19 * u32::from(b) + 128) >> 8;
                opaque_luma_sum += u64::from(luma);
            }
            x += stride;
        }
        y += stride;
    }

    if opaque_count == 0 || grid_total == 0 {
        return GrayscaleOptions::default();
    }

    // If transparent pixels outnumber opaque pixels (floating glyphs/signatures),
    // composite onto white (255) for dark ink or black (0) for bright glyphs.
    // Otherwise, skip transparent corner/border cutouts during color analysis.
    let floating_on_transparent = transparent_count >= opaque_count;
    let skip_transparent = !floating_on_transparent && (transparent_count * 20 >= grid_total);
    let prelim_matte: u32 = if floating_on_transparent {
        let mean_opaque_y = (opaque_luma_sum / (opaque_count as u64)) as u32;
        if mean_opaque_y < 115 { 255 } else { 0 }
    } else {
        255
    };

    // -------------------------------------------------------------------------
    // Pass 1: Estimate dominant background RGB via gradient-weighted 8x8x8 mode
    // histogram (8 KB on stack) and accumulate 3x3 RGB covariance sums.
    // -------------------------------------------------------------------------
    let mut hist_w = [0u32; 512];
    let mut hist_r = [0u32; 512];
    let mut hist_g = [0u32; 512];
    let mut hist_b = [0u32; 512];

    let mut sample_count = 0usize;
    let mut sum_r = 0u64;
    let mut sum_g = 0u64;
    let mut sum_b = 0u64;
    let mut sum_rr = 0u64;
    let mut sum_rg = 0u64;
    let mut sum_rb = 0u64;
    let mut sum_gg = 0u64;
    let mut sum_gb = 0u64;
    let mut sum_bb = 0u64;

    let mut y = 0;
    while y < height {
        let is_y_border = y < stride || y + stride >= height;
        let ny = (y + 1).min(height - 1);
        let mut x = 0;
        while x < width {
            let px = read_px(x, y);
            if !(skip_transparent && px[3] < 64) {
                let (r, g, b) = composite_rgba(px, prelim_matte);
                sample_count += 1;

                let r64 = u64::from(r);
                let g64 = u64::from(g);
                let b64 = u64::from(b);
                sum_r += r64;
                sum_g += g64;
                sum_b += b64;
                sum_rr += r64 * r64;
                sum_rg += r64 * g64;
                sum_rb += r64 * b64;
                sum_gg += g64 * g64;
                sum_gb += g64 * b64;
                sum_bb += b64 * b64;

                // Weight flat pixels (and flat outer-perimeter pixels) higher so background wins
                // even in tight word crops with heavy ink density.
                let nx = (x + 1).min(width - 1);
                let (rx, gx, bx_c) = composite_rgba(read_px(nx, y), prelim_matte);
                let (ry, gy, by_c) = composite_rgba(read_px(x, ny), prelim_matte);

                let grad_l1 = (r.abs_diff(rx) + g.abs_diff(gx) + b.abs_diff(bx_c))
                    .max(r.abs_diff(ry) + g.abs_diff(gy) + b.abs_diff(by_c));
                let is_flat = grad_l1 <= 24;
                let is_border = is_y_border || x < stride || x + stride >= width;
                let weight: u32 =
                    1 + if is_flat { 2 } else { 0 } + if is_flat && is_border { 2 } else { 0 };

                let bin =
                    (((r >> 5) as usize) << 6) | (((g >> 5) as usize) << 3) | ((b >> 5) as usize);
                if let (Some(hw), Some(hr), Some(hg), Some(hb)) = (
                    hist_w.get_mut(bin),
                    hist_r.get_mut(bin),
                    hist_g.get_mut(bin),
                    hist_b.get_mut(bin),
                ) {
                    *hw += weight;
                    *hr += weight * r;
                    *hg += weight * g;
                    *hb += weight * b;
                }
            }
            x += stride;
        }
        y += stride;
    }

    if sample_count < 2 {
        return GrayscaleOptions::default();
    }

    // Locate the 8x8x8 bin with the strongest 3x3x3 neighborhood weight.
    let mut best_bin = 0usize;
    let mut best_cluster_w = 0u32;
    for (idx, &w_val) in hist_w.iter().enumerate() {
        if w_val == 0 {
            continue;
        }
        let br = (idx >> 6) as isize;
        let bg_idx = ((idx >> 3) & 7) as isize;
        let bb = (idx & 7) as isize;
        let mut cw = 0u32;
        for dr in -1..=1 {
            let nr = br + dr;
            if !(0..8).contains(&nr) {
                continue;
            }
            for dg in -1..=1 {
                let ng = bg_idx + dg;
                if !(0..8).contains(&ng) {
                    continue;
                }
                for db in -1..=1 {
                    let nb = bb + db;
                    if (0..8).contains(&nb) {
                        let n_idx = ((nr as usize) << 6) | ((ng as usize) << 3) | (nb as usize);
                        cw += hist_w.get(n_idx).copied().unwrap_or(0);
                    }
                }
            }
        }
        if cw > best_cluster_w {
            best_cluster_w = cw;
            best_bin = idx;
        }
    }

    let mut acc_w = 0u64;
    let mut acc_r = 0u64;
    let mut acc_g = 0u64;
    let mut acc_b = 0u64;
    let peak_r = (best_bin >> 6) as isize;
    let peak_g = ((best_bin >> 3) & 7) as isize;
    let peak_b = (best_bin & 7) as isize;
    for dr in -1..=1 {
        for dg in -1..=1 {
            for db in -1..=1 {
                let (nr, ng, nb) = (peak_r + dr, peak_g + dg, peak_b + db);
                if (0..8).contains(&nr) && (0..8).contains(&ng) && (0..8).contains(&nb) {
                    let n_idx = ((nr as usize) << 6) | ((ng as usize) << 3) | (nb as usize);
                    acc_w += u64::from(hist_w.get(n_idx).copied().unwrap_or(0));
                    acc_r += u64::from(hist_r.get(n_idx).copied().unwrap_or(0));
                    acc_g += u64::from(hist_g.get(n_idx).copied().unwrap_or(0));
                    acc_b += u64::from(hist_b.get(n_idx).copied().unwrap_or(0));
                }
            }
        }
    }

    let bg_r = ((acc_r + acc_w / 2) / acc_w.max(1)) as i32;
    let bg_g = ((acc_g + acc_w / 2) / acc_w.max(1)) as i32;
    let bg_b = ((acc_b + acc_w / 2) / acc_w.max(1)) as i32;
    let bg_y = (54 * bg_r + 183 * bg_g + 19 * bg_b + 128) >> 8;
    let bg_min = bg_r.min(bg_g).min(bg_b);
    let bg_max = bg_r.max(bg_g).max(bg_b);
    let bg_chroma = bg_max - bg_min;

    // Compute 1st principal component from Pass 1 sums and L1-normalize to Q10 fixed-point
    // so PCA contrast lives on the exact same [0..255] scale as Bt709/Min/Max.
    let pca_axis = compute_first_pc(
        sample_count,
        [sum_r, sum_g, sum_b],
        [sum_rr, sum_rg, sum_rb, sum_gg, sum_gb, sum_bb],
    );
    let [pa0, pa1, pa2] = pca_axis;
    let l1_norm = pa0.abs() + pa1.abs() + pa2.abs();
    let q10_scale = if l1_norm > 1e-9 { 1024.0 / l1_norm } else { 0.0 };
    let wr_q10 = round_f64_to_i32(pa0 * q10_scale);
    let wg_q10 = round_f64_to_i32(pa1 * q10_scale);
    let wb_q10 = round_f64_to_i32(pa2 * q10_scale);

    // -------------------------------------------------------------------------
    // Pass 2: Climb transition ramps to true stroke peaks, neutralize ClearType
    // R-B dipoles, detect flat highlighter fills, and score all 4 modes.
    // -------------------------------------------------------------------------
    let mut strong_edges = ContrastStats::default();
    let mut strong_all = ContrastStats::default();
    let mut faint_edges = ContrastStats::default();
    let mut highlighter_fill_count = 0usize;

    let sample_rgb = |px_x: usize, px_y: usize| -> (u32, u32, u32) {
        composite_rgba(read_px(px_x, px_y), prelim_matte)
    };
    let l1_from_bg = |(r, g, b): (u32, u32, u32)| -> i32 {
        (r as i32 - bg_r).abs() + (g as i32 - bg_g).abs() + (b as i32 - bg_b).abs()
    };

    let mut y = 0;
    while y < height {
        let ym2 = y.saturating_sub(2);
        let yp2 = (y + 2).min(height - 1);
        let mut x = 0;
        while x < width {
            let px = read_px(x, y);
            if !(skip_transparent && px[3] < 64) {
                let c0 = composite_rgba(px, prelim_matte);
                let xm2 = x.saturating_sub(2);
                let xp2 = (x + 2).min(width - 1);

                let local_grad = chebyshev_diff(c0, sample_rgb(xm2, y))
                    .max(chebyshev_diff(c0, sample_rgb(xp2, y)))
                    .max(chebyshev_diff(c0, sample_rgb(x, ym2)))
                    .max(chebyshev_diff(c0, sample_rgb(x, yp2)));

                // Detect flat, bright chromatic area fills (e.g., yellow highlighter over dark ink)
                // that stay near paper white in Bt709 but would turn dark in MinChannel.
                let p0_y = ((54 * c0.0 + 183 * c0.1 + 19 * c0.2 + 128) >> 8) as i32;
                let p0_min = c0.0.min(c0.1).min(c0.2) as i32;
                if local_grad <= 16 && (bg_y - p0_y) <= 55 && (bg_min - p0_min) >= 85 {
                    highlighter_fill_count += 1;
                }

                // 2-step greedy hill-climb to snap anti-aliased / ClearType transition pixels
                // onto the local stroke core furthest from background.
                let (mut bx, mut by) = (x, y);
                let mut best_c = c0;
                let mut best_l1 = l1_from_bg(c0);

                for _ in 0..2 {
                    let mut next_pos = (bx, by);
                    for (nx, ny) in [
                        (bx.saturating_sub(1), by),
                        ((bx + 1).min(width - 1), by),
                        (bx, by.saturating_sub(1)),
                        (bx, (by + 1).min(height - 1)),
                    ] {
                        let nc = sample_rgb(nx, ny);
                        let nl1 = l1_from_bg(nc);
                        if nl1 > best_l1 {
                            best_l1 = nl1;
                            best_c = nc;
                            next_pos = (nx, ny);
                        }
                    }
                    if next_pos == (bx, by) {
                        break;
                    }
                    (bx, by) = next_pos;
                }

                let (mut fr, mut fg_c, mut fb) =
                    (best_c.0 as i32, best_c.1 as i32, best_c.2 as i32);

                // ClearType subpixel dipole check: if stroke peak has strong R-B tint and a
                // horizontal neighbor within 1..=2 px has an opposing R-B tint, average the pair.
                let rb_peak = fr - fb;
                if rb_peak.abs() >= 35 && width >= 3 {
                    let mut partner: Option<(i32, i32, i32)> = None;
                    for dx in [-1isize, 1, -2, 2] {
                        let nx = (bx as isize + dx).clamp(0, width as isize - 1) as usize;
                        if nx == bx {
                            continue;
                        }
                        let (nr, ng, nb) = sample_rgb(nx, by);
                        let rb_n = (nr as i32) - (nb as i32);
                        if rb_n.abs() >= 35 && (rb_peak * rb_n) < 0 {
                            partner = Some((nr as i32, ng as i32, nb as i32));
                            break;
                        }
                    }
                    if let Some((nr, ng, nb)) = partner {
                        fr = (fr + nr + 1) >> 1;
                        fg_c = (fg_c + ng + 1) >> 1;
                        fb = (fb + nb + 1) >> 1;
                    }
                }

                let cheb_bg = (fr - bg_r).abs().max((fg_c - bg_g).abs()).max((fb - bg_b).abs());
                let bg_stats = [bg_r, bg_g, bg_b, bg_y, bg_min, bg_max];
                let pca_w = [wr_q10, wg_q10, wb_q10];

                if cheb_bg >= 24 {
                    strong_all.record(fr, fg_c, fb, bg_stats, pca_w);
                    if local_grad >= 16 {
                        strong_edges.record(fr, fg_c, fb, bg_stats, pca_w);
                    }
                } else if cheb_bg >= 10 && local_grad >= 8 {
                    faint_edges.record(fr, fg_c, fb, bg_stats, pca_w);
                }
            }
            x += stride;
        }
        y += stride;
    }

    let stats = if strong_edges.count >= 8 {
        strong_edges
    } else if strong_all.count >= 8 {
        strong_all
    } else if faint_edges.count >= 4 {
        faint_edges
    } else if bg_y <= 100 && bg_max <= 115 {
        return GrayscaleOptions { mode: GrayscaleMode::MaxChannel, alpha_matte: 0, invert: true };
    } else {
        return GrayscaleOptions {
            mode: GrayscaleMode::Bt709,
            alpha_matte: prelim_matte as u8,
            invert: false,
        };
    };

    let n = stats.count as i64;
    let mean_bt709 = (stats.sum_bt709 / n) as i32;
    let mean_min = (stats.sum_min / n) as i32;
    let mean_inv_max = (stats.sum_inv_max / n) as i32;
    let mean_pca = ((stats.sum_pca_q10.abs() / n) >> 10) as i32;

    // -------------------------------------------------------------------------
    // Decision Tree: Dark Mode -> AutoPca -> MinChannel -> Bt709
    // -------------------------------------------------------------------------
    let can_use_dark_mode =
        bg_y <= 115 && bg_max <= 125 && mean_inv_max > mean_bt709 && mean_inv_max >= 25;
    if can_use_dark_mode && mean_pca <= mean_inv_max + 35 {
        return GrayscaleOptions { mode: GrayscaleMode::MaxChannel, alpha_matte: 0, invert: true };
    }

    let has_highlighter_fill =
        highlighter_fill_count * 50 >= sample_count && stats.dark_bt709_count * 5 >= stats.count;
    let can_use_min_channel = bg_min >= 140 && bg_chroma <= 55 && !has_highlighter_fill;

    // Penalize Bt709 when the background itself is very dark so dark-on-saturated-color banners prefer AutoPca.
    let usable_bt709 = if bg_y >= 85 { mean_bt709 } else { mean_bt709 - (85 - bg_y) };
    let usable_min = if can_use_min_channel { mean_min } else { i32::MIN };
    let usable_inv_max = if can_use_dark_mode { mean_inv_max } else { i32::MIN };
    let best_fixed = usable_bt709.max(usable_min).max(usable_inv_max);

    if mean_pca >= 28
        && ((best_fixed < 55 && mean_pca >= best_fixed.max(0) + 20)
            || (best_fixed < 110 && mean_pca >= best_fixed + 32))
    {
        let pca_matte =
            if floating_on_transparent { prelim_matte as u8 } else { bg_y.clamp(0, 255) as u8 };
        let invert_pca = should_invert_auto_pca(
            width,
            height,
            stride,
            u32::from(pca_matte),
            pca_axis,
            [bg_r, bg_g, bg_b],
            read_px,
        );
        return GrayscaleOptions {
            mode: GrayscaleMode::AutoPca,
            alpha_matte: pca_matte,
            invert: invert_pca,
        };
    }

    let rescues_mixed_colored_ink =
        stats.weak_colored_count * 10 >= stats.count && stats.weak_colored_count >= 4;
    if can_use_min_channel
        && ((mean_min >= mean_bt709 + 20 && mean_min >= 35) || rescues_mixed_colored_ink)
    {
        return GrayscaleOptions {
            mode: GrayscaleMode::MinChannel,
            alpha_matte: 255,
            invert: false,
        };
    }

    GrayscaleOptions {
        mode: GrayscaleMode::Bt709,
        alpha_matte: if floating_on_transparent { prelim_matte as u8 } else { 255 },
        invert: false,
    }
}

#[derive(Default, Clone, Copy)]
struct ContrastStats {
    count: usize,
    sum_bt709: i64,
    sum_min: i64,
    sum_inv_max: i64,
    sum_pca_q10: i64,
    dark_bt709_count: usize,
    weak_colored_count: usize,
}

impl ContrastStats {
    #[inline(always)]
    fn record(&mut self, fr: i32, fg_c: i32, fb: i32, bg: [i32; 6], pca_w: [i32; 3]) {
        let [bg_r, bg_g, bg_b, bg_y, bg_min, bg_max] = bg;
        let [pw0, pw1, pw2] = pca_w;
        let fg_y = (54 * fr + 183 * fg_c + 19 * fb + 128) >> 8;
        let fg_min = fr.min(fg_c).min(fb);
        let fg_max = fr.max(fg_c).max(fb);

        let c_bt709 = bg_y - fg_y;
        let c_min = bg_min - fg_min;
        let c_inv_max = fg_max - bg_max;
        let c_pca_q10 = pw0 * (fr - bg_r) + pw1 * (fg_c - bg_g) + pw2 * (fb - bg_b);

        self.count += 1;
        self.sum_bt709 += i64::from(c_bt709);
        self.sum_min += i64::from(c_min);
        self.sum_inv_max += i64::from(c_inv_max);
        self.sum_pca_q10 += i64::from(c_pca_q10);

        if c_bt709 >= 130 {
            self.dark_bt709_count += 1;
        }
        if (fg_max - fg_min) >= 35 && c_bt709 < 125 && c_min >= c_bt709 + 28 && c_min >= 40 {
            self.weak_colored_count += 1;
        }
    }
}

#[inline(always)]
fn chebyshev_diff(a: (u32, u32, u32), b: (u32, u32, u32)) -> u32 {
    a.0.abs_diff(b.0).max(a.1.abs_diff(b.1)).max(a.2.abs_diff(b.2))
}

/// Computes the dominant unit eigenvector of the 3x3 RGB covariance matrix from Pass 1 sums.
fn compute_first_pc(n: usize, sums: [u64; 3], sq_sums: [u64; 6]) -> [f64; 3] {
    let [sum_r, sum_g, sum_b] = sums;
    let [sum_rr, sum_rg, sum_rb, sum_gg, sum_gb, sum_bb] = sq_sums;
    let inv_n = 1.0 / (n as f64);
    let mr = (sum_r as f64) * inv_n;
    let mg = (sum_g as f64) * inv_n;
    let mb = (sum_b as f64) * inv_n;

    let c_rr = (sum_rr as f64) * inv_n - mr * mr;
    let c_rg = (sum_rg as f64) * inv_n - mr * mg;
    let c_rb = (sum_rb as f64) * inv_n - mr * mb;
    let c_gg = (sum_gg as f64) * inv_n - mg * mg;
    let c_gb = (sum_gb as f64) * inv_n - mg * mb;
    let c_bb = (sum_bb as f64) * inv_n - mb * mb;

    let mut best_v = [0.2126_f64, 0.7152_f64, 0.0722_f64];
    let mut best_rq = -1.0_f64;

    for start in [(1.0_f64, 0.0, 0.0), (0.0, 1.0, 0.0), (0.0, 0.0, 1.0)] {
        let (mut vx, mut vy, mut vz) = start;
        for _ in 0..12 {
            let nx = c_rr * vx + c_rg * vy + c_rb * vz;
            let ny = c_rg * vx + c_gg * vy + c_gb * vz;
            let nz = c_rb * vx + c_gb * vy + c_bb * vz;
            let norm_sq = nx * nx + ny * ny + nz * nz;
            if norm_sq <= 1e-18 {
                break;
            }
            let inv_norm = 1.0 / norm_sq.sqrt();
            vx = nx * inv_norm;
            vy = ny * inv_norm;
            vz = nz * inv_norm;
        }
        let cv0 = c_rr * vx + c_rg * vy + c_rb * vz;
        let cv1 = c_rg * vx + c_gg * vy + c_gb * vz;
        let cv2 = c_rb * vx + c_gb * vy + c_bb * vz;
        let rq = vx * cv0 + vy * cv1 + vz * cv2;
        if rq > best_rq {
            best_rq = rq;
            best_v = [vx, vy, vz];
        }
    }
    best_v
}

/// Checks whether `convert_auto_pca`'s majority-midpoint rule maps `bg` toward 0
/// (which occurs on tight crops where thick foreground strokes exceed 50% of pixels).
fn should_invert_auto_pca<F>(
    width: usize,
    height: usize,
    stride: usize,
    matte: u32,
    v: [f64; 3],
    bg: [i32; 3],
    read_px: F,
) -> bool
where
    F: Copy + Fn(usize, usize) -> [u8; 4],
{
    let [v0, v1, v2] = v;
    let [bg0, bg1, bg2] = bg;
    let mut p_min = f64::INFINITY;
    let mut p_max = f64::NEG_INFINITY;
    let mut count = 0usize;

    let mut y = 0;
    while y < height {
        let mut x = 0;
        while x < width {
            let (r, g, b) = composite_rgba(read_px(x, y), matte);
            let p = v0 * f64::from(r) + v1 * f64::from(g) + v2 * f64::from(b);
            p_min = p_min.min(p);
            p_max = p_max.max(p);
            count += 1;
            x += stride;
        }
        y += stride;
    }

    let mid = 0.5 * (p_min + p_max);
    let mut above_mid = 0usize;
    let mut y = 0;
    while y < height {
        let mut x = 0;
        while x < width {
            let (r, g, b) = composite_rgba(read_px(x, y), matte);
            let p = v0 * f64::from(r) + v1 * f64::from(g) + v2 * f64::from(b);
            if p >= mid {
                above_mid += 1;
            }
            x += stride;
        }
        y += stride;
    }

    let p_bg = v0 * f64::from(bg0) + v1 * f64::from(bg1) + v2 * f64::from(bg2);
    if above_mid * 2 >= count { p_bg < mid } else { p_bg > mid }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composites_transparent_black_png_onto_white_matte() -> Result<(), GrayscaleError> {
        // Black ink (0,0,0,255) next to transparent background (0,0,0,0)
        let rgba = [0, 0, 0, 255, 0, 0, 0, 0];
        let gray = rgba_to_grayscale(&rgba, GrayscaleOptions::default())?;
        assert_eq!(gray, vec![0, 255]);

        // Transparent white ink on black matte inverted to dark-on-light
        let light_on_dark = [255, 255, 255, 255, 255, 255, 255, 0];
        let inverted = rgba_to_grayscale(
            &light_on_dark,
            GrayscaleOptions::new().with_alpha_matte(0).with_invert(true),
        )?;
        assert_eq!(inverted, vec![0, 255]);
        Ok(())
    }

    #[test]
    fn composite_single_matches_exact_rounded_division() {
        let step = if cfg!(miri) { 17usize } else { 1usize };
        for matte in [0u32, 128, 255] {
            for c in (0u8..=255).step_by(step) {
                for a in (0u8..=255).step_by(step) {
                    let expected =
                        (u32::from(c) * u32::from(a) + matte * (255 - u32::from(a)) + 127) / 255;
                    assert_eq!(composite_single(c, a, matte), expected);
                }
            }
        }
    }

    #[test]
    fn auto_pca_separates_isoluminant_red_text_on_teal_background() -> Result<(), GrayscaleError> {
        // Teal background (60, 150, 140) -> BT.709 luma = 130
        // Red-orange text (228, 114, 15) -> BT.709 luma = 131
        let mut rgba = Vec::with_capacity(100 * 4);
        for i in 0..100 {
            if i < 80 {
                rgba.extend_from_slice(&[60, 150, 140, 255]);
            } else {
                rgba.extend_from_slice(&[228, 114, 15, 255]);
            }
        }

        let bt709 = rgba_to_grayscale(&rgba, GrayscaleOptions::default())?;
        let b0 = i32::from(bt709.first().copied().unwrap_or(0));
        let b90 = i32::from(bt709.get(90).copied().unwrap_or(0));
        assert!((b0 - b90).abs() <= 2);

        let pca =
            rgba_to_grayscale(&rgba, GrayscaleOptions::new().with_mode(GrayscaleMode::AutoPca))?;
        // Majority background maps near 255 (white), minority isoluminant text maps near 0 (ink)
        assert!(pca.first().copied().unwrap_or(0) >= 250);
        assert!(pca.get(90).copied().unwrap_or(255) <= 5);
        Ok(())
    }

    #[test]
    fn rgb_and_rgba_agree_across_all_modes() -> Result<(), GrayscaleError> {
        let rgb: Vec<u8> = [
            [10, 40, 200],
            [240, 235, 230],
            [240, 235, 230],
            [240, 235, 230],
            [220, 30, 40],
            [30, 190, 50],
            [128, 128, 128],
            [0, 0, 0],
            [255, 255, 255],
            [240, 235, 230],
        ]
        .into_iter()
        .flatten()
        .collect();
        let mut rgba = Vec::with_capacity((rgb.len() / 3) * 4);
        for &[r, g, b] in rgb.as_chunks::<3>().0 {
            rgba.extend_from_slice(&[r, g, b, 255]);
        }

        let modes = [
            GrayscaleMode::Bt709,
            GrayscaleMode::Bt601,
            GrayscaleMode::MinChannel,
            GrayscaleMode::MaxChannel,
            GrayscaleMode::RedChannel,
            GrayscaleMode::GreenChannel,
            GrayscaleMode::BlueChannel,
            GrayscaleMode::AutoPca,
        ];
        for mode in modes {
            for invert in [false, true] {
                let opts = GrayscaleOptions::new().with_mode(mode).with_invert(invert);
                assert_eq!(rgb_to_grayscale(&rgb, opts)?, rgba_to_grayscale(&rgba, opts)?);
            }
        }
        Ok(())
    }

    #[test]
    fn validates_lengths_and_mode_parsing() -> Result<(), GrayscaleError> {
        assert!(matches!(
            rgba_to_grayscale(&[0, 1, 2], GrayscaleOptions::default()),
            Err(GrayscaleError::InvalidRgbaLength { actual: 3 })
        ));
        assert!(matches!(
            rgb_to_grayscale(&[0, 1], GrayscaleOptions::default()),
            Err(GrayscaleError::InvalidRgbLength { actual: 2 })
        ));
        let mut tiny = [0u8; 1];
        assert!(matches!(
            rgba_to_grayscale_into(&[0; 8], &mut tiny, GrayscaleOptions::default()),
            Err(GrayscaleError::DestinationTooSmall { expected: 2, actual: 1 })
        ));
        assert_eq!("bt709".parse::<GrayscaleMode>()?, GrayscaleMode::Bt709);
        assert_eq!("auto-pca".parse::<GrayscaleMode>()?, GrayscaleMode::AutoPca);
        assert_eq!("minChannel".parse::<GrayscaleMode>()?, GrayscaleMode::MinChannel);
        assert!("bogus".parse::<GrayscaleMode>().is_err());
        Ok(())
    }

    fn make_canvas(w: usize, h: usize, bg: [u8; 4]) -> Vec<u8> {
        let mut buf = Vec::with_capacity(w * h * 4);
        for _ in 0..(w * h) {
            buf.extend_from_slice(&bg);
        }
        buf
    }

    fn set_px(buf: &mut [u8], w: usize, x: usize, y: usize, c: [u8; 4]) {
        let off = (y * w + x) * 4;
        if let Some(slot) = buf.get_mut(off..off + 4) {
            slot.copy_from_slice(&c);
        }
    }

    #[test]
    fn picks_bt709_on_cleartype_subpixel_black_text() -> Result<(), GrayscaleError> {
        let (w, h) = (32, 32);
        let mut img = make_canvas(w, h, [255, 255, 255, 255]);
        for y in 4..28 {
            set_px(&mut img, w, 6, y, [255, 190, 95, 255]);
            set_px(&mut img, w, 7, y, [25, 25, 30, 255]);
            set_px(&mut img, w, 8, y, [95, 190, 255, 255]);

            set_px(&mut img, w, 18, y, [255, 235, 45, 255]);
            set_px(&mut img, w, 19, y, [45, 55, 245, 255]);
        }
        let opts = detect_grayscale_options(&img, w, h)?;
        assert_eq!(opts.mode, GrayscaleMode::Bt709);
        assert!(!opts.invert);
        Ok(())
    }

    #[test]
    fn picks_min_channel_for_faint_colored_pen_and_mixed_ink_forms() -> Result<(), GrayscaleError> {
        let (w, h) = (32, 32);
        let mut img = make_canvas(w, h, [248, 248, 246, 255]);
        for y in 4..28 {
            set_px(&mut img, w, 6, y, [20, 20, 20, 255]);
            set_px(&mut img, w, 12, y, [20, 20, 20, 255]);
            set_px(&mut img, w, 18, y, [20, 20, 20, 255]);
            set_px(&mut img, w, 24, y, [75, 198, 85, 255]);
        }
        let opts = detect_grayscale_options(&img, w, h)?;
        assert_eq!(opts.mode, GrayscaleMode::MinChannel);
        assert!(!opts.invert);

        // Verify RGB8 detector agrees identically with opaque RGBA8.
        let rgb: Vec<u8> =
            img.as_chunks::<4>().0.iter().flat_map(|&[r, g, b, _]| [r, g, b]).collect();
        assert_eq!(detect_rgb_grayscale_options(&rgb, w, h)?, opts);
        Ok(())
    }

    #[test]
    fn vetoes_min_channel_when_yellow_highlighter_covers_black_text() -> Result<(), GrayscaleError>
    {
        let (w, h) = (40, 40);
        let mut img = make_canvas(w, h, [252, 252, 252, 255]);
        for y in 12..28 {
            for x in 4..36 {
                set_px(&mut img, w, x, y, [252, 245, 75, 255]);
            }
        }
        for y in 6..34 {
            for x in [8, 14, 20, 26, 32] {
                set_px(&mut img, w, x, y, [20, 20, 20, 255]);
            }
        }
        let opts = detect_grayscale_options(&img, w, h)?;
        assert_eq!(opts.mode, GrayscaleMode::Bt709);
        assert!(!opts.invert);
        Ok(())
    }

    #[test]
    fn distinguishes_dark_mode_from_underexposed_gray_scan() -> Result<(), GrayscaleError> {
        let (w, h) = (32, 32);
        let mut dark_ide = make_canvas(w, h, [24, 26, 32, 255]);
        for y in 4..28 {
            set_px(&mut dark_ide, w, 8, y, [80, 150, 240, 255]);
            set_px(&mut dark_ide, w, 16, y, [235, 80, 85, 255]);
            set_px(&mut dark_ide, w, 24, y, [210, 210, 215, 255]);
        }
        let dark_opts = detect_grayscale_options(&dark_ide, w, h)?;
        assert_eq!(dark_opts.mode, GrayscaleMode::MaxChannel);
        assert!(dark_opts.invert);
        assert_eq!(dark_opts.alpha_matte, 0);

        let mut dim_scan = make_canvas(w, h, [92, 90, 88, 255]);
        for y in 4..28 {
            set_px(&mut dim_scan, w, 10, y, [18, 18, 18, 255]);
            set_px(&mut dim_scan, w, 20, y, [18, 18, 18, 255]);
        }
        let scan_opts = detect_grayscale_options(&dim_scan, w, h)?;
        assert_eq!(scan_opts.mode, GrayscaleMode::Bt709);
        assert!(!scan_opts.invert);
        Ok(())
    }

    #[test]
    fn picks_auto_pca_for_isoluminant_and_colored_button_text() -> Result<(), GrayscaleError> {
        let (w, h) = (32, 32);
        let mut iso = make_canvas(w, h, [60, 150, 140, 255]);
        for y in 6..26 {
            set_px(&mut iso, w, 10, y, [228, 114, 15, 255]);
            set_px(&mut iso, w, 20, y, [228, 114, 15, 255]);
        }
        let iso_opts = detect_grayscale_options(&iso, w, h)?;
        assert_eq!(iso_opts.mode, GrayscaleMode::AutoPca);
        assert!(!iso_opts.invert);

        let mut btn = make_canvas(w, h, [230, 75, 30, 255]);
        for y in 6..26 {
            set_px(&mut btn, w, 12, y, [250, 250, 250, 255]);
            set_px(&mut btn, w, 20, y, [250, 250, 250, 255]);
        }
        let btn_opts = detect_grayscale_options(&btn, w, h)?;
        assert_eq!(btn_opts.mode, GrayscaleMode::AutoPca);
        assert!(!btn_opts.invert);
        Ok(())
    }
}
