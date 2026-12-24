//! ITU-T T.88 Clause 6.4 & 7.4.3 Immediate Text Region segment encoder (Type 6).
//!
//! Uses arithmetic coding (`SBHUFF = 0`, `TRANSPOSED = 0`, `SBDEFPIXEL = 0`,
//! `SBCOMBOP = OR`) with configurable `SBSTRIPS` (`1, 2, 4, 8`) and `REFCORNER`
//! (`TOPLEFT` or `BOTTOMLEFT`). Supports exact symbol placement (`R_I = 0`) and
//! inline symbol refinement (`SBREFINE = 1`, `R_I = 1`, Clause 6.4.11).

use std::{error::Error, fmt};

use crate::{
    arith_int::{ArithIntEncoder, IaIdEncoder},
    bitmap::{BitImage, BitmapError, BlitOp},
    mq::{ContextState, MqEncoder},
    refinement::{RefinementParams, RefinementTemplate, encode_refinement_bitmap_into},
    segment::{CombinationOperator, RegionSegmentInfo},
};

/// Errors returned when validating inputs to [`encode_text_region_segment`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextRegionError {
    /// `TextRegionParams::comb_op` is not [`CombinationOperator::Or`].
    UnsupportedCombOp {
        /// The unsupported operator supplied by the caller.
        comb_op: CombinationOperator,
    },
    /// A [`SymbolInstance::symbol_id`] is outside `0..dict.len()`.
    SymbolIdOutOfRange {
        /// The out-of-range symbol ID.
        symbol_id: u32,
        /// Number of symbols available in the dictionary slice.
        dict_len: usize,
    },
}

impl fmt::Display for TextRegionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedCombOp { comb_op } => write!(
                f,
                "unsupported text region combination operator {comb_op:?}: only CombinationOperator::Or is supported"
            ),
            Self::SymbolIdOutOfRange { symbol_id, dict_len } => write!(
                f,
                "symbol_id {symbol_id} is out of range for dictionary of length {dict_len}"
            ),
        }
    }
}

impl Error for TextRegionError {}

/// Reference corner used to position each symbol instance (`REFCORNER`, Table 17).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ReferenceCorner {
    /// Bottom-left corner `(x, y + h - 1)` (`0`).
    BottomLeft = 0,
    /// Top-left corner `(x, y)` (`1`).
    #[default]
    TopLeft = 1,
}

/// Log2 strip size (`LOGSBSTRIPS`, yielding `SBSTRIPS = 1 << log_strips`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum StripSize {
    /// `SBSTRIPS = 1` (`LOGSBSTRIPS = 0`, omits `IAIT`).
    #[default]
    One = 0,
    /// `SBSTRIPS = 2` (`LOGSBSTRIPS = 1`).
    Two = 1,
    /// `SBSTRIPS = 4` (`LOGSBSTRIPS = 2`).
    Four = 2,
    /// `SBSTRIPS = 8` (`LOGSBSTRIPS = 3`).
    Eight = 3,
}

impl StripSize {
    /// Returns the strip height `SBSTRIPS` (`1, 2, 4, or 8`).
    #[inline]
    #[must_use]
    pub const fn pixels(self) -> i32 {
        1 << (self as u8)
    }
}

/// Optional inline refinement payload for a single symbol instance (Clause 6.4.11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolRefinement {
    /// Exact target bitmap (`W_r = W_o + rdw`, `H_r = H_o + rdh`).
    pub target: BitImage,
    /// Horizontal alignment residual `RDX` (see [`inline_ref_offset`]).
    pub rdx: i32,
    /// Vertical alignment residual `RDY` (see [`inline_ref_offset`]).
    pub rdy: i32,
}

/// A single symbol placement inside a Text Region segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolInstance {
    /// Index into the referred-to symbol dictionary's exported symbol list.
    pub symbol_id: u32,
    /// Target top-left X coordinate relative to the text region origin.
    pub x: i32,
    /// Target top-left Y coordinate relative to the text region origin.
    pub y: i32,
    /// `None` for an exact prototype match (`R_I = 0`), or `Some` for inline refinement (`R_I = 1`).
    pub refinement: Option<SymbolRefinement>,
}

impl SymbolInstance {
    /// Creates an exact-match symbol placement (`R_I = 0`) at top-left `(x, y)`.
    #[must_use]
    pub const fn exact(symbol_id: u32, x: i32, y: i32) -> Self {
        Self { symbol_id, x, y, refinement: None }
    }

    /// Creates a refined symbol placement (`R_I = 1`) at top-left `(x, y)`.
    #[must_use]
    pub const fn refined(
        symbol_id: u32,
        x: i32,
        y: i32,
        target: BitImage,
        rdx: i32,
        rdy: i32,
    ) -> Self {
        Self { symbol_id, x, y, refinement: Some(SymbolRefinement { target, rdx, rdy }) }
    }

    /// Returns the rendered bitmap width for this instance.
    #[inline]
    #[must_use]
    pub fn rendered_width(&self, dict: &[BitImage]) -> u32 {
        match &self.refinement {
            Some(r) => r.target.width(),
            None => dict.get(self.symbol_id as usize).map_or(0, BitImage::width),
        }
    }

    /// Returns the rendered bitmap height for this instance.
    #[inline]
    #[must_use]
    pub fn rendered_height(&self, dict: &[BitImage]) -> u32 {
        match &self.refinement {
            Some(r) => r.target.height(),
            None => dict.get(self.symbol_id as usize).map_or(0, BitImage::height),
        }
    }
}

