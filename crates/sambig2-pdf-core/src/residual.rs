//! Mathematical losslessness closure layer.
//!
//! Given the target page bitmap `I` and the exact simulated Text Region output
//! `P_text`, computes the exact residual segment needed so that decoding produces
//! a bitmap `I'` with `I'(x, y) == I(x, y)` for every pixel `(x, y)`:
//! - If `P_text == I`: omits the residual segment completely.
//! - If `P_text` is a subset of `I`: encodes the tightly cropped difference
//!   `R = I \ P_text` using Immediate Generic Region (Type 38, `OR`).
//! - Otherwise: encodes the tightly cropped symmetric difference
//!   `R = I ^ P_text` using Immediate Generic Region (Type 38, `XOR`), which
//!   unconditionally corrects any overlap or false-black discrepancy.
//! - Optionally evaluates a full-page Immediate Generic Refinement Region
//!   (Type 42, `REPLACE`, `TPGRON = 0`, referencing the composited page buffer)
//!   and chooses whichever segment is smaller.

use crate::{
    bitmap::{BitImage, Rect},
    generic::{
        GenericRegionParams, GenericTemplate, encode_generic_region_segment,
        encode_generic_region_segment_bounded,
    },
    refinement::{
        RefinementParams, RefinementTemplate, encode_refinement_region_segment,
        encode_refinement_region_segment_bounded,
    },
    segment::{CombinationOperator, RegionSegmentInfo, SegmentType},
};

/// Strategy used to encode any non-zero difference `I != P_text`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ResidualStrategy {
    /// Encode only the tightly cropped residual as Type 38 (`OR` when `P_text ⊆ I`, else `XOR`).
    GenericRegion,
    /// Encode the full page correction as Type 42 (`REPLACE`) referencing the page buffer.
    RefinementRegion,
    /// Evaluate cropped Generic Region (`OR`/`XOR`) and Type 42 Refinement when cost-effective
    /// and pick whichever produces fewer bytes.
    ///
    /// Skips full-page Type 42 evaluation when `rendered_text` is a strict subset of `target`
    /// and the unexplained residual has more foreground pixels than the rendered text layer, or
    /// when the remaining payload byte budget is below 18 bytes.
    #[default]
    Auto,
}

/// Parameters controlling residual segment encoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResidualParams {
    /// Candidate selection strategy.
    pub strategy: ResidualStrategy,
    /// Generic template used for Type 38 residual segments.
    pub generic_template: GenericTemplate,
    /// Enable `TPGDON` typical prediction on Type 38 residual segments.
    pub tpgdon: bool,
    /// Refinement template used for Type 42 residual segments.
    pub refinement_template: RefinementTemplate,
}

impl Default for ResidualParams {
    fn default() -> Self {
        Self {
            strategy: ResidualStrategy::Auto,
            generic_template: GenericTemplate::Template0,
            tpgdon: true,
            refinement_template: RefinementTemplate::Template0,
        }
    }
}

/// Encoded residual segment ready to be emitted after the Text Region segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EncodedResidual {
    /// Zero differing pixels (`P_text == I`); no residual segment is required.
    Empty,
    /// A single segment (`Type 38` or `Type 42`, `referred_to = &[]`) closing losslessness.
    Segment {
        /// Either [`SegmentType::ImmediateGenericRegion`] or
        /// [`SegmentType::ImmediateGenericRefinementRegion`].
        seg_type: SegmentType,
        /// Serialized segment data payload.
        payload: Vec<u8>,
    },
}

/// Computes the exact lossless residual segment converting `rendered_text` into `target`.
///
/// Assumes `target` and `rendered_text` have identical dimensions; if dimensions differ,
/// falls back to encoding `target` directly with `REPLACE`.
#[must_use]
pub fn encode_residual(
    target: &BitImage,
    rendered_text: &BitImage,
    params: &ResidualParams,
) -> EncodedResidual {
    encode_residual_bounded(target, rendered_text, params, None).unwrap_or(EncodedResidual::Empty)
}

