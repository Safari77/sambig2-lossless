//! Wolf-Jolion local adaptive binarization for converting grayscale images into 1-bit [`BitImage`].
//!
//! Uses summed-area tables (integral images) to compute local window mean and
//! standard deviation in $O(W \cdot H)$ time independent of window size, applying
//! the Wolf-Jolion threshold formula:
//!
//! $$T(x, y) = (1 - k)\,\mu(x, y) + k\,M + k\,\frac{\sigma(x, y)}{R_{\max}}(\mu(x, y) - M)$$
//!
//! where $M$ is the global minimum gray value and $R_{\max}$ is the maximum local
//! standard deviation across the image.

use std::{fmt, str::FromStr};

use crate::bitmap::{BitImage, BitmapError};

/// Errors returned when parsing Wolf-Jolion parameters or binarizing grayscale input.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WolfJolionError {
    /// Failed to parse a Wolf-Jolion CLI argument string.
    InvalidArgument(String),
    /// Window size must be at least 1.
    InvalidWindowSize(u32),
    /// Parameter `k` must be a finite floating-point number.
    InvalidK,
    /// Grayscale buffer length does not match `width * height`.
    InvalidBufferLength {
        /// Expected pixel count (`width * height`).
        expected: usize,
        /// Actual slice length supplied.
        actual: usize,
    },
    /// Failed to allocate or build the output [`BitImage`].
    Bitmap(BitmapError),
}

impl fmt::Display for WolfJolionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidArgument(msg) => f.write_str(msg),
            Self::InvalidWindowSize(w) => {
                write!(f, "invalid wolf-jolion window_size {w}: must be at least 1")
            }
            Self::InvalidK => f.write_str("invalid wolf-jolion k: must be a finite float"),
            Self::InvalidBufferLength { expected, actual } => {
                write!(
                    f,
                    "invalid grayscale buffer length: expected {expected} bytes, got {actual}"
                )
            }
            Self::Bitmap(err) => write!(f, "bitmap error during binarization: {err}"),
        }
    }
}

impl std::error::Error for WolfJolionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Bitmap(err) => Some(err),
            _ => None,
        }
    }
}

impl From<BitmapError> for WolfJolionError {
    fn from(err: BitmapError) -> Self {
        Self::Bitmap(err)
    }
}

/// Configuration parameters for Wolf-Jolion adaptive thresholding.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WolfJolionConfig {
    /// Local square window size in pixels (default `15`).
    pub window_size: u32,
    /// Contrast sensitivity parameter `k` (default `0.5`).
    pub k: f32,
}

impl Default for WolfJolionConfig {
    fn default() -> Self {
        Self { window_size: 15, k: 0.5 }
    }
}

impl WolfJolionConfig {
    /// Creates a new configuration after validating `window_size` and `k`.
    ///
    /// # Errors
    ///
    /// Returns [`WolfJolionError::InvalidWindowSize`] if `window_size == 0` or
    /// [`WolfJolionError::InvalidK`] if `k` is NaN or infinite.
    pub fn new(window_size: u32, k: f32) -> Result<Self, WolfJolionError> {
        if window_size == 0 {
            return Err(WolfJolionError::InvalidWindowSize(window_size));
        }
        if !k.is_finite() {
            return Err(WolfJolionError::InvalidK);
        }
        Ok(Self { window_size, k })
    }

    /// Parses `"default"` or `"window_size,k"` (for example `"15,0.5"`).
    ///
    /// # Errors
    ///
    /// Returns [`WolfJolionError`] if the string is malformed or parameters are invalid.
    pub fn parse_arg(s: &str) -> Result<Self, WolfJolionError> {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("default") {
            return Ok(Self::default());
        }
        let mut iter = trimmed.split(',');
        let (Some(w_part), Some(k_part), None) = (iter.next(), iter.next(), iter.next()) else {
            return Err(WolfJolionError::InvalidArgument(
                "wolf-jolion requires 'default' or exactly 2 comma-separated values: window_size,k"
                    .to_owned(),
            ));
        };
        let window_size = w_part.trim().parse::<u32>().map_err(|_| {
            WolfJolionError::InvalidArgument(
                "invalid window_size value (must be a positive integer)".to_owned(),
            )
        })?;
        let k = k_part.trim().parse::<f32>().map_err(|_| {
            WolfJolionError::InvalidArgument("invalid k value (must be a finite float)".to_owned())
        })?;
        Self::new(window_size, k)
    }
}

impl FromStr for WolfJolionConfig {
    type Err = WolfJolionError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_arg(s)
    }
}

/// Per-pixel Wolf-Jolion adaptive thresholding statistics.
#[derive(Debug, Clone)]
pub struct WolfJolionStats {
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Per-pixel adaptive threshold `T(x, y)`.
    pub thresholds: Vec<f64>,
    /// Per-pixel normalized local contrast `std_dev / Rmax` in `[0.0, 1.0]`.
    pub normalized_std_dev: Vec<f64>,
    /// Global minimum luminance `M` observed in the input.
    pub global_min: u8,
    /// Global maximum luminance observed in the input.
    pub global_max: u8,
    /// Maximum local standard deviation `Rmax`.
    pub r_max: f64,
}

