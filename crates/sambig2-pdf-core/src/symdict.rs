//! ITU-T T.88 Clause 6.5 & 7.4.2 Symbol Dictionary segment encoder (Type 0).
//!
//! Uses arithmetic coding (`SDHUFF = 0`) with direct prototype bitmap coding
//! (`SDREFAGG = 0`). Input prototypes are sorted into height classes (ascending
//! height, then ascending width) and exported via `IAEX` run-length coding.

use crate::{
    arith_int::ArithIntEncoder,
    bitmap::BitImage,
    generic::{GenericRegionParams, GenericTemplate, encode_generic_bitmap_into},
    mq::{ContextState, MqEncoder},
};

/// Parameters for encoding a Symbol Dictionary segment (Type 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SymbolDictParams {
    /// Generic template (`SDTEMPLATE`, `0..=3`) used to code prototype bitmaps.
    pub template: GenericTemplate,
    /// Adaptive template pixel offsets (`SDAT`).
    pub at_pixels: [(i8, i8); 4],
}

impl Default for SymbolDictParams {
    fn default() -> Self {
        Self::new(GenericTemplate::Template0)
    }
}

impl SymbolDictParams {
    /// Creates symbol dictionary parameters with nominal `SDAT` pixels for `template`.
    #[must_use]
    pub const fn new(template: GenericTemplate) -> Self {
        Self { template, at_pixels: template.default_at_pixels() }
    }
}

/// Output of encoding a Symbol Dictionary segment.
#[derive(Debug, Clone)]
pub struct EncodedSymbolDict {
    /// Serialized Type 0 segment payload (excluding the Clause 7.2 segment header).
    pub payload: Vec<u8>,
    /// Exported symbol bitmaps ordered by final exported symbol ID (`0..num_exported`).
    pub exported_symbols: Vec<BitImage>,
    /// Mapping from caller's input slice index to exported symbol ID.
    ///
    /// Entries with zero-area input bitmaps map to `None`.
    pub index_to_symbol_id: Vec<Option<u32>>,
}

/// Encodes `symbols` as an arithmetic Symbol Dictionary segment payload (`SDHUFF = 0`, `SDREFAGG = 0`).
///
/// Symbols are sorted by ascending `(height, width)` to produce non-negative `IADH` and `IADW`
/// deltas. Every non-empty symbol is exported (`IAEX` emits an initial `0`-run of length `0`
/// followed by a `1`-run of length `num_exported`).
#[must_use]
pub fn encode_symbol_dict(symbols: &[BitImage], params: &SymbolDictParams) -> EncodedSymbolDict {
    let mut order: Vec<usize> = symbols
        .iter()
        .enumerate()
        .filter(|(_, s)| !s.is_empty_dimensions())
        .map(|(i, _)| i)
        .collect();

    order.sort_by_key(|&i| symbols.get(i).map_or((0, 0, i), |s| (s.height(), s.width(), i)));

    let mut index_to_symbol_id = vec![None; symbols.len()];
    let mut exported_symbols = Vec::with_capacity(order.len());
    for (sym_id, &orig_idx) in order.iter().enumerate() {
        if let Some(slot) = index_to_symbol_id.get_mut(orig_idx) {
            *slot = Some(sym_id as u32);
        }
        if let Some(sym) = symbols.get(orig_idx) {
            exported_symbols.push(sym.clone());
        }
    }

    let payload = encode_sorted_symbol_dict(&exported_symbols, None, params);
    EncodedSymbolDict { payload, exported_symbols, index_to_symbol_id }
}