/// Parameters for encoding a Text Region segment (Type 6, Clause 7.4.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextRegionParams {
    /// Whether `SBREFINE = 1` (must be `true` if any instance carries a [`SymbolRefinement`]).
    pub refine: bool,
    /// Strip height (`SBSTRIPS`).
    pub strip_size: StripSize,
    /// Symbol placement reference corner (`TOPLEFT` or `BOTTOMLEFT`).
    pub ref_corner: ReferenceCorner,
    /// Signed 5-bit `SBDSOFFSET` (`-16..=+15`).
    pub ds_offset: i8,
    /// Internal symbol combination operator (`SBCOMBOP`).
    ///
    /// [`encode_text_region_segment`] accepts only [`CombinationOperator::Or`] so encoding
    /// stays strictly identical to [`simulate_text_region`].
    pub comb_op: CombinationOperator,
    /// Inline refinement template (`SBRTEMPLATE`, used when `refine == true`).
    pub ref_template: RefinementTemplate,
    /// Inline refinement adaptive template pixels (`SBRAT`, used when `refine && Template0`).
    pub ref_at_pixels: [(i8, i8); 2],
}

impl Default for TextRegionParams {
    fn default() -> Self {
        Self {
            refine: false,
            strip_size: StripSize::Four,
            ref_corner: ReferenceCorner::TopLeft,
            ds_offset: 0,
            comb_op: CombinationOperator::Or,
            ref_template: RefinementTemplate::Template0,
            ref_at_pixels: RefinementTemplate::default_at_pixels(),
        }
    }
}

/// Computes ITU-T T.88 Clause 6.4.11 inline refinement offset:
/// `GRREFERENCEDX = floor(rdw / 2) + rdx`, `GRREFERENCEDY = floor(rdh / 2) + rdy`.
///
/// Uses mathematical floor division toward negative infinity (`div_euclid(2)`),
/// NOT truncating Rust division (`/`), so odd negative deltas such as `-1` yield `-1`.
#[inline]
#[must_use]
pub const fn inline_ref_offset(delta_dim: i32, rd_offset: i32) -> i32 {
    delta_dim.div_euclid(2) + rd_offset
}

/// Computes the exact `RDX` (or `RDY`) to emit in `IARDX` (or `IARDY`) to achieve a desired
/// `GRREFERENCEDX` (or `GRREFERENCEDY`) given `delta_dim = target_dim - proto_dim`.
#[inline]
#[must_use]
pub const fn rd_offset_for_ref_shift(delta_dim: i32, desired_ref_shift: i32) -> i32 {
    desired_ref_shift - delta_dim.div_euclid(2)
}

fn validate_text_region_inputs(
    dict: &[BitImage],
    instances: &[SymbolInstance],
    params: &TextRegionParams,
) -> Result<(), TextRegionError> {
    if params.comb_op != CombinationOperator::Or {
        return Err(TextRegionError::UnsupportedCombOp { comb_op: params.comb_op });
    }
    let dict_len = dict.len();
    for inst in instances {
        if inst.symbol_id as usize >= dict_len {
            return Err(TextRegionError::SymbolIdOutOfRange {
                symbol_id: inst.symbol_id,
                dict_len,
            });
        }
    }
    Ok(())
}

/// Encodes a complete Text Region segment payload (Type 6, Clause 7.4.3).
///
/// Sorts instances into strip order `(strip_index, s, t)` automatically without
/// mutating the caller's slice. All integer coders, `IAID`, and inline refinement
/// pixels share one continuous [`MqEncoder`] stream and preserve their contexts
/// across all instances in the segment.
///
/// # Errors
///
/// Returns [`TextRegionError::UnsupportedCombOp`] if `params.comb_op` is not
/// [`CombinationOperator::Or`], or [`TextRegionError::SymbolIdOutOfRange`] if any
/// instance references a `symbol_id >= dict.len()`.
pub fn encode_text_region_segment(
    region_info: &RegionSegmentInfo,
    dict: &[BitImage],
    instances: &[SymbolInstance],
    params: &TextRegionParams,
) -> Result<Vec<u8>, TextRegionError> {
    validate_text_region_inputs(dict, instances, params)?;
    let order = sort_instance_order(dict, instances, params.strip_size, params.ref_corner);
    Ok(encode_text_region_ordered(region_info, dict, instances, &order, params))
}

/// Encodes a Text Region segment after computing the optimal `SBDSOFFSET` from a single sort pass,
/// returning `(payload, ds_offset)`.
pub(crate) fn encode_text_region_with_optimal_ds(
    region_info: &RegionSegmentInfo,
    dict: &[BitImage],
    instances: &[SymbolInstance],
    params: &TextRegionParams,
) -> Result<(Vec<u8>, i8), TextRegionError> {
    validate_text_region_inputs(dict, instances, params)?;
    let order = sort_instance_order(dict, instances, params.strip_size, params.ref_corner);
    let ds_offset = ds_offset_from_order(dict, instances, &order);
    let resolved = TextRegionParams { ds_offset, ..*params };
    Ok((encode_text_region_ordered(region_info, dict, instances, &order, &resolved), ds_offset))
}

fn sort_instance_order(
    dict: &[BitImage],
    instances: &[SymbolInstance],
    strip_size: StripSize,
    ref_corner: ReferenceCorner,
) -> Vec<(i32, i32, i32, usize)> {
    let strip_h = strip_size.pixels();
    let mut order: Vec<(i32, i32, i32, usize)> = Vec::with_capacity(instances.len());
    for (idx, inst) in instances.iter().enumerate() {
        let h = inst.rendered_height(dict) as i32;
        let t = match ref_corner {
            ReferenceCorner::TopLeft => inst.y,
            ReferenceCorner::BottomLeft => inst.y + h - 1,
        };
        let strip_idx = t.div_euclid(strip_h);
        order.push((strip_idx, inst.x, t, idx));
    }
    order.sort_unstable();
    order
}