/// Updates vertical rolling column sums by adding `row` and optionally tracking global min/max.
#[inline]
fn add_row_to_cols(
    row: &[u8],
    col_sum: &mut [u64],
    col_sq_sum: &mut [u64],
    track_minmax: Option<(&mut u8, &mut u8)>,
) {
    if let Some((gmin, gmax)) = track_minmax {
        let mut local_min = *gmin;
        let mut local_max = *gmax;
        for ((&px, s), sq) in row.iter().zip(col_sum.iter_mut()).zip(col_sq_sum.iter_mut()) {
            if px < local_min {
                local_min = px;
            }
            if px > local_max {
                local_max = px;
            }
            let v = u64::from(px);
            *s += v;
            *sq += v * v;
        }
        *gmin = local_min;
        *gmax = local_max;
    } else {
        for ((&px, s), sq) in row.iter().zip(col_sum.iter_mut()).zip(col_sq_sum.iter_mut()) {
            let v = u64::from(px);
            *s += v;
            *sq += v * v;
        }
    }
}

/// Updates vertical rolling column sums by subtracting `row`.
#[inline]
fn sub_row_from_cols(row: &[u8], col_sum: &mut [u64], col_sq_sum: &mut [u64]) {
    for ((&px, s), sq) in row.iter().zip(col_sum.iter_mut()).zip(col_sq_sum.iter_mut()) {
        let v = u64::from(px);
        *s -= v;
        *sq -= v * v;
    }
}

/// Converts a non-negative `u64` sum (`< 2^63`) to `f64` using signed conversion (`vcvtsi2sd`)
/// instead of the multi-instruction unsigned 64-bit software emulation on x86-64.
#[inline]
const fn sum_to_f64(v: u64) -> f64 {
    v.cast_signed() as f64
}

/// Runs a separable 2D sliding box filter over `luma`, invoking `on_row` for each row `y`
/// with the current vertical column sums `(col_sum, col_sq_sum)` and vertical window height `win_h`.
fn for_each_window_row<F>(
    luma: &[u8],
    w: usize,
    h: usize,
    half_w: usize,
    mut track_minmax: Option<(&mut u8, &mut u8)>,
    mut on_row: F,
) where
    F: FnMut(usize, &[u8], &[u64], &[u64], usize),
{
    let mut col_sum = vec![0u64; w];
    let mut col_sq_sum = vec![0u64; w];

    let init_rows = (half_w + 1).min(h);
    for ry in 0..init_rows {
        if let Some(row) = luma.get(ry * w..(ry + 1) * w) {
            add_row_to_cols(
                row,
                &mut col_sum,
                &mut col_sq_sum,
                track_minmax.as_mut().map(|(a, b)| (&mut **a, &mut **b)),
            );
        }
    }

    for y in 0..h {
        if y > 0 {
            let add_y = y + half_w;
            if add_y < h
                && let Some(row) = luma.get(add_y * w..(add_y + 1) * w)
            {
                add_row_to_cols(
                    row,
                    &mut col_sum,
                    &mut col_sq_sum,
                    track_minmax.as_mut().map(|(a, b)| (&mut **a, &mut **b)),
                );
            }
            if y > half_w {
                let sub_y = y - half_w - 1;
                if let Some(row) = luma.get(sub_y * w..(sub_y + 1) * w) {
                    sub_row_from_cols(row, &mut col_sum, &mut col_sq_sum);
                }
            }
        }
        let y1 = y.saturating_sub(half_w);
        let y2 = (y + half_w).min(h - 1);
        let win_h = y2 - y1 + 1;
        if let Some(src_row) = luma.get(y * w..(y + 1) * w) {
            on_row(y, src_row, &col_sum, &col_sq_sum, win_h);
        }
    }
}