/// Encodes already-sorted non-empty `symbols` with optional per-symbol `export_flags`.
///
/// When `export_flags` is `None`, every symbol in `symbols` is exported.
/// Caller guarantees `symbols` are sorted by ascending `(height, width)` and non-empty.
#[must_use]
pub fn encode_sorted_symbol_dict(
    symbols: &[BitImage],
    export_flags: Option<&[bool]>,
    params: &SymbolDictParams,
) -> Vec<u8> {
    let num_new = symbols.len() as u32;
    let num_exported: u32 = match export_flags {
        Some(flags) => flags.iter().take(symbols.len()).filter(|&&f| f).count() as u32,
        None => num_new,
    };

    let estimated_bytes: usize = symbols.iter().map(|s| s.as_bytes().len()).sum::<usize>() / 3 + 32;
    let mut payload = Vec::with_capacity(estimated_bytes);

    // 7.4.2.1.1 Symbol dictionary flags (2 bytes BE).
    // SDHUFF = 0, SDREFAGG = 0, SDTEMPLATE in bits 10..=11.
    let sd_flags: u16 = u16::from(params.template as u8) << 10;
    payload.extend_from_slice(&sd_flags.to_be_bytes());

    // 7.4.2.1.2 Symbol dictionary AT flags (SDAT).
    params.template.write_at_bytes(params.at_pixels, &mut payload);

    // 7.4.2.1.4 SDNUMEXSYMS and 7.4.2.1.5 SDNUMNEWSYMS.
    payload.extend_from_slice(&num_exported.to_be_bytes());
    payload.extend_from_slice(&num_new.to_be_bytes());

    let mut mq = MqEncoder::with_prefix(payload);
    let mut iadh = ArithIntEncoder::new();
    let mut iadw = ArithIntEncoder::new();
    let mut iaex = ArithIntEncoder::new();
    let mut gb_contexts = vec![ContextState::new(); params.template.context_count()];
    let gb_params = GenericRegionParams {
        template: params.template,
        tpgdon: false,
        at_pixels: params.at_pixels,
    };

    let mut hc_height: i32 = 0;
    let mut cursor = 0usize;
    while let Some(first) = symbols.get(cursor) {
        let h = first.height();
        let delta_h = (h as i32) - hc_height;
        iadh.encode(&mut mq, delta_h);
        hc_height = h as i32;

        let mut sym_width: i32 = 0;
        while let Some(sym) = symbols.get(cursor) {
            if sym.height() != h {
                break;
            }
            let delta_w = (sym.width() as i32) - sym_width;
            iadw.encode(&mut mq, delta_w);
            sym_width = sym.width() as i32;

            encode_generic_bitmap_into(&mut mq, &mut gb_contexts, sym, &gb_params);
            cursor += 1;
        }
        // End of height class.
        iadw.encode_oob(&mut mq);
    }

    // 6.5.10 Exported symbols run-length coding via IAEX.
    // Always begins with a run of `0` (non-exported) symbols!
    encode_export_flags(&mut mq, &mut iaex, symbols.len(), export_flags);

    mq.finish()
}

fn encode_export_flags(
    mq: &mut MqEncoder,
    iaex: &mut ArithIntEncoder,
    total_symbols: usize,
    export_flags: Option<&[bool]>,
) {
    if total_symbols == 0 {
        return;
    }
    match export_flags {
        None => {
            // Initial 0-run has length 0, followed by 1-run of all symbols.
            iaex.encode(mq, 0);
            iaex.encode(mq, total_symbols as i32);
        }
        Some(flags) => {
            let mut current_flag = false;
            let mut idx = 0usize;
            while idx < total_symbols {
                let mut run = 0i32;
                while idx < total_symbols {
                    let f = flags.get(idx).copied().unwrap_or(false);
                    if f != current_flag {
                        break;
                    }
                    run += 1;
                    idx += 1;
                }
                iaex.encode(mq, run);
                current_flag = !current_flag;
            }
        }
    }
}