fn ds_offset_from_order(
    dict: &[BitImage],
    instances: &[SymbolInstance],
    order: &[(i32, i32, i32, usize)],
) -> i8 {
    if order.len() < 2 {
        return 0;
    }
    // Histogram over the 32 legal 5-bit signed SBDSOFFSET values [-16..=+15].
    let mut counts = [0u32; 32];
    let mut prev_strip = i32::MIN;
    let mut cur_s = 0i32;
    for &(strip_idx, inst_s, _, orig_idx) in order {
        let w = instances.get(orig_idx).map_or(0, |inst| inst.rendered_width(dict) as i32);
        if strip_idx == prev_strip {
            let delta = inst_s - cur_s;
            if (-16..=15).contains(&delta)
                && let Some(slot) = counts.get_mut((delta + 16) as usize)
            {
                *slot += 1;
            }
        }
        prev_strip = strip_idx;
        cur_s = inst_s + w - 1;
    }

    let mut best_offset = 0i8;
    let mut best_count = 0u32;
    for (idx, &cnt) in counts.iter().enumerate() {
        let offset = (idx as i32 - 16) as i8;
        if cnt > best_count
            || (cnt == best_count && offset.unsigned_abs() < best_offset.unsigned_abs())
        {
            best_count = cnt;
            best_offset = offset;
        }
    }
    best_offset
}

fn encode_text_region_ordered(
    region_info: &RegionSegmentInfo,
    dict: &[BitImage],
    instances: &[SymbolInstance],
    order: &[(i32, i32, i32, usize)],
    params: &TextRegionParams,
) -> Vec<u8> {
    let any_refined = instances.iter().any(|inst| inst.refinement.is_some());
    let sb_refine = params.refine || any_refined;
    let strip_h = params.strip_size.pixels();
    let ds_offset = i32::from(params.ds_offset.clamp(-16, 15));

    let mut payload = Vec::with_capacity(32 + instances.len() * 4);
    region_info.write_to(&mut payload);

    // 7.4.3.1.1 Text region segment flags (2 bytes BE).
    let ds_bits = ((ds_offset as i8).cast_unsigned() & 0x1F) as u16;
    let sb_flags: u16 = (u16::from(sb_refine) << 1)
        | (u16::from(params.strip_size as u8) << 2)
        | (u16::from(params.ref_corner as u8) << 4)
        // bit 6: TRANSPOSED = 0
        // bits 7..=8: SBCOMBOP = 0 (OR, validated by validate_text_region_inputs)
        // bit 9: SBDEFPIXEL = 0
        | (ds_bits << 10)
        | (u16::from(params.ref_template as u8) << 15);
    payload.extend_from_slice(&sb_flags.to_be_bytes());

    // 7.4.3.1.3 Text region segment refinement AT flags (present iff SBREFINE=1 && SBRTEMPLATE=0).
    if sb_refine {
        params.ref_template.write_at_bytes(params.ref_at_pixels, &mut payload);
    }

    // 7.4.3.1.4 SBNUMINSTANCES (4 bytes BE).
    payload.extend_from_slice(&(instances.len() as u32).to_be_bytes());

    let mut mq = MqEncoder::with_prefix(payload);
    let mut iadt = ArithIntEncoder::new();
    let mut iafs = ArithIntEncoder::new();
    let mut iads = ArithIntEncoder::new();
    let mut iait = ArithIntEncoder::new();
    let mut iaid = IaIdEncoder::for_symbol_count(dict.len() as u32);
    let mut iari = ArithIntEncoder::new();
    let mut iardw = ArithIntEncoder::new();
    let mut iardh = ArithIntEncoder::new();
    let mut iardx = ArithIntEncoder::new();
    let mut iardy = ArithIntEncoder::new();
    let mut gr_contexts = if sb_refine {
        vec![ContextState::new(); params.ref_template.context_count()]
    } else {
        Vec::new()
    };

    // Clause 6.4.5 step 2: initial STRIPT (negated by decoder; 0 keeps STRIPT = 0).
    iadt.encode(&mut mq, 0);

    let mut current_strip_idx = 0i32;
    let mut first_s = 0i32;
    let mut cursor = 0usize;

    while let Some(&(strip_idx, _, _, _)) = order.get(cursor) {
        let dt = strip_idx - current_strip_idx;
        iadt.encode(&mut mq, dt);
        current_strip_idx = strip_idx;
        let strip_t = strip_idx * strip_h;

        let mut is_first_in_strip = true;
        let mut cur_s = 0i32;

        while let Some(&(si, inst_s, inst_t, orig_idx)) = order.get(cursor) {
            if si != strip_idx {
                break;
            }
            let Some(inst) = instances.get(orig_idx) else {
                cursor += 1;
                continue;
            };

            if is_first_in_strip {
                let dfs = inst_s - first_s;
                iafs.encode(&mut mq, dfs);
                first_s += dfs;
                cur_s = first_s;
                is_first_in_strip = false;
            } else {
                let ids = inst_s - cur_s - ds_offset;
                iads.encode(&mut mq, ids);
                cur_s = cur_s + ids + ds_offset;
            }

            if strip_h > 1 {
                iait.encode(&mut mq, inst_t - strip_t);
            }

            iaid.encode(&mut mq, inst.symbol_id);

            let rendered_w: i32 = if sb_refine {
                match &inst.refinement {
                    None => {
                        iari.encode(&mut mq, 0);
                        dict.get(inst.symbol_id as usize).map_or(0, BitImage::width) as i32
                    }
                    Some(ref_info) => {
                        iari.encode(&mut mq, 1);
                        let empty_fallback;
                        let proto = match dict.get(inst.symbol_id as usize) {
                            Some(p) => p,
                            None => {
                                empty_fallback = BitImage::from_packed_bytes(0, 0, Vec::new()).ok();
                                match empty_fallback.as_ref() {
                                    Some(e) => e,
                                    None => {
                                        cursor += 1;
                                        continue;
                                    }
                                }
                            }
                        };
                        let rdw = (ref_info.target.width() as i32) - (proto.width() as i32);
                        let rdh = (ref_info.target.height() as i32) - (proto.height() as i32);
                        iardw.encode(&mut mq, rdw);
                        iardh.encode(&mut mq, rdh);
                        iardx.encode(&mut mq, ref_info.rdx);
                        iardy.encode(&mut mq, ref_info.rdy);

                        let ref_params = RefinementParams {
                            template: params.ref_template,
                            tpgron: false,
                            ref_dx: inline_ref_offset(rdw, ref_info.rdx),
                            ref_dy: inline_ref_offset(rdh, ref_info.rdy),
                            at_pixels: params.ref_at_pixels,
                        };
                        encode_refinement_bitmap_into(
                            &mut mq,
                            &mut gr_contexts,
                            &ref_info.target,
                            proto,
                            &ref_params,
                        );
                        ref_info.target.width() as i32
                    }
                }
            } else {
                dict.get(inst.symbol_id as usize).map_or(0, BitImage::width) as i32
            };

            // Clause 6.4.5 step 3(c)(x): for TRANSPOSED=0 and TOPLEFT/BOTTOMLEFT,
            // advance CURS by W_i - 1 after drawing the symbol.
            cur_s += rendered_w - 1;
            cursor += 1;
        }

        // Terminate every strip with IADS OOB (Clause 6.4.5 step 3(c)(ii)).
        iads.encode_oob(&mut mq);
    }

    mq.finish()
}