/// Computes the exact lossless residual segment converting `rendered_text` into `target`,
/// aborting early and returning `None` if no residual segment payload can fit within
/// `max_payload_bytes` (inclusive).
pub(crate) fn encode_residual_bounded(
    target: &BitImage,
    rendered_text: &BitImage,
    params: &ResidualParams,
    max_payload_bytes: Option<usize>,
) -> Option<EncodedResidual> {
    if target.width() != rendered_text.width() || target.height() != rendered_text.height() {
        let info = RegionSegmentInfo::new(
            target.width(),
            target.height(),
            0,
            0,
            CombinationOperator::Replace,
        );
        let gen_params = GenericRegionParams::new(params.generic_template, params.tpgdon);
        let payload = match max_payload_bytes {
            Some(max_bytes) => {
                encode_generic_region_segment_bounded(target, &info, &gen_params, max_bytes)?
            }
            None => encode_generic_region_segment(target, &info, &gen_params),
        };
        return Some(EncodedResidual::Segment {
            seg_type: SegmentType::ImmediateGenericRegion,
            payload,
        });
    }

    match params.strategy {
        ResidualStrategy::GenericRegion => {
            let Some(diff) = scan_diff_bounds(target, rendered_text) else {
                return Some(EncodedResidual::Empty);
            };
            encode_cropped_generic_residual_from_bounds(
                target,
                rendered_text,
                diff.bbox,
                diff.is_subset,
                params,
                max_payload_bytes,
            )
        }
        ResidualStrategy::RefinementRegion => {
            if target.is_identical(rendered_text) {
                return Some(EncodedResidual::Empty);
            }
            encode_full_refinement_residual(target, rendered_text, params, max_payload_bytes)
        }
        ResidualStrategy::Auto => {
            let Some(diff) = scan_diff_bounds(target, rendered_text) else {
                return Some(EncodedResidual::Empty);
            };
            if max_payload_bytes.is_some_and(|m| m < 18) {
                return None;
            }
            let gen_res = encode_cropped_generic_residual_from_bounds(
                target,
                rendered_text,
                diff.bbox,
                diff.is_subset,
                params,
                max_payload_bytes,
            );
            // When rendered_text is a strict subset of target and the unexplained residual
            // contains more foreground ink than the entire text layer, full-page Type 42
            // refinement (4 target context bits, TPGRON = 0) is strictly dominated by
            // cropped Type 38 Generic Template 0 (16 target context bits, TPGDON = 1).
            if diff.is_subset && diff.diff_ones > diff.rendered_ones {
                return gen_res;
            }
            let ref_max = match (&gen_res, max_payload_bytes) {
                (Some(EncodedResidual::Segment { payload: gp, .. }), Some(m)) => {
                    gp.len().saturating_sub(1).min(m)
                }
                (Some(EncodedResidual::Segment { payload: gp, .. }), None) => {
                    gp.len().saturating_sub(1)
                }
                (None, Some(m)) => m,
                _ => usize::MAX,
            };
            if ref_max >= 18
                && let Some(ref_res) =
                    encode_full_refinement_residual(target, rendered_text, params, Some(ref_max))
            {
                return Some(ref_res);
            }
            gen_res
        }
    }
}

struct DiffSummary {
    bbox: Rect,
    is_subset: bool,
    diff_ones: u64,
    rendered_ones: u64,
}

/// Scans `target` and `rendered_text` in a single word-wide pass, returning
/// bounding box, subset flag, and ink counts, or `None` if identical.
fn scan_diff_bounds(target: &BitImage, rendered_text: &BitImage) -> Option<DiffSummary> {
    let stride = target.stride();
    if stride == 0 || target.height() == 0 {
        return None;
    }

    let mut min_y = u32::MAX;
    let mut max_y = 0u32;
    let mut min_x = u32::MAX;
    let mut max_x = 0u32;
    let mut is_subset = true;
    let mut diff_ones = 0u64;
    let mut rendered_ones = 0u64;

    for (row_idx, (t_row, r_row)) in target
        .as_bytes()
        .chunks_exact(stride)
        .zip(rendered_text.as_bytes().chunks_exact(stride))
        .enumerate()
    {
        let mut row_has_diff = false;
        let mut base_x = 0u32;
        let (t_chunks, t_rem) = t_row.as_chunks::<8>();
        let (r_chunks, r_rem) = r_row.as_chunks::<8>();
        for (&ta, &ra) in t_chunks.iter().zip(r_chunks.iter()) {
            let tw = u64::from_be_bytes(ta);
            let rw = u64::from_be_bytes(ra);
            if rw != 0 {
                rendered_ones += u64::from(rw.count_ones());
            }
            let diff = tw ^ rw;
            if diff != 0 {
                diff_ones += u64::from(diff.count_ones());
                if (rw & !tw) != 0 {
                    is_subset = false;
                }
                let first_bit = base_x + diff.leading_zeros();
                let last_bit = base_x + 63 - diff.trailing_zeros();
                if first_bit < min_x {
                    min_x = first_bit;
                }
                if last_bit > max_x {
                    max_x = last_bit;
                }
                row_has_diff = true;
            }
            base_x += 64;
        }
        for (&tb, &rb) in t_rem.iter().zip(r_rem.iter()) {
            if rb != 0 {
                rendered_ones += u64::from(rb.count_ones());
            }
            let diff = tb ^ rb;
            if diff != 0 {
                diff_ones += u64::from(diff.count_ones());
                if (rb & !tb) != 0 {
                    is_subset = false;
                }
                let first_bit = base_x + diff.leading_zeros();
                let last_bit = base_x + 7 - diff.trailing_zeros();
                if first_bit < min_x {
                    min_x = first_bit;
                }
                if last_bit > max_x {
                    max_x = last_bit;
                }
                row_has_diff = true;
            }
            base_x += 8;
        }
        if row_has_diff {
            let y = row_idx as u32;
            if min_y == u32::MAX {
                min_y = y;
            }
            max_y = y;
        }
    }

    if min_y == u32::MAX {
        None
    } else {
        Some(DiffSummary {
            bbox: Rect::new(min_x, min_y, max_x - min_x + 1, max_y - min_y + 1),
            is_subset,
            diff_ones,
            rendered_ones,
        })
    }
}