/// Companion arithmetic symbol dictionary decoder used by internal verification tests.
#[cfg(test)]
pub(crate) fn decode_symbol_dict_payload(
    payload: &[u8],
) -> Result<Vec<BitImage>, crate::bitmap::BitmapError> {
    use crate::{arith_int::ArithIntDecoder, generic::decode_generic_bitmap_into, mq::MqDecoder};

    let [f0, f1, rest @ ..] = payload else {
        return Err(crate::bitmap::BitmapError::InvalidPbmHeader);
    };
    let sd_flags = u16::from_be_bytes([*f0, *f1]);
    let tpl_bits = (sd_flags >> 10) & 3;
    let template = match tpl_bits {
        0 => GenericTemplate::Template0,
        1 => GenericTemplate::Template1,
        2 => GenericTemplate::Template2,
        _ => GenericTemplate::Template3,
    };
    let at_bytes = template.at_pixel_count() * 2;
    let mut at_pixels = [(0i8, 0i8); 4];
    for i in 0..template.at_pixel_count() {
        let dx = rest.get(i * 2).copied().unwrap_or(0).cast_signed();
        let dy = rest.get(i * 2 + 1).copied().unwrap_or(0).cast_signed();
        if let Some(slot) = at_pixels.get_mut(i) {
            *slot = (dx, dy);
        }
    }
    let after_at = rest.get(at_bytes..).unwrap_or(&[]);
    let num_ex =
        after_at.get(0..4).and_then(|s| <[u8; 4]>::try_from(s).ok()).map_or(0, u32::from_be_bytes);
    let num_new =
        after_at.get(4..8).and_then(|s| <[u8; 4]>::try_from(s).ok()).map_or(0, u32::from_be_bytes);
    let arith = after_at.get(8..).unwrap_or(&[]);

    let mut mq = MqDecoder::new(arith);
    let mut iadh = ArithIntDecoder::new();
    let mut iadw = ArithIntDecoder::new();
    let mut iaex = ArithIntDecoder::new();
    let mut gb_ctx = vec![ContextState::new(); template.context_count()];
    let gb_params = GenericRegionParams { template, tpgdon: false, at_pixels };

    let mut new_syms = Vec::with_capacity(num_new as usize);
    let mut hc_height = 0i32;
    while (new_syms.len() as u32) < num_new {
        let Some(dh) = iadh.decode(&mut mq) else {
            break;
        };
        hc_height += dh;
        let mut sym_w = 0i32;
        while let Some(dw) = iadw.decode(&mut mq) {
            sym_w += dw;
            let bm = decode_generic_bitmap_into(
                &mut mq,
                &mut gb_ctx,
                sym_w as u32,
                hc_height as u32,
                &gb_params,
            )?;
            new_syms.push(bm);
        }
    }

    let mut exported = Vec::with_capacity(num_ex as usize);
    let mut idx = 0usize;
    let mut cur_flag = false;
    while idx < new_syms.len() {
        let Some(run) = iaex.decode(&mut mq) else {
            break;
        };
        for _ in 0..run {
            if cur_flag && let Some(sym) = new_syms.get(idx) {
                exported.push(sym.clone());
            }
            idx += 1;
        }
        cur_flag = !cur_flag;
    }
    Ok(exported)
}

#[cfg(test)]
mod tests {
    use super::{
        SymbolDictParams, decode_symbol_dict_payload, encode_sorted_symbol_dict, encode_symbol_dict,
    };
    use crate::{
        bitmap::{BitImage, BitmapError},
        generic::GenericTemplate,
    };

    fn make_glyph(w: u32, h: u32, seed: u32) -> Result<BitImage, BitmapError> {
        let mut g = BitImage::try_new(w, h)?;
        for y in 0..h {
            for x in 0..w {
                if ((x * 3 + y * 5 + seed) % 4) == 0 || x == 0 && y == 0 {
                    g.set_pixel(x, y, 1);
                }
            }
        }
        Ok(g)
    }

    #[test]
    fn symbol_dict_roundtrip_all_templates() -> Result<(), BitmapError> {
        let input = vec![
            make_glyph(11, 14, 1)?,
            make_glyph(7, 9, 2)?,
            make_glyph(12, 9, 3)?,
            make_glyph(7, 9, 4)?,
            make_glyph(1, 1, 5)?,
        ];
        for tpl in [
            GenericTemplate::Template0,
            GenericTemplate::Template1,
            GenericTemplate::Template2,
            GenericTemplate::Template3,
        ] {
            let encoded = encode_symbol_dict(&input, &SymbolDictParams::new(tpl));
            assert_eq!(encoded.exported_symbols.len(), 5);
            let decoded = decode_symbol_dict_payload(&encoded.payload)?;
            assert_eq!(decoded, encoded.exported_symbols, "mismatch for {tpl:?}");
            for (orig_idx, orig) in input.iter().enumerate() {
                let sym_id = encoded.index_to_symbol_id.get(orig_idx).copied().flatten();
                let mapped = sym_id.and_then(|id| decoded.get(id as usize));
                assert_eq!(mapped, Some(orig));
            }
        }
        Ok(())
    }

    #[test]
    fn symbol_dict_partial_export_flags() -> Result<(), BitmapError> {
        let sorted = vec![
            make_glyph(4, 6, 1)?,
            make_glyph(6, 6, 2)?,
            make_glyph(5, 8, 3)?,
            make_glyph(9, 8, 4)?,
        ];
        let flags = [false, true, false, true];
        let payload =
            encode_sorted_symbol_dict(&sorted, Some(&flags), &SymbolDictParams::default());
        let decoded = decode_symbol_dict_payload(&payload)?;
        assert_eq!(decoded.len(), 2);
        assert_eq!(decoded.first(), sorted.get(1));
        assert_eq!(decoded.get(1), sorted.get(3));
        Ok(())
    }
}