/// Computes the modal inter-symbol horizontal delta `SBDSOFFSET` in `-16..=+15`
/// so that consecutive glyphs on the same strip produce zero-centered `IADS` deltas.
#[must_use]
pub fn optimal_ds_offset(
    dict: &[BitImage],
    instances: &[SymbolInstance],
    strip_size: StripSize,
    ref_corner: ReferenceCorner,
) -> i8 {
    if instances.len() < 2 {
        return 0;
    }
    let order = sort_instance_order(dict, instances, strip_size, ref_corner);
    ds_offset_from_order(dict, instances, &order)
}

/// Simulates exact rendering of `instances` onto a blank `width x height` page bitmap
/// using logical `OR` (matching `SBCOMBOP = OR`, `SBDEFPIXEL = 0`).
///
/// # Errors
///
/// Returns [`BitmapError::DimensionsOverflow`] if `width x height` overflows allocation arithmetic.
pub fn simulate_text_region(
    width: u32,
    height: u32,
    dict: &[BitImage],
    instances: &[SymbolInstance],
) -> Result<BitImage, BitmapError> {
    let mut canvas = BitImage::try_new(width, height)?;
    for inst in instances {
        match &inst.refinement {
            Some(r) => canvas.blit(&r.target, inst.x, inst.y, BlitOp::Or),
            None => {
                if let Some(proto) = dict.get(inst.symbol_id as usize) {
                    canvas.blit(proto, inst.x, inst.y, BlitOp::Or);
                }
            }
        }
    }
    Ok(canvas)
}