/// Computes Wolf-Jolion adaptive thresholds and normalized local contrast via a separable
/// sliding box filter in $O(W \cdot H)$ time with $O(W)$ temporary working memory.
///
/// # Errors
///
/// Returns [`WolfJolionError`] if `config` is invalid or `luma.len() != width * height`.
pub fn compute_wolf_jolion_stats(
    luma: &[u8],
    width: u32,
    height: u32,
    config: &WolfJolionConfig,
) -> Result<WolfJolionStats, WolfJolionError> {
    if config.window_size == 0 {
        return Err(WolfJolionError::InvalidWindowSize(config.window_size));
    }
    if !config.k.is_finite() {
        return Err(WolfJolionError::InvalidK);
    }

    let w_usize = width as usize;
    let h_usize = height as usize;
    let total =
        w_usize.checked_mul(h_usize).ok_or(BitmapError::DimensionsOverflow { width, height })?;
    if luma.len() != total {
        return Err(WolfJolionError::InvalidBufferLength { expected: total, actual: luma.len() });
    }
    if total == 0 {
        return Ok(WolfJolionStats {
            width,
            height,
            thresholds: Vec::new(),
            normalized_std_dev: Vec::new(),
            global_min: 0,
            global_max: 0,
            r_max: 0.0,
        });
    }

    let half_w = (config.window_size / 2) as usize;
    let mut means = vec![0.0f64; total];
    let mut std_devs = vec![0.0f64; total];
    let mut global_min = u8::MAX;
    let mut global_max = 0u8;
    let mut max_var = 0.0f64;

    for_each_window_row(
        luma,
        w_usize,
        h_usize,
        half_w,
        Some((&mut global_min, &mut global_max)),
        |y, _src_row, col_sum, col_sq_sum, win_h_usize| {
            let win_h = win_h_usize as f64;
            let row_base = y * w_usize;
            let (Some(m_row), Some(s_row)) = (
                means.get_mut(row_base..row_base + w_usize),
                std_devs.get_mut(row_base..row_base + w_usize),
            ) else {
                return;
            };
            let init_end = (half_w + 1).min(w_usize);
            let mut win_sum = 0u64;
            let mut win_sq_sum = 0u64;
            for (&s, &sq) in col_sum.iter().zip(col_sq_sum.iter()).take(init_end) {
                win_sum += s;
                win_sq_sum += sq;
            }

            let win_w = 2 * half_w + 1;
            if w_usize > win_w {
                // Left border: x = 0..=half_w
                for x in 0..=half_w {
                    if x > 0 {
                        win_sum += col_sum.get(x + half_w).copied().unwrap_or(0);
                        win_sq_sum += col_sq_sum.get(x + half_w).copied().unwrap_or(0);
                    }
                    let inv_area = 1.0 / (((x + half_w + 1) as f64) * win_h);
                    let mean = sum_to_f64(win_sum) * inv_area;
                    let var = sum_to_f64(win_sq_sum) * inv_area - mean * mean;
                    let sd = if var > 0.0 {
                        if var > max_var {
                            max_var = var;
                        }
                        var.sqrt()
                    } else {
                        0.0
                    };
                    if let (Some(ms), Some(ss)) = (m_row.get_mut(x), s_row.get_mut(x)) {
                        *ms = mean;
                        *ss = sd;
                    }
                }

                // Interior: x = half_w + 1 .. w - half_w (constant window width, zero bounds checks)
                let interior_len = w_usize - win_w;
                let inv_area = 1.0 / ((win_w as f64) * win_h);
                if let (
                    Some(sub_s),
                    Some(add_s),
                    Some(sub_sq),
                    Some(add_sq),
                    Some(m_int),
                    Some(s_int),
                ) = (
                    col_sum.get(..interior_len),
                    col_sum.get(win_w..win_w + interior_len),
                    col_sq_sum.get(..interior_len),
                    col_sq_sum.get(win_w..win_w + interior_len),
                    m_row.get_mut(half_w + 1..w_usize - half_w),
                    s_row.get_mut(half_w + 1..w_usize - half_w),
                ) {
                    for ((((&ss, &as_), (&ssq, &asq)), ms), sd_slot) in sub_s
                        .iter()
                        .zip(add_s.iter())
                        .zip(sub_sq.iter().zip(add_sq.iter()))
                        .zip(m_int.iter_mut())
                        .zip(s_int.iter_mut())
                    {
                        win_sum = win_sum + as_ - ss;
                        win_sq_sum = win_sq_sum + asq - ssq;
                        let mean = sum_to_f64(win_sum) * inv_area;
                        let var = sum_to_f64(win_sq_sum) * inv_area - mean * mean;
                        *ms = mean;
                        *sd_slot = if var > 0.0 {
                            if var > max_var {
                                max_var = var;
                            }
                            var.sqrt()
                        } else {
                            0.0
                        };
                    }
                }

                // Right border: x = w - half_w .. w
                for x in (w_usize - half_w)..w_usize {
                    let sub_idx = x - half_w - 1;
                    win_sum -= col_sum.get(sub_idx).copied().unwrap_or(0);
                    win_sq_sum -= col_sq_sum.get(sub_idx).copied().unwrap_or(0);
                    let inv_area = 1.0 / (((w_usize - (x - half_w)) as f64) * win_h);
                    let mean = sum_to_f64(win_sum) * inv_area;
                    let var = sum_to_f64(win_sq_sum) * inv_area - mean * mean;
                    let sd = if var > 0.0 {
                        if var > max_var {
                            max_var = var;
                        }
                        var.sqrt()
                    } else {
                        0.0
                    };
                    if let (Some(ms), Some(ss)) = (m_row.get_mut(x), s_row.get_mut(x)) {
                        *ms = mean;
                        *ss = sd;
                    }
                }
            } else {
                for x in 0..w_usize {
                    if x > 0 {
                        if x + half_w < w_usize {
                            win_sum += col_sum.get(x + half_w).copied().unwrap_or(0);
                            win_sq_sum += col_sq_sum.get(x + half_w).copied().unwrap_or(0);
                        }
                        if x > half_w {
                            let sub_idx = x - half_w - 1;
                            win_sum -= col_sum.get(sub_idx).copied().unwrap_or(0);
                            win_sq_sum -= col_sq_sum.get(sub_idx).copied().unwrap_or(0);
                        }
                    }
                    let x1 = x.saturating_sub(half_w);
                    let x2 = (x + half_w).min(w_usize - 1);
                    let inv_area = 1.0 / (((x2 - x1 + 1) as f64) * win_h);
                    let mean = sum_to_f64(win_sum) * inv_area;
                    let var = sum_to_f64(win_sq_sum) * inv_area - mean * mean;
                    let sd = if var > 0.0 {
                        if var > max_var {
                            max_var = var;
                        }
                        var.sqrt()
                    } else {
                        0.0
                    };
                    if let (Some(ms), Some(ss)) = (m_row.get_mut(x), s_row.get_mut(x)) {
                        *ms = mean;
                        *ss = sd;
                    }
                }
            }
        },
    );

    let r_max = if max_var > 0.0 { max_var.sqrt() } else { 0.0 };
    let safe_r_max = if r_max == 0.0 { 1.0 } else { r_max };
    let m = f64::from(global_min);
    let k = f64::from(config.k);

    // Apply Wolf-Jolion formula:
    // T(x, y) = (1 - k) * mean + k * M + k * (std_dev / Rmax) * (mean - M)
    let mut thresholds = Vec::with_capacity(total);
    let mut normalized_std_dev = Vec::with_capacity(total);
    for (&mean, &std_dev) in means.iter().zip(std_devs.iter()) {
        let norm_std = std_dev / safe_r_max;
        normalized_std_dev.push(norm_std);
        thresholds.push((1.0 - k) * mean + k * m + k * norm_std * (mean - m));
    }

    Ok(WolfJolionStats {
        width,
        height,
        thresholds,
        normalized_std_dev,
        global_min,
        global_max,
        r_max,
    })
}

