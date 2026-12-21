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
}