/// Companion arithmetic text region decoder used by internal verification tests.
#[cfg(test)]
pub(crate) fn decode_text_region_payload(
    payload: &[u8],
    dict: &[BitImage],
) -> Result<BitImage, BitmapError> {
    use crate::{
        arith_int::{ArithIntDecoder, IaIdDecoder, symbol_code_len},
        mq::MqDecoder,
        refinement::decode_refinement_bitmap_into,
    };

    let read_u32 = |off: usize| -> u32 {
        payload
            .get(off..off + 4)
            .and_then(|s| <[u8; 4]>::try_from(s).ok())
            .map_or(0, u32::from_be_bytes)
    };
    let width = read_u32(0);
    let height = read_u32(4);
    let sb_flags =
        payload.get(17..19).and_then(|s| <[u8; 2]>::try_from(s).ok()).map_or(0, u16::from_be_bytes);

    let sb_refine = ((sb_flags >> 1) & 1) != 0;
    let strip_h = 1i32 << ((sb_flags >> 2) & 3);
    let ref_corner = (sb_flags >> 4) & 3;
    let raw_ds = ((sb_flags >> 10) & 0x1F) as i32;
    let ds_offset = if raw_ds >= 16 { raw_ds - 32 } else { raw_ds };
    let ref_template = if ((sb_flags >> 15) & 1) == 0 {
        RefinementTemplate::Template0
    } else {
        RefinementTemplate::Template1
    };

    let mut pos = 19usize;
    let mut ref_at = RefinementTemplate::default_at_pixels();
    if sb_refine && ref_template == RefinementTemplate::Template0 {
        ref_at = [
            (
                payload.get(pos).copied().unwrap_or(0).cast_signed(),
                payload.get(pos + 1).copied().unwrap_or(0).cast_signed(),
            ),
            (
                payload.get(pos + 2).copied().unwrap_or(0).cast_signed(),
                payload.get(pos + 3).copied().unwrap_or(0).cast_signed(),
            ),
        ];
        pos += 4;
    }
    let num_instances = read_u32(pos);
    pos += 4;

    let arith = payload.get(pos..).unwrap_or(&[]);
    let mut mq = MqDecoder::new(arith);
    let mut iadt = ArithIntDecoder::new();
    let mut iafs = ArithIntDecoder::new();
    let mut iads = ArithIntDecoder::new();
    let mut iait = ArithIntDecoder::new();
    let mut iaid = IaIdDecoder::with_code_len(symbol_code_len(dict.len() as u32));
    let mut iari = ArithIntDecoder::new();
    let mut iardw = ArithIntDecoder::new();
    let mut iardh = ArithIntDecoder::new();
    let mut iardx = ArithIntDecoder::new();
    let mut iardy = ArithIntDecoder::new();
    let mut gr_ctx = if sb_refine {
        vec![ContextState::new(); ref_template.context_count()]
    } else {
        Vec::new()
    };

    let mut canvas = BitImage::try_new(width, height)?;
    let init_t = iadt.decode(&mut mq).unwrap_or(0);
    let mut strip_t = -(init_t * strip_h);
    let mut first_s = 0i32;
    let mut decoded_count = 0u32;

    while decoded_count < num_instances {
        let dt = iadt.decode(&mut mq).unwrap_or(0);
        strip_t += dt * strip_h;

        let dfs = iafs.decode(&mut mq).unwrap_or(0);
        first_s += dfs;
        let mut cur_s = first_s;

        loop {
            let cur_t = if strip_h > 1 { iait.decode(&mut mq).unwrap_or(0) } else { 0 };
            let t_i = strip_t + cur_t;
            let sym_id = iaid.decode(&mut mq) as usize;
            let r_i = if sb_refine { iari.decode(&mut mq).unwrap_or(0) } else { 0 };

            let refined_holder;
            let bm = if r_i != 0 {
                let rdw = iardw.decode(&mut mq).unwrap_or(0);
                let rdh = iardh.decode(&mut mq).unwrap_or(0);
                let rdx = iardx.decode(&mut mq).unwrap_or(0);
                let rdy = iardy.decode(&mut mq).unwrap_or(0);
                let proto = dict.get(sym_id).ok_or(BitmapError::InvalidPbmHeader)?;
                let rw = (proto.width() as i32 + rdw) as u32;
                let rh = (proto.height() as i32 + rdh) as u32;
                let rparams = RefinementParams {
                    template: ref_template,
                    tpgron: false,
                    ref_dx: inline_ref_offset(rdw, rdx),
                    ref_dy: inline_ref_offset(rdh, rdy),
                    at_pixels: ref_at,
                };
                refined_holder =
                    decode_refinement_bitmap_into(&mut mq, &mut gr_ctx, rw, rh, proto, &rparams)?;
                &refined_holder
            } else {
                dict.get(sym_id).ok_or(BitmapError::InvalidPbmHeader)?
            };

            let draw_x = cur_s;
            let draw_y = if ref_corner == 1 { t_i } else { t_i - (bm.height() as i32) + 1 };
            canvas.blit(bm, draw_x, draw_y, BlitOp::Or);
            cur_s += (bm.width() as i32) - 1;
            decoded_count += 1;

            match iads.decode(&mut mq) {
                Some(ids) => cur_s += ids + ds_offset,
                None => break,
            }
        }
    }

    Ok(canvas)
}

#[cfg(test)]
mod tests {
    use super::{
        ReferenceCorner, StripSize, SymbolInstance, TextRegionError, TextRegionParams,
        decode_text_region_payload, encode_text_region_segment, inline_ref_offset,
        rd_offset_for_ref_shift, simulate_text_region,
    };
    use crate::{
        bitmap::{BitImage, BitmapError},
        generic::GenericTemplate,
        refinement::RefinementTemplate,
        segment::{
            CombinationOperator, PageInfo, RegionSegmentInfo, SegmentType, write_file_header,
            write_segment,
        },
        symdict::{SymbolDictParams, decode_symbol_dict_payload, encode_symbol_dict},
        test_util::{
            decode_pdf_with_mutool, decode_pdf_with_pdftoppm, decode_standalone_with_jbig2dec,
        },
    };

    fn stamp(rows: &[&str]) -> Result<BitImage, BitmapError> {
        let h = rows.len() as u32;
        let w = rows.first().map_or(0, |r| r.len() as u32);
        let mut img = BitImage::try_new(w, h)?;
        for (y, row) in rows.iter().enumerate() {
            for (x, ch) in row.bytes().enumerate() {
                if ch == b'#' {
                    img.set_pixel(x as u32, y as u32, 1);
                }
            }
        }
        Ok(img)
    }