/// Sequential MSB-first bit packer writing 8 pixels per store into a [`BitImage`] row.
struct RowBitWriter<'a> {
    dst: &'a mut [u8],
    byte_idx: usize,
    acc: u8,
    mask: u8,
}

impl<'a> RowBitWriter<'a> {
    #[inline]
    fn new(dst: &'a mut [u8]) -> Self {
        Self { dst, byte_idx: 0, acc: 0, mask: 0x80 }
    }

    #[inline]
    fn push(&mut self, is_fg: bool) {
        if is_fg {
            self.acc |= self.mask;
        }
        self.mask >>= 1;
        if self.mask == 0 {
            if let Some(slot) = self.dst.get_mut(self.byte_idx) {
                *slot = self.acc;
            }
            self.byte_idx += 1;
            self.acc = 0;
            self.mask = 0x80;
        }
    }

    #[inline]
    fn finish(self) {
        if self.mask != 0x80
            && let Some(slot) = self.dst.get_mut(self.byte_idx)
        {
            *slot = self.acc;
        }
    }
}

/// Evaluates `luma <= T(x, y)` without calling `sqrt` whenever `k >= 0`:
/// since `0 <= std_dev / Rmax <= 1` and `mean >= M`, `T(x, y)` lies in `[t_min, mean]`,
/// so background pixels with `pixel * area > win_sum` are rejected in pure integer arithmetic.
#[inline]
#[expect(
    clippy::too_many_arguments,
    reason = "inlined per-pixel Wolf-Jolion threshold predicate avoiding struct packing in hot loop"
)]
fn wolf_pixel_is_fg(
    pixel: u8,
    win_sum: u64,
    win_sq_sum: u64,
    area_u64: u64,
    inv_area: f64,
    k: f64,
    one_minus_k: f64,
    m: f64,
    km: f64,
    r_max: f64,
) -> bool {
    if k >= 0.0 {
        if u64::from(pixel).saturating_mul(area_u64) > win_sum {
            return false;
        }
        let px = f64::from(pixel);
        let mean = sum_to_f64(win_sum) * inv_area;
        let t_min = one_minus_k * mean + km;
        if px <= t_min {
            return true;
        }
        let var = sum_to_f64(win_sq_sum) * inv_area - mean * mean;
        if var <= 0.0 {
            return false;
        }
        let lhs = (px - t_min) * r_max;
        let delta = k * (mean - m);
        lhs * lhs <= delta * delta * var
    } else {
        let px = f64::from(pixel);
        let mean = sum_to_f64(win_sum) * inv_area;
        let var = sum_to_f64(win_sq_sum) * inv_area - mean * mean;
        let sd = if var > 0.0 { var.sqrt() } else { 0.0 };
        let t = one_minus_k * mean + km + k * (sd / r_max) * (mean - m);
        px <= t
    }
}