/// Extracts `(target ^ rendered_text)` strictly within `bbox` without allocating a full-page diff.
fn crop_xor_diff(target: &BitImage, rendered_text: &BitImage, bbox: Rect) -> Option<BitImage> {
    let mut out = BitImage::try_new(bbox.width, bbox.height).ok()?;
    let bit_shift = (bbox.x & 7) as u8;
    let src_byte_start = (bbox.x >> 3) as usize;
    let copy_bytes = out.stride();
    let rem = bbox.width & 7;
    let tail_mask = if rem == 0 { 0xFF } else { 0xFFu8.wrapping_shl(8 - rem) };

    for dy in 0..bbox.height {
        let Some(t_row) = target.row(bbox.y + dy) else {
            continue;
        };
        let Some(r_row) = rendered_text.row(bbox.y + dy) else {
            continue;
        };
        let Some(dst_row) = out.row_mut(dy) else {
            continue;
        };
        if bit_shift == 0 {
            if let (Some(ts), Some(rs)) = (
                t_row.get(src_byte_start..src_byte_start + copy_bytes),
                r_row.get(src_byte_start..src_byte_start + copy_bytes),
            ) {
                for (dst, (&tb, &rb)) in dst_row.iter_mut().zip(ts.iter().zip(rs.iter())) {
                    *dst = tb ^ rb;
                }
            }
        } else {
            let inv_shift = 8 - bit_shift;
            for (bx, dst) in dst_row.iter_mut().take(copy_bytes).enumerate() {
                let si = src_byte_start + bx;
                let d0 = t_row.get(si).copied().unwrap_or(0) ^ r_row.get(si).copied().unwrap_or(0);
                let d1 = t_row.get(si + 1).copied().unwrap_or(0)
                    ^ r_row.get(si + 1).copied().unwrap_or(0);
                *dst = (d0 << bit_shift) | (d1 >> inv_shift);
            }
        }
        if rem != 0
            && let Some(last) = dst_row.get_mut(copy_bytes - 1)
        {
            *last &= tail_mask;
        }
    }
    Some(out)
}

fn encode_cropped_generic_residual_from_bounds(
    target: &BitImage,
    rendered_text: &BitImage,
    bbox: Rect,
    is_subset: bool,
    params: &ResidualParams,
    max_payload_bytes: Option<usize>,
) -> Option<EncodedResidual> {
    let Some(cropped) = crop_xor_diff(target, rendered_text, bbox) else {
        return Some(EncodedResidual::Empty);
    };
    let comb_op = if is_subset { CombinationOperator::Or } else { CombinationOperator::Xor };
    let info = RegionSegmentInfo::new(bbox.width, bbox.height, bbox.x, bbox.y, comb_op);
    let gen_params = GenericRegionParams::new(params.generic_template, params.tpgdon);
    let payload = match max_payload_bytes {
        Some(max_bytes) => {
            encode_generic_region_segment_bounded(&cropped, &info, &gen_params, max_bytes)?
        }
        None => encode_generic_region_segment(&cropped, &info, &gen_params),
    };
    Some(EncodedResidual::Segment { seg_type: SegmentType::ImmediateGenericRegion, payload })
}