    fn verify_symdict_and_text(
        page_w: u32,
        page_h: u32,
        symbols: &[BitImage],
        raw_instances: &[(usize, i32, i32)],
        sd_template: GenericTemplate,
        text_params: &TextRegionParams,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let encoded_dict = encode_symbol_dict(symbols, &SymbolDictParams::new(sd_template));
        let mut instances = Vec::with_capacity(raw_instances.len());
        for &(orig_id, x, y) in raw_instances {
            if let Some(sym_id) = encoded_dict.index_to_symbol_id.get(orig_id).copied().flatten() {
                instances.push(SymbolInstance::exact(sym_id, x, y));
            }
        }

        let expected =
            simulate_text_region(page_w, page_h, &encoded_dict.exported_symbols, &instances)?;
        let region_info = RegionSegmentInfo::new(page_w, page_h, 0, 0, CombinationOperator::Or);
        let text_payload = encode_text_region_segment(
            &region_info,
            &encoded_dict.exported_symbols,
            &instances,
            text_params,
        )?;

        // Internal decoder check.
        let dec_dict = decode_symbol_dict_payload(&encoded_dict.payload)?;
        let dec_internal = decode_text_region_payload(&text_payload, &dec_dict)?;
        assert_eq!(dec_internal, expected, "internal text mismatch");

        // Standalone .jb2 and embedded PDF stream checks.
        let mut file = Vec::new();
        write_file_header(&mut file, 1);
        let page_info = PageInfo::lossless(page_w, page_h, text_params.refine).encode();
        write_segment(&mut file, 0, SegmentType::PageInformation, &[], 1, &page_info);
        write_segment(&mut file, 1, SegmentType::SymbolDictionary, &[], 1, &encoded_dict.payload);
        write_segment(&mut file, 2, SegmentType::ImmediateTextRegion, &[1], 1, &text_payload);
        write_segment(&mut file, 3, SegmentType::EndOfPage, &[], 1, &[]);
        write_segment(&mut file, 4, SegmentType::EndOfFile, &[], 0, &[]);

        if let Some(dec) = decode_standalone_with_jbig2dec(&file) {
            assert_eq!(dec, expected, "jbig2dec text mismatch");
        }
        let embedded = file.get(13..file.len() - 22).unwrap_or(&[]);
        if let Some(dec) = decode_pdf_with_mutool(page_w, page_h, &[], embedded) {
            assert_eq!(dec, expected, "mutool text mismatch");
        }
        if let Some(dec) = decode_pdf_with_pdftoppm(page_w, page_h, &[], embedded) {
            assert_eq!(dec, expected, "poppler text mismatch");
        }
        Ok(())
    }

    #[test]
    fn exact_text_region_multi_stamp_all_strips_and_corners()
    -> Result<(), Box<dyn std::error::Error>> {
        let letter_a = stamp(&["..#..", ".#.#.", "#...#", "#####", "#...#", "#...#"])?;
        let letter_h = stamp(&["#...#", "#...#", "#####", "#...#", "#...#", "#...#"])?;
        let dot = stamp(&["##", "##"])?;
        let tall = stamp(&[".##.", ".##.", ".##.", ".##.", ".##.", ".##.", ".##.", "####"])?;
        let symbols = vec![letter_a, letter_h, dot, tall];

        // Deliberately unsorted coordinates, including (0, 0), adjacent 0-gap, overlapping, and y=37.
        let placements = vec![
            (1, 0, 0),
            (0, 5, 0),  // immediately adjacent (0-pixel gap)
            (2, 11, 2), // same 4-px strip, different y
            (3, 15, 1),
            (0, 80, 45),
            (1, 3, 18),
            (0, 6, 19), // overlaps previous glyph horizontally & vertically
            (3, 40, 37),
            (2, 41, 38),
            (0, 94, 53), // near bottom-right boundary
        ];

        let strips: &[StripSize] = if cfg!(miri) {
            &[StripSize::Four]
        } else {
            &[StripSize::One, StripSize::Two, StripSize::Four, StripSize::Eight]
        };
        let ds_offsets: &[i8] = if cfg!(miri) { &[4] } else { &[-16, -2, 0, 4, 15] };
        let sd_tpl =
            if cfg!(miri) { GenericTemplate::Template2 } else { GenericTemplate::Template0 };

        for &strip_size in strips {
            for ref_corner in [ReferenceCorner::TopLeft, ReferenceCorner::BottomLeft] {
                for &ds_offset in ds_offsets {
                    let params = TextRegionParams {
                        refine: false,
                        strip_size,
                        ref_corner,
                        ds_offset,
                        ..TextRegionParams::default()
                    };
                    verify_symdict_and_text(101, 61, &symbols, &placements, sd_tpl, &params)?;
                }
            }
        }
        Ok(())
    }

    #[test]
    fn single_symbol_dictionary_codelen_zero_all_decoders() -> Result<(), Box<dyn std::error::Error>>
    {
        let sym = stamp(&["###", "#.#", "###"])?;
        let placements = vec![(0, 4, 5), (0, 12, 5), (0, 2, 17), (0, 20, 18)];
        let params = TextRegionParams {
            refine: false,
            strip_size: StripSize::Four,
            ref_corner: ReferenceCorner::TopLeft,
            ..TextRegionParams::default()
        };
        verify_symdict_and_text(32, 28, &[sym], &placements, GenericTemplate::Template2, &params)?;
        Ok(())
    }

    #[test]
    fn symbol_dict_templates_1_2_3_with_text_region() -> Result<(), Box<dyn std::error::Error>> {
        let s0 = stamp(&["#.#", ".#.", "#.#"])?;
        let s1 = stamp(&["####", "#..#", "#..#", "####"])?;
        let s2 = stamp(&["#####", "..#..", "..#..", "..#..", "..#.."])?;
        let placements = vec![(0, 2, 3), (1, 10, 3), (2, 20, 4), (0, 5, 20), (2, 15, 21)];
        let params = TextRegionParams::default();
        for tpl in
            [GenericTemplate::Template1, GenericTemplate::Template2, GenericTemplate::Template3]
        {
            verify_symdict_and_text(
                40,
                35,
                &[s0.clone(), s1.clone(), s2.clone()],
                &placements,
                tpl,
                &params,
            )?;
        }
        Ok(())
    }