/// Binarizes an 8-bit grayscale buffer into a [`BitImage`] using Wolf-Jolion adaptive thresholding.
///
/// Pixels with `luma <= T(x, y)` become foreground (`1` = black); pixels with
/// `luma > T(x, y)` become background (`0` = white). Degenerate uniform images
/// (`min == max`) map to all-black when `min < 128` and all-white otherwise.
///
/// # Errors
///
/// Returns [`WolfJolionError`] if `config` is invalid or `luma.len() != width * height`.
pub fn wolf_jolion_binarize(
    luma: &[u8],
    width: u32,
    height: u32,
    config: &WolfJolionConfig,
) -> Result<BitImage, WolfJolionError> {
    if config.window_size == 0 {
        return Err(WolfJolionError::InvalidWindowSize(config.window_size));
    }
    if !config.k.is_finite() {
        return Err(WolfJolionError::InvalidK);
    }

    let w_usize = width as usize;
    let h_usize = height as usize;
    let total =
        w_usize.checked_mul(h_usize).ok_or(BitmapError::DimensionsOverflow { width, height })?;
    if luma.len() != total {
        return Err(WolfJolionError::InvalidBufferLength { expected: total, actual: luma.len() });
    }
    if total == 0 {
        return Ok(BitImage::try_new(width, height)?);
    }

    let half_w = (config.window_size / 2) as usize;
    let win_w = 2 * half_w + 1;

    // Pass 1: find global min/max and maximum local variance (O(W) memory, integer interior).
    let mut global_min = u8::MAX;
    let mut global_max = 0u8;
    let mut max_var = 0.0f64;

    for_each_window_row(
        luma,
        w_usize,
        h_usize,
        half_w,
        Some((&mut global_min, &mut global_max)),
        |_y, _src_row, col_sum, col_sq_sum, win_h_usize| {
            let win_h = win_h_usize as f64;
            let init_end = (half_w + 1).min(w_usize);
            let mut win_sum = 0u64;
            let mut win_sq_sum = 0u64;
            for (&s, &sq) in col_sum.iter().zip(col_sq_sum.iter()).take(init_end) {
                win_sum += s;
                win_sq_sum += sq;
            }

            if w_usize > win_w {
                for x in 0..=half_w {
                    if x > 0 {
                        win_sum += col_sum.get(x + half_w).copied().unwrap_or(0);
                        win_sq_sum += col_sq_sum.get(x + half_w).copied().unwrap_or(0);
                    }
                    let inv_area = 1.0 / (((x + half_w + 1) as f64) * win_h);
                    let mean = sum_to_f64(win_sum) * inv_area;
                    let var = sum_to_f64(win_sq_sum) * inv_area - mean * mean;
                    if var > max_var {
                        max_var = var;
                    }
                }

                let interior_len = w_usize - win_w;
                let area_u64 = (win_w as u64).saturating_mul(win_h_usize as u64);
                let inv_area = 1.0 / ((win_w as f64) * win_h);
                if let (Some(sub_s), Some(add_s), Some(sub_sq), Some(add_sq)) = (
                    col_sum.get(..interior_len),
                    col_sum.get(win_w..win_w + interior_len),
                    col_sq_sum.get(..interior_len),
                    col_sq_sum.get(win_w..win_w + interior_len),
                ) {
                    if area_u64 <= 500_000 {
                        // Pure integer scaled variance: area * sq_sum - sum^2 <= area^2 * 65025 < i64::MAX.
                        let mut row_max_scaled = 0u64;
                        for ((&ss, &as_), (&ssq, &asq)) in
                            sub_s.iter().zip(add_s.iter()).zip(sub_sq.iter().zip(add_sq.iter()))
                        {
                            win_sum = win_sum + as_ - ss;
                            win_sq_sum = win_sq_sum + asq - ssq;
                            let scaled = area_u64 * win_sq_sum - win_sum * win_sum;
                            if scaled > row_max_scaled {
                                row_max_scaled = scaled;
                            }
                        }
                        let row_var = sum_to_f64(row_max_scaled) * (inv_area * inv_area);
                        if row_var > max_var {
                            max_var = row_var;
                        }
                    } else {
                        let mut row_max_var = max_var;
                        for ((&ss, &as_), (&ssq, &asq)) in
                            sub_s.iter().zip(add_s.iter()).zip(sub_sq.iter().zip(add_sq.iter()))
                        {
                            win_sum = win_sum + as_ - ss;
                            win_sq_sum = win_sq_sum + asq - ssq;
                            let mean = sum_to_f64(win_sum) * inv_area;
                            let var = sum_to_f64(win_sq_sum) * inv_area - mean * mean;
                            if var > row_max_var {
                                row_max_var = var;
                            }
                        }
                        max_var = row_max_var;
                    }
                }

                for x in (w_usize - half_w)..w_usize {
                    let sub_idx = x - half_w - 1;
                    win_sum -= col_sum.get(sub_idx).copied().unwrap_or(0);
                    win_sq_sum -= col_sq_sum.get(sub_idx).copied().unwrap_or(0);
                    let inv_area = 1.0 / (((w_usize - (x - half_w)) as f64) * win_h);
                    let mean = sum_to_f64(win_sum) * inv_area;
                    let var = sum_to_f64(win_sq_sum) * inv_area - mean * mean;
                    if var > max_var {
                        max_var = var;
                    }
                }
            } else {
                for x in 0..w_usize {
                    if x > 0 {
                        if x + half_w < w_usize {
                            win_sum += col_sum.get(x + half_w).copied().unwrap_or(0);
                            win_sq_sum += col_sq_sum.get(x + half_w).copied().unwrap_or(0);
                        }
                        if x > half_w {
                            let sub_idx = x - half_w - 1;
                            win_sum -= col_sum.get(sub_idx).copied().unwrap_or(0);
                            win_sq_sum -= col_sq_sum.get(sub_idx).copied().unwrap_or(0);
                        }
                    }
                    let x1 = x.saturating_sub(half_w);
                    let x2 = (x + half_w).min(w_usize - 1);
                    let inv_area = 1.0 / (((x2 - x1 + 1) as f64) * win_h);
                    let mean = sum_to_f64(win_sum) * inv_area;
                    let var = sum_to_f64(win_sq_sum) * inv_area - mean * mean;
                    if var > max_var {
                        max_var = var;
                    }
                }
            }
        },
    );

    if global_min == global_max {
        return if global_min < 128 {
            Ok(BitImage::new_filled(width, height)?)
        } else {
            Ok(BitImage::try_new(width, height)?)
        };
    }

    let safe_r_max = if max_var > 0.0 { max_var.sqrt() } else { 1.0 };
    let m = f64::from(global_min);
    let k = f64::from(config.k);
    let one_minus_k = 1.0 - k;
    let km = k * m;

    // Pass 2: stream thresholds directly into packed output bits with O(W) working memory.
    let mut out = BitImage::try_new(width, height)?;
    for_each_window_row(
        luma,
        w_usize,
        h_usize,
        half_w,
        None,
        |y, src_row, col_sum, col_sq_sum, win_h_usize| {
            let win_h = win_h_usize as f64;
            let Some(dst_row) = out.row_mut(y as u32) else {
                return;
            };
            let mut writer = RowBitWriter::new(dst_row);
            let init_end = (half_w + 1).min(w_usize);
            let mut win_sum = 0u64;
            let mut win_sq_sum = 0u64;
            for (&s, &sq) in col_sum.iter().zip(col_sq_sum.iter()).take(init_end) {
                win_sum += s;
                win_sq_sum += sq;
            }

            if w_usize > win_w {
                for x in 0..=half_w {
                    if x > 0 {
                        win_sum += col_sum.get(x + half_w).copied().unwrap_or(0);
                        win_sq_sum += col_sq_sum.get(x + half_w).copied().unwrap_or(0);
                    }
                    let area_u64 = ((x + half_w + 1) as u64).saturating_mul(win_h_usize as u64);
                    let inv_area = 1.0 / (((x + half_w + 1) as f64) * win_h);
                    let px = src_row.get(x).copied().unwrap_or(0);
                    writer.push(wolf_pixel_is_fg(
                        px,
                        win_sum,
                        win_sq_sum,
                        area_u64,
                        inv_area,
                        k,
                        one_minus_k,
                        m,
                        km,
                        safe_r_max,
                    ));
                }

                let interior_len = w_usize - win_w;
                let area_u64 = (win_w as u64).saturating_mul(win_h_usize as u64);
                let inv_area = 1.0 / ((win_w as f64) * win_h);
                if let (Some(sub_s), Some(add_s), Some(sub_sq), Some(add_sq), Some(src_int)) = (
                    col_sum.get(..interior_len),
                    col_sum.get(win_w..win_w + interior_len),
                    col_sq_sum.get(..interior_len),
                    col_sq_sum.get(win_w..win_w + interior_len),
                    src_row.get(half_w + 1..w_usize - half_w),
                ) {
                    for (((&ss, &as_), (&ssq, &asq)), &px) in sub_s
                        .iter()
                        .zip(add_s.iter())
                        .zip(sub_sq.iter().zip(add_sq.iter()))
                        .zip(src_int.iter())
                    {
                        win_sum = win_sum + as_ - ss;
                        win_sq_sum = win_sq_sum + asq - ssq;
                        writer.push(wolf_pixel_is_fg(
                            px,
                            win_sum,
                            win_sq_sum,
                            area_u64,
                            inv_area,
                            k,
                            one_minus_k,
                            m,
                            km,
                            safe_r_max,
                        ));
                    }
                }

                for x in (w_usize - half_w)..w_usize {
                    let sub_idx = x - half_w - 1;
                    win_sum -= col_sum.get(sub_idx).copied().unwrap_or(0);
                    win_sq_sum -= col_sq_sum.get(sub_idx).copied().unwrap_or(0);
                    let area_u64 =
                        ((w_usize - (x - half_w)) as u64).saturating_mul(win_h_usize as u64);
                    let inv_area = 1.0 / (((w_usize - (x - half_w)) as f64) * win_h);
                    let px = src_row.get(x).copied().unwrap_or(0);
                    writer.push(wolf_pixel_is_fg(
                        px,
                        win_sum,
                        win_sq_sum,
                        area_u64,
                        inv_area,
                        k,
                        one_minus_k,
                        m,
                        km,
                        safe_r_max,
                    ));
                }
            } else {
                for (x, &px) in src_row.iter().enumerate() {
                    if x > 0 {
                        if x + half_w < w_usize {
                            win_sum += col_sum.get(x + half_w).copied().unwrap_or(0);
                            win_sq_sum += col_sq_sum.get(x + half_w).copied().unwrap_or(0);
                        }
                        if x > half_w {
                            let sub_idx = x - half_w - 1;
                            win_sum -= col_sum.get(sub_idx).copied().unwrap_or(0);
                            win_sq_sum -= col_sq_sum.get(sub_idx).copied().unwrap_or(0);
                        }
                    }
                    let x1 = x.saturating_sub(half_w);
                    let x2 = (x + half_w).min(w_usize - 1);
                    let area_u64 = ((x2 - x1 + 1) as u64).saturating_mul(win_h_usize as u64);
                    let inv_area = 1.0 / (((x2 - x1 + 1) as f64) * win_h);
                    writer.push(wolf_pixel_is_fg(
                        px,
                        win_sum,
                        win_sq_sum,
                        area_u64,
                        inv_area,
                        k,
                        one_minus_k,
                        m,
                        km,
                        safe_r_max,
                    ));
                }
            }
            writer.finish();
        },
    );
    Ok(out)
}