fn encode_full_refinement_residual(
    target: &BitImage,
    rendered_text: &BitImage,
    params: &ResidualParams,
    max_payload_bytes: Option<usize>,
) -> Option<EncodedResidual> {
    // Full-page (0, 0) refinement with TPGRON = 0 is identical across jbig2dec, MuPDF, and Poppler.
    let info =
        RegionSegmentInfo::new(target.width(), target.height(), 0, 0, CombinationOperator::Replace);
    let ref_params = RefinementParams::new(params.refinement_template, 0, 0, false);
    let payload = match max_payload_bytes {
        Some(max_bytes) => encode_refinement_region_segment_bounded(
            target,
            rendered_text,
            &info,
            &ref_params,
            max_bytes,
        )?,
        None => encode_refinement_region_segment(target, rendered_text, &info, &ref_params),
    };
    Some(EncodedResidual::Segment {
        seg_type: SegmentType::ImmediateGenericRefinementRegion,
        payload,
    })
}

#[cfg(test)]
mod tests {
    use super::{EncodedResidual, ResidualParams, ResidualStrategy, encode_residual};
    use crate::{
        bitmap::{BitImage, BitmapError},
        generic::{GenericRegionParams, GenericTemplate, encode_generic_region_segment},
        segment::{
            CombinationOperator, PageInfo, RegionSegmentInfo, SegmentType, write_file_header,
            write_segment,
        },
        test_util::{
            decode_pdf_with_mutool, decode_pdf_with_pdftoppm, decode_standalone_with_jbig2dec,
        },
    };

    #[test]
    fn identical_images_emit_empty_residual() -> Result<(), BitmapError> {
        let mut img = BitImage::try_new(32, 24)?;
        img.set_pixel(5, 6, 1);
        let res = encode_residual(&img, &img, &ResidualParams::default());
        assert_eq!(res, EncodedResidual::Empty);
        Ok(())
    }

    #[test]
    fn xor_residual_fixes_false_black_pixels_across_all_decoders() -> Result<(), BitmapError> {
        let mut target = BitImage::try_new(45, 33)?;
        let mut rendered = BitImage::try_new(45, 33)?;
        for y in 4..28 {
            for x in 6..38 {
                if (x + y) % 3 == 0 {
                    target.set_pixel(x, y, 1);
                    rendered.set_pixel(x, y, 1);
                }
            }
        }
        // Inject missing pixels AND extra false-black pixels (non-subset case -> XOR).
        target.set_pixel(10, 10, 1);
        target.set_pixel(40, 30, 1);
        rendered.set_pixel(12, 14, 1);
        target.set_pixel(12, 14, 0);
        rendered.set_pixel(2, 2, 1);
        target.set_pixel(2, 2, 0);

        for strategy in [
            ResidualStrategy::GenericRegion,
            ResidualStrategy::RefinementRegion,
            ResidualStrategy::Auto,
        ] {
            let params = ResidualParams { strategy, ..ResidualParams::default() };
            let EncodedResidual::Segment { seg_type, payload } =
                encode_residual(&target, &rendered, &params)
            else {
                return Err(BitmapError::InvalidPbmHeader);
            };

            let mut file = Vec::new();
            write_file_header(&mut file, 1);
            let page_info = PageInfo::lossless(45, 33, true).encode();
            write_segment(&mut file, 0, SegmentType::PageInformation, &[], 1, &page_info);
            let base_info = RegionSegmentInfo::new(45, 33, 0, 0, CombinationOperator::Or);
            let base_payload = encode_generic_region_segment(
                &rendered,
                &base_info,
                &GenericRegionParams::new(GenericTemplate::Template0, true),
            );
            write_segment(&mut file, 1, SegmentType::ImmediateGenericRegion, &[], 1, &base_payload);
            write_segment(&mut file, 2, seg_type, &[], 1, &payload);
            write_segment(&mut file, 3, SegmentType::EndOfPage, &[], 1, &[]);
            write_segment(&mut file, 4, SegmentType::EndOfFile, &[], 0, &[]);

            if let Some(d) = decode_standalone_with_jbig2dec(&file) {
                assert_eq!(d, target, "jbig2dec mismatch for {strategy:?}");
            }
            let emb = file.get(13..file.len() - 22).unwrap_or(&[]);
            if let Some(d) = decode_pdf_with_mutool(45, 33, &[], emb) {
                assert_eq!(d, target, "mutool mismatch for {strategy:?}");
            }
            if let Some(d) = decode_pdf_with_pdftoppm(45, 33, &[], emb) {
                assert_eq!(d, target, "poppler mismatch for {strategy:?}");
            }
        }
        Ok(())
    }
}