    #[test]
    fn rejects_unsupported_comb_op_and_out_of_range_symbol_id() -> Result<(), BitmapError> {
        let sym = stamp(&["##", "##"])?;
        let region_info = RegionSegmentInfo::new(16, 16, 0, 0, CombinationOperator::Or);
        let dict = [sym.clone()];
        let valid_inst = [SymbolInstance::exact(0, 1, 1)];

        for comb_op in [
            CombinationOperator::And,
            CombinationOperator::Xor,
            CombinationOperator::Xnor,
            CombinationOperator::Replace,
        ] {
            let params = TextRegionParams { comb_op, ..TextRegionParams::default() };
            assert_eq!(
                encode_text_region_segment(&region_info, &dict, &valid_inst, &params),
                Err(TextRegionError::UnsupportedCombOp { comb_op })
            );
        }

        let bad_exact = [SymbolInstance::exact(1, 0, 0)];
        assert_eq!(
            encode_text_region_segment(
                &region_info,
                &dict,
                &bad_exact,
                &TextRegionParams::default()
            ),
            Err(TextRegionError::SymbolIdOutOfRange { symbol_id: 1, dict_len: 1 })
        );

        let bad_refined = [SymbolInstance::refined(2, 0, 0, sym, 0, 0)];
        assert_eq!(
            encode_text_region_segment(
                &region_info,
                &dict,
                &bad_refined,
                &TextRegionParams { refine: true, ..TextRegionParams::default() }
            ),
            Err(TextRegionError::SymbolIdOutOfRange { symbol_id: 2, dict_len: 1 })
        );
        Ok(())
    }

    #[test]
    fn inline_ref_offset_uses_floor_division_for_negative_odd_deltas() {
        assert_eq!(inline_ref_offset(-3, 0), -2);
        assert_eq!(inline_ref_offset(-2, 0), -1);
        assert_eq!(inline_ref_offset(-1, 0), -1);
        assert_eq!(inline_ref_offset(0, 0), 0);
        assert_eq!(inline_ref_offset(1, 0), 0);
        assert_eq!(inline_ref_offset(2, 0), 1);
        assert_eq!(inline_ref_offset(3, 0), 1);
        assert_eq!(inline_ref_offset(-1, 1), 0);
        assert_eq!(inline_ref_offset(-1, -1), -2);

        for delta in -10..=10 {
            for desired in -6..=6 {
                let rd = rd_offset_for_ref_shift(delta, desired);
                assert_eq!(inline_ref_offset(delta, rd), desired);
            }
        }
    }

    fn verify_refined_page(
        page_w: u32,
        page_h: u32,
        symbols: &[BitImage],
        instances: &[SymbolInstance],
        text_params: &TextRegionParams,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let sd_params = if cfg!(miri) {
            SymbolDictParams::new(GenericTemplate::Template2)
        } else {
            SymbolDictParams::default()
        };
        let encoded_dict = encode_symbol_dict(symbols, &sd_params);
        let remapped: Vec<SymbolInstance> = instances
            .iter()
            .filter_map(|inst| {
                let mapped_id = encoded_dict
                    .index_to_symbol_id
                    .get(inst.symbol_id as usize)
                    .copied()
                    .flatten()?;
                Some(SymbolInstance {
                    symbol_id: mapped_id,
                    x: inst.x,
                    y: inst.y,
                    refinement: inst.refinement.clone(),
                })
            })
            .collect();

        let expected =
            simulate_text_region(page_w, page_h, &encoded_dict.exported_symbols, &remapped)?;
        let region_info = RegionSegmentInfo::new(page_w, page_h, 0, 0, CombinationOperator::Or);
        let text_payload = encode_text_region_segment(
            &region_info,
            &encoded_dict.exported_symbols,
            &remapped,
            text_params,
        )?;

        let dec_dict = decode_symbol_dict_payload(&encoded_dict.payload)?;
        let dec_internal = decode_text_region_payload(&text_payload, &dec_dict)?;
        assert_eq!(dec_internal, expected, "internal refined text mismatch");

        let mut file = Vec::new();
        write_file_header(&mut file, 1);
        let page_info = PageInfo::lossless(page_w, page_h, true).encode();
        write_segment(&mut file, 0, SegmentType::PageInformation, &[], 1, &page_info);
        write_segment(&mut file, 1, SegmentType::SymbolDictionary, &[], 1, &encoded_dict.payload);
        write_segment(&mut file, 2, SegmentType::ImmediateTextRegion, &[1], 1, &text_payload);
        write_segment(&mut file, 3, SegmentType::EndOfPage, &[], 1, &[]);
        write_segment(&mut file, 4, SegmentType::EndOfFile, &[], 0, &[]);

        if let Some(dec) = decode_standalone_with_jbig2dec(&file) {
            assert_eq!(dec, expected, "jbig2dec refined text mismatch");
        }
        let embedded = file.get(13..file.len() - 22).unwrap_or(&[]);
        if let Some(dec) = decode_pdf_with_mutool(page_w, page_h, &[], embedded) {
            assert_eq!(dec, expected, "mutool refined text mismatch");
        }
        if let Some(dec) = decode_pdf_with_pdftoppm(page_w, page_h, &[], embedded) {
            assert_eq!(dec, expected, "poppler refined text mismatch");
        }
        Ok(())
    }