/// Returns `true` if every byte in `luma` is either `0x00` or `0xFF`.
fn is_strictly_0_or_255(luma: &[u8]) -> bool {
    let (blocks, tail) = luma.as_chunks::<64>();
    for block in blocks {
        let mut acc = 0u64;
        let (words, _) = block.as_chunks::<8>();
        for word in words {
            let w = u64::from_ne_bytes(*word);
            acc |= (w ^ (w >> 1)) & 0x7F7F_7F7F_7F7F_7F7F;
        }
        if acc != 0 {
            return false;
        }
    }
    let (words, rem) = tail.as_chunks::<8>();
    let mut acc = 0u64;
    for word in words {
        let w = u64::from_ne_bytes(*word);
        acc |= (w ^ (w >> 1)) & 0x7F7F_7F7F_7F7F_7F7F;
    }
    acc == 0 && rem.iter().all(|&px| px == 0 || px == 255)
}

/// Checks whether `luma` is already strictly bi-level (at most 2 distinct gray values)
/// and converts it losslessly into a [`BitImage`] when so.
///
/// Returns `Ok(None)` if 3 or more distinct luminance values are present (indicating
/// continuous-tone grayscale or anti-aliased input that requires binarization).
///
/// # Errors
///
/// Returns [`WolfJolionError`] if `luma.len() != width * height` or dimensions overflow.
pub fn try_convert_already_binary_luma(
    luma: &[u8],
    width: u32,
    height: u32,
) -> Result<Option<BitImage>, WolfJolionError> {
    let w_usize = width as usize;
    let h_usize = height as usize;
    let total =
        w_usize.checked_mul(h_usize).ok_or(BitmapError::DimensionsOverflow { width, height })?;
    if luma.len() != total {
        return Err(WolfJolionError::InvalidBufferLength { expected: total, actual: luma.len() });
    }
    if total == 0 {
        return Ok(Some(BitImage::try_new(width, height)?));
    }

    // Fast path for standard {0x00, 0xFF} binary images (including uniform 0x00 / 0xFF).
    if is_strictly_0_or_255(luma) {
        let mut out = BitImage::try_new(width, height)?;
        for (y, src_row) in luma.chunks_exact(w_usize).enumerate() {
            if let Some(dst_row) = out.row_mut(y as u32) {
                let (src_chunks, src_rem) = src_row.as_chunks::<8>();
                for (dst_byte, chunk) in dst_row.iter_mut().zip(src_chunks.iter()) {
                    let w = u64::from_le_bytes(*chunk);
                    let bits = (!w) & 0x0101_0101_0101_0101u64;
                    *dst_byte = (bits.wrapping_mul(0x8040_2010_0804_0201u64) >> 56) as u8;
                }
                if !src_rem.is_empty()
                    && let Some(dst_byte) = dst_row.get_mut(src_chunks.len())
                {
                    let mut acc = 0u8;
                    for (bit_idx, &px) in src_rem.iter().enumerate() {
                        if px == 0 {
                            acc |= 0x80u8 >> bit_idx;
                        }
                    }
                    *dst_byte = acc;
                }
            }
        }
        return Ok(Some(out));
    }

    let mut first: Option<u8> = None;
    let mut second: Option<u8> = None;
    for &px in luma {
        match (first, second) {
            (None, _) => first = Some(px),
            (Some(a), _) if px == a => {}
            (Some(_), None) => second = Some(px),
            (Some(_), Some(b)) if px == b => {}
            _ => return Ok(None),
        }
    }

    match (first, second) {
        (None, _) => Ok(Some(BitImage::try_new(width, height)?)),
        (Some(v), None) => {
            if v < 128 {
                Ok(Some(BitImage::new_filled(width, height)?))
            } else {
                Ok(Some(BitImage::try_new(width, height)?))
            }
        }
        (Some(a), Some(b)) => {
            let dark = a.min(b);
            let mut out = BitImage::try_new(width, height)?;
            for (y, src_row) in luma.chunks_exact(w_usize).enumerate() {
                if let Some(dst_row) = out.row_mut(y as u32) {
                    let (src_chunks, src_rem) = src_row.as_chunks::<8>();
                    for (dst_byte, &[p0, p1, p2, p3, p4, p5, p6, p7]) in
                        dst_row.iter_mut().zip(src_chunks.iter())
                    {
                        *dst_byte = (u8::from(p0 == dark) << 7)
                            | (u8::from(p1 == dark) << 6)
                            | (u8::from(p2 == dark) << 5)
                            | (u8::from(p3 == dark) << 4)
                            | (u8::from(p4 == dark) << 3)
                            | (u8::from(p5 == dark) << 2)
                            | (u8::from(p6 == dark) << 1)
                            | u8::from(p7 == dark);
                    }
                    if !src_rem.is_empty()
                        && let Some(dst_byte) = dst_row.get_mut(src_chunks.len())
                    {
                        let mut acc = 0u8;
                        for (bit_idx, &px) in src_rem.iter().enumerate() {
                            if px == dark {
                                acc |= 0x80u8 >> bit_idx;
                            }
                        }
                        *dst_byte = acc;
                    }
                }
            }
            Ok(Some(out))
        }
    }
}