    #[test]
    fn inline_refinement_exhaustive_rdw_rdh_rdx_rdy_grid_all_decoders()
    -> Result<(), Box<dyn std::error::Error>> {
        // Two asymmetric prototypes so any 1-px shift bug in RDW/RDH/RDX/RDY immediately shows up.
        let proto0 = stamp(&[
            ".####..", "##..##.", "##.....", "#####..", "##..##.", "##...#.", ".####..", "..#....",
        ])?;
        let proto1 =
            stamp(&["###...", ".##.#.", ".####.", ".##...", "#####.", "....#.", ".###.."])?;
        let symbols = [proto0, proto1];

        let mut instances = Vec::new();
        let mut seed = 0xDEAD_BEEF_CAFE_0123u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        // Pack all 5*5*3*3 = 225 combinations of (rdw, rdh, rdx, rdy), interleaved with exact R_I=0.
        let rdh_vals: &[i32] = if cfg!(miri) { &[-1, 0, 1] } else { &[-2, -1, 0, 1, 2] };
        let rdw_vals: &[i32] = if cfg!(miri) { &[-1, 1] } else { &[-2, -1, 0, 1, 2] };
        let rdy_vals: &[i32] = if cfg!(miri) { &[-1, 0] } else { &[-1, 0, 1] };
        let rdx_vals: &[i32] = if cfg!(miri) { &[-1, 1] } else { &[-1, 0, 1] };
        let mut cell = 0i32;
        let cols = 18i32;
        let cell_w = 14i32;
        let cell_h = 15i32;
        for &rdh in rdh_vals {
            for &rdw in rdw_vals {
                for &rdy in rdy_vals {
                    for &rdx in rdx_vals {
                        let sym_idx = (cell as usize) & 1;
                        let Some(proto) = symbols.get(sym_idx) else {
                            continue;
                        };
                        let tw = (proto.width() as i32 + rdw) as u32;
                        let th = (proto.height() as i32 + rdh) as u32;
                        let ref_dx = inline_ref_offset(rdw, rdx);
                        let ref_dy = inline_ref_offset(rdh, rdy);
                        let mut target = BitImage::try_new(tw, th)?;
                        for y in 0..th {
                            for x in 0..tw {
                                let mut p =
                                    proto.pixel_signed(x as i32 - ref_dx, y as i32 - ref_dy);
                                if (next() & 15) == 0 {
                                    p ^= 1;
                                }
                                if p != 0 {
                                    target.set_pixel(x, y, 1);
                                }
                            }
                        }
                        let gx = (cell % cols) * cell_w + 2;
                        let gy = (cell / cols) * cell_h + 2 + (cell % 3);
                        instances.push(SymbolInstance::refined(
                            sym_idx as u32,
                            gx,
                            gy,
                            target,
                            rdx,
                            rdy,
                        ));
                        cell += 1;

                        // Mix exact matches (R_I = 0) into the same stream and strips.
                        if cell % 5 == 0 {
                            let ex = (cell % cols) * cell_w + 2;
                            let ey = (cell / cols) * cell_h + 2;
                            instances.push(SymbolInstance::exact((sym_idx ^ 1) as u32, ex, ey));
                            cell += 1;
                        }
                    }
                }
            }
        }

        let rows = (cell + cols - 1) / cols;
        let page_w = (cols * cell_w + 8) as u32;
        let page_h = (rows * cell_h + 8) as u32;

        let strips: &[StripSize] =
            if cfg!(miri) { &[StripSize::Four] } else { &[StripSize::One, StripSize::Four] };
        let corners: &[ReferenceCorner] = if cfg!(miri) {
            &[ReferenceCorner::TopLeft]
        } else {
            &[ReferenceCorner::TopLeft, ReferenceCorner::BottomLeft]
        };
        for ref_template in [RefinementTemplate::Template0, RefinementTemplate::Template1] {
            for &strip_size in strips {
                for &ref_corner in corners {
                    let params = TextRegionParams {
                        refine: true,
                        strip_size,
                        ref_corner,
                        ref_template,
                        ..TextRegionParams::default()
                    };
                    verify_refined_page(page_w, page_h, &symbols, &instances, &params)?;
                }
            }
        }

        // Also check custom SBRAT offsets with SBRTEMPLATE = 0.
        if !cfg!(miri) {
            let custom_at_params = TextRegionParams {
                refine: true,
                strip_size: StripSize::Four,
                ref_corner: ReferenceCorner::TopLeft,
                ref_template: RefinementTemplate::Template0,
                ref_at_pixels: [(-2, -1), (0, -1)],
                ..TextRegionParams::default()
            };
            verify_refined_page(page_w, page_h, &symbols, &instances, &custom_at_params)?;
        }
        Ok(())
    }

    #[test]
    fn inline_refinement_single_symbol_dict_mixed_exact_and_refined()
    -> Result<(), Box<dyn std::error::Error>> {
        let proto = stamp(&[".###.", "#...#", "#####", "#....", ".####"])?;
        let mut taller = BitImage::try_new(4, 6)?; // rdw = -1, rdh = +1
        taller.blit(&proto, -1, 0, crate::bitmap::BlitOp::Or);
        taller.set_pixel(3, 5, 1);

        let instances = vec![
            SymbolInstance::exact(0, 2, 2),
            SymbolInstance::refined(0, 10, 2, taller, 0, -1),
            SymbolInstance::exact(0, 18, 3),
        ];
        let params = TextRegionParams {
            refine: true,
            strip_size: StripSize::Four,
            ref_template: RefinementTemplate::Template1,
            ..TextRegionParams::default()
        };
        verify_refined_page(32, 16, &[proto], &instances, &params)?;
        Ok(())
    }
}