/// Binarizes an 8-bit grayscale buffer with a fixed global threshold.
///
/// Pixels with `luma < threshold` become foreground (`1` = black); pixels with
/// `luma >= threshold` become background (`0` = white).
///
/// # Errors
///
/// Returns [`WolfJolionError`] if `luma.len() != width * height` or dimensions overflow.
pub fn fixed_threshold_binarize(
    luma: &[u8],
    width: u32,
    height: u32,
    threshold: u8,
) -> Result<BitImage, WolfJolionError> {
    let w_usize = width as usize;
    let h_usize = height as usize;
    let total =
        w_usize.checked_mul(h_usize).ok_or(BitmapError::DimensionsOverflow { width, height })?;
    if luma.len() != total {
        return Err(WolfJolionError::InvalidBufferLength { expected: total, actual: luma.len() });
    }
    let mut out = BitImage::try_new(width, height)?;
    if total == 0 {
        return Ok(out);
    }
    for (y, src_row) in luma.chunks_exact(w_usize).enumerate() {
        if let Some(dst_row) = out.row_mut(y as u32) {
            let (src_chunks, src_rem) = src_row.as_chunks::<8>();
            for (dst_byte, &[p0, p1, p2, p3, p4, p5, p6, p7]) in
                dst_row.iter_mut().zip(src_chunks.iter())
            {
                *dst_byte = (u8::from(p0 < threshold) << 7)
                    | (u8::from(p1 < threshold) << 6)
                    | (u8::from(p2 < threshold) << 5)
                    | (u8::from(p3 < threshold) << 4)
                    | (u8::from(p4 < threshold) << 3)
                    | (u8::from(p5 < threshold) << 2)
                    | (u8::from(p6 < threshold) << 1)
                    | u8::from(p7 < threshold);
            }
            if !src_rem.is_empty()
                && let Some(dst_byte) = dst_row.get_mut(src_chunks.len())
            {
                let mut acc = 0u8;
                for (bit_idx, &px) in src_rem.iter().enumerate() {
                    if px < threshold {
                        acc |= 0x80u8 >> bit_idx;
                    }
                }
                *dst_byte = acc;
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{
        WolfJolionConfig, WolfJolionError, fixed_threshold_binarize,
        try_convert_already_binary_luma, wolf_jolion_binarize,
    };

    #[test]
    fn parse_arg_and_from_str_variants() -> Result<(), WolfJolionError> {
        assert_eq!(WolfJolionConfig::parse_arg("default")?, WolfJolionConfig::default());
        assert_eq!(WolfJolionConfig::parse_arg("DEFAULT")?, WolfJolionConfig::default());
        assert_eq!(
            "21, 0.35".parse::<WolfJolionConfig>()?,
            WolfJolionConfig { window_size: 21, k: 0.35 }
        );
        assert!(WolfJolionConfig::parse_arg("0,0.5").is_err());
        assert!(WolfJolionConfig::parse_arg("15,nan").is_err());
        assert!(WolfJolionConfig::parse_arg("15").is_err());
        assert!(WolfJolionConfig::parse_arg("15,0.5,1").is_err());
        Ok(())
    }

    #[test]
    fn uniform_images_preserve_polarity() -> Result<(), WolfJolionError> {
        let white = vec![255u8; 32 * 24];
        let bw_white = wolf_jolion_binarize(&white, 32, 24, &WolfJolionConfig::default())?;
        assert!(bw_white.is_all_zero());

        let black = vec![0u8; 32 * 24];
        let bw_black = wolf_jolion_binarize(&black, 32, 24, &WolfJolionConfig::default())?;
        assert_eq!(bw_black.count_ones(), 32 * 24);
        Ok(())
    }

    #[test]
    fn detects_binary_vs_grayscale_and_binarizes_uneven_illumination() -> Result<(), WolfJolionError>
    {
        // Strictly 2-color input is detected and mapped losslessly without thresholding.
        let mut bi = vec![255u8; 16 * 12];
        if let Some(p) = bi.get_mut(3 * 16 + 5) {
            *p = 0;
        }
        let detected = try_convert_already_binary_luma(&bi, 16, 12)?;
        assert!(detected.is_some());
        if let Some(img) = detected {
            assert_eq!(img.count_ones(), 1);
            assert_eq!(img.pixel(5, 3), 1);
        }

        // Synthetic uneven-illumination page: background ramps from 110 (left) to 240 (right)
        // with dark text strokes 70 gray levels below the local background.
        let w = 64u32;
        let h = 32u32;
        let mut gray = vec![0u8; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let bg = 110u32 + (x * 130) / (w - 1);
                let is_stroke = (x == 10 || x == 52) && (6..26).contains(&y);
                let val = if is_stroke { bg.saturating_sub(70) } else { bg };
                if let Some(slot) = gray.get_mut((y * w + x) as usize) {
                    *slot = val as u8;
                }
            }
        }

        assert!(try_convert_already_binary_luma(&gray, w, h)?.is_none());

        let binarized = wolf_jolion_binarize(&gray, w, h, &WolfJolionConfig::new(15, 0.5)?)?;
        // Both the stroke in the shadowed left half (bg=130, stroke=60) and the stroke in the
        // bright right half (bg=217, stroke=147) must be detected as foreground (1), while
        // plain background stays 0!
        for y in 8..24 {
            assert_eq!(binarized.pixel(10, y), 1, "left stroke missed at y={y}");
            assert_eq!(binarized.pixel(52, y), 1, "right stroke missed at y={y}");
            assert_eq!(binarized.pixel(30, y), 0, "mid background false black at y={y}");
        }

        let fixed = fixed_threshold_binarize(&gray, w, h, 128)?;
        assert_eq!(fixed.pixel(10, 12), 1);
        assert_eq!(fixed.pixel(52, 12), 0); // Global 128 misses right stroke (147 > 128)
        Ok(())
    }

    #[test]
    fn binarize_matches_stats_thresholds_across_widths_and_k() -> Result<(), WolfJolionError> {
        use super::compute_wolf_jolion_stats;

        let mut seed = 0x1357_9BDF_2468_ACE0u64;
        for (w, h) in [(5u32, 4u32), (15, 11), (37, 23), (64, 31)] {
            let mut luma = Vec::with_capacity((w * h) as usize);
            for _ in 0..(w * h) {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                luma.push(((seed >> 8) as u8).clamp(20, 240));
            }
            for (win, k) in [(5u32, 0.5f32), (15, 0.35), (15, 0.0), (7, -0.2)] {
                let cfg = WolfJolionConfig::new(win, k)?;
                let fast = wolf_jolion_binarize(&luma, w, h, &cfg)?;
                let stats = compute_wolf_jolion_stats(&luma, w, h, &cfg)?;
                for y in 0..h {
                    for x in 0..w {
                        let idx = (y * w + x) as usize;
                        let px = luma.get(idx).copied().unwrap_or(0);
                        let thr = stats.thresholds.get(idx).copied().unwrap_or(0.0);
                        // Skip exact floating-point tie within 1e-10 where algebraic forms may round oppositely.
                        if (f64::from(px) - thr).abs() > 1e-10 {
                            let expected = u8::from(f64::from(px) <= thr);
                            assert_eq!(
                                fast.pixel(x, y),
                                expected,
                                "mismatch at ({x},{y}) for {w}x{h} win={win} k={k}"
                            );
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
