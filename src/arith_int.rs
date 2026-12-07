//! ITU-T T.88 Annex A arithmetic integer encoders (`IA*`) and symbol ID encoder (`IAID`).

use crate::mq::{ContextState, MqEncoder};

/// Number of MQ contexts per Annex A.2 arithmetic integer coding procedure.
pub const ARITH_INT_CONTEXTS: usize = 512;

/// Stateful 512-context arithmetic integer encoder implementing ITU-T T.88 Annex A.2.
///
/// Separate instances are used for `IAAI`, `IADH`, `IADW`, `IADT`, `IAEX`, `IAFS`,
/// `IADS`, `IAIT`, `IARI`, `IARDW`, `IARDH`, `IARDX`, and `IARDY`.
#[derive(Debug, Clone)]
pub struct ArithIntEncoder {
    contexts: [ContextState; ARITH_INT_CONTEXTS],
}

impl Default for ArithIntEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl ArithIntEncoder {
    /// Creates a new zero-initialized 512-context integer encoder.
    #[must_use]
    pub const fn new() -> Self {
        Self { contexts: [ContextState::new(); ARITH_INT_CONTEXTS] }
    }

    /// Encodes a signed 32-bit integer onto `mq`.
    pub fn encode(&mut self, mq: &mut MqEncoder, value: i32) {
        let mut prev = 1usize;
        let sign = u8::from(value < 0);
        self.encode_bit(mq, &mut prev, sign);

        let mag = value.unsigned_abs();
        if mag < 4 {
            self.encode_bit(mq, &mut prev, 0);
            self.encode_bits(mq, &mut prev, mag, 2);
        } else if mag < 20 {
            self.encode_prefix_ones(mq, &mut prev, 1);
            self.encode_bit(mq, &mut prev, 0);
            self.encode_bits(mq, &mut prev, mag - 4, 4);
        } else if mag < 84 {
            self.encode_prefix_ones(mq, &mut prev, 2);
            self.encode_bit(mq, &mut prev, 0);
            self.encode_bits(mq, &mut prev, mag - 20, 6);
        } else if mag < 340 {
            self.encode_prefix_ones(mq, &mut prev, 3);
            self.encode_bit(mq, &mut prev, 0);
            self.encode_bits(mq, &mut prev, mag - 84, 8);
        } else if mag < 4436 {
            self.encode_prefix_ones(mq, &mut prev, 4);
            self.encode_bit(mq, &mut prev, 0);
            self.encode_bits(mq, &mut prev, mag - 340, 12);
        } else {
            self.encode_prefix_ones(mq, &mut prev, 5);
            self.encode_bits(mq, &mut prev, mag - 4436, 32);
        }
    }

    /// Encodes an out-of-band (`OOB`) marker (`S = 1`, `V = 0`) per Annex A.2.
    pub fn encode_oob(&mut self, mq: &mut MqEncoder) {
        let mut prev = 1usize;
        self.encode_bit(mq, &mut prev, 1);
        self.encode_bit(mq, &mut prev, 0);
        self.encode_bit(mq, &mut prev, 0);
        self.encode_bit(mq, &mut prev, 0);
    }

    /// Encodes `Some(value)` as an integer or `None` as `OOB`.
    #[inline]
    pub fn encode_opt(&mut self, mq: &mut MqEncoder, value: Option<i32>) {
        match value {
            Some(v) => self.encode(mq, v),
            None => self.encode_oob(mq),
        }
    }

    #[inline]
    fn encode_prefix_ones(&mut self, mq: &mut MqEncoder, prev: &mut usize, count: u8) {
        for _ in 0..count {
            self.encode_bit(mq, prev, 1);
        }
    }

    #[inline]
    fn encode_bits(&mut self, mq: &mut MqEncoder, prev: &mut usize, value: u32, num_bits: u8) {
        for shift in (0..num_bits).rev() {
            let bit = ((value >> shift) & 1) as u8;
            self.encode_bit(mq, prev, bit);
        }
    }

    #[inline]
    fn encode_bit(&mut self, mq: &mut MqEncoder, prev: &mut usize, bit: u8) {
        if let Some(cx) = self.contexts.get_mut(*prev & (ARITH_INT_CONTEXTS - 1)) {
            mq.encode(cx, bit);
        }
        *prev = advance_prev(*prev, bit);
    }
}

/// Complete bank of named Annex A.2 integer coders for symbol dictionary and text regions.
#[derive(Debug, Clone, Default)]
pub struct ArithIntBank {
    /// `IAAI`: aggregation instance count.
    pub iaai: ArithIntEncoder,
    /// `IADH`: height class delta height.
    pub iadh: ArithIntEncoder,
    /// `IADW`: delta width (supports `OOB`).
    pub iadw: ArithIntEncoder,
    /// `IADT`: strip delta T.
    pub iadt: ArithIntEncoder,
    /// `IAEX`: export run length.
    pub iaex: ArithIntEncoder,
    /// `IAFS`: first symbol S coordinate.
    pub iafs: ArithIntEncoder,
    /// `IADS`: subsequent symbol S coordinate delta (supports `OOB`).
    pub iads: ArithIntEncoder,
    /// `IAIT`: symbol instance T coordinate within strip.
    pub iait: ArithIntEncoder,
    /// `IARI`: symbol instance refinement flag.
    pub iari: ArithIntEncoder,
    /// `IARDW`: refinement delta width.
    pub iardw: ArithIntEncoder,
    /// `IARDH`: refinement delta height.
    pub iardh: ArithIntEncoder,
    /// `IARDX`: refinement X offset.
    pub iardx: ArithIntEncoder,
    /// `IARDY`: refinement Y offset.
    pub iardy: ArithIntEncoder,
}

impl ArithIntBank {
    /// Creates a fresh zero-initialized bank of all 13 Annex A.2 encoders.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

/// Computes `SBSYMCODELEN = ceil(log2(num_symbols))` per ITU-T T.88 Clause 6.4.10 / 6.5.8.2.3.
///
/// Returns `0` when `num_symbols <= 1`.
#[inline]
#[must_use]
pub const fn symbol_code_len(num_symbols: u32) -> u8 {
    if num_symbols <= 1 { 0 } else { (32 - (num_symbols - 1).leading_zeros()) as u8 }
}

/// Fixed-length binary prefix-tree encoder (`IAID`) per ITU-T T.88 Annex A.3.
#[derive(Debug, Clone)]
pub struct IaIdEncoder {
    code_len: u8,
    contexts: Vec<ContextState>,
}

impl IaIdEncoder {
    /// Creates an `IAID` encoder for `code_len` bits (`2^code_len` contexts).
    ///
    /// Clamps `code_len` to at most `24` to guard against excessive allocation.
    #[must_use]
    pub fn with_code_len(code_len: u8) -> Self {
        let clamped = code_len.min(24);
        let size = 1usize << clamped;
        Self { code_len: clamped, contexts: vec![ContextState::new(); size] }
    }

    /// Creates an `IAID` encoder sized for `num_symbols` dictionary entries.
    #[must_use]
    pub fn for_symbol_count(num_symbols: u32) -> Self {
        Self::with_code_len(symbol_code_len(num_symbols))
    }

    /// Returns the fixed bit length `SBSYMCODELEN`.
    #[inline]
    #[must_use]
    pub const fn code_len(&self) -> u8 {
        self.code_len
    }

    /// Encodes `symbol_id` (using its low `code_len` bits, MSB first).
    pub fn encode(&mut self, mq: &mut MqEncoder, symbol_id: u32) {
        let mut prev = 1usize;
        for shift in (0..self.code_len).rev() {
            let bit = ((symbol_id >> shift) & 1) as u8;
            if let Some(cx) = self.contexts.get_mut(prev) {
                mq.encode(cx, bit);
            }
            prev = (prev << 1) | usize::from(bit);
        }
    }
}

#[inline]
const fn advance_prev(prev: usize, bit: u8) -> usize {
    let shifted = (prev << 1) | (bit as usize);
    if prev < 256 { shifted } else { (shifted & 511) | 256 }
}

/// Companion Annex A.2 arithmetic integer decoder used for verification tests.
#[cfg(test)]
#[derive(Debug, Clone)]
pub(crate) struct ArithIntDecoder {
    contexts: Box<[ContextState; ARITH_INT_CONTEXTS]>,
}

#[cfg(test)]
impl ArithIntDecoder {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self { contexts: Box::new([ContextState::new(); ARITH_INT_CONTEXTS]) }
    }

    /// Decodes an integer (`Some(v)`) or `OOB` (`None`) per Table A.1.
    pub(crate) fn decode(&mut self, mq: &mut crate::mq::MqDecoder<'_>) -> Option<i32> {
        let mut prev = 1usize;
        let sign = self.decode_bit(mq, &mut prev);
        let mag: u32 = if self.decode_bit(mq, &mut prev) == 0 {
            self.decode_bits(mq, &mut prev, 2)
        } else if self.decode_bit(mq, &mut prev) == 0 {
            self.decode_bits(mq, &mut prev, 4) + 4
        } else if self.decode_bit(mq, &mut prev) == 0 {
            self.decode_bits(mq, &mut prev, 6) + 20
        } else if self.decode_bit(mq, &mut prev) == 0 {
            self.decode_bits(mq, &mut prev, 8) + 84
        } else if self.decode_bit(mq, &mut prev) == 0 {
            self.decode_bits(mq, &mut prev, 12) + 340
        } else {
            self.decode_bits(mq, &mut prev, 32).wrapping_add(4436)
        };

        if sign == 1 && mag == 0 {
            None
        } else if sign == 1 {
            Some(0i32.wrapping_sub(mag.cast_signed()))
        } else {
            Some(mag.cast_signed())
        }
    }

    fn decode_bits(
        &mut self,
        mq: &mut crate::mq::MqDecoder<'_>,
        prev: &mut usize,
        count: u8,
    ) -> u32 {
        let mut acc = 0u32;
        for _ in 0..count {
            acc = (acc << 1) | u32::from(self.decode_bit(mq, prev));
        }
        acc
    }

    fn decode_bit(&mut self, mq: &mut crate::mq::MqDecoder<'_>, prev: &mut usize) -> u8 {
        let bit = self.contexts.get_mut(*prev).map_or(0, |cx| mq.decode(cx));
        *prev = advance_prev(*prev, bit);
        bit
    }
}

/// Companion Annex A.3 `IAID` decoder used for verification tests.
#[cfg(test)]
#[derive(Debug, Clone)]
pub(crate) struct IaIdDecoder {
    code_len: u8,
    contexts: Vec<ContextState>,
}

#[cfg(test)]
impl IaIdDecoder {
    #[must_use]
    pub(crate) fn with_code_len(code_len: u8) -> Self {
        let clamped = code_len.min(24);
        Self { code_len: clamped, contexts: vec![ContextState::new(); 1usize << clamped] }
    }

    pub(crate) fn decode(&mut self, mq: &mut crate::mq::MqDecoder<'_>) -> u32 {
        let mut prev = 1usize;
        for _ in 0..self.code_len {
            let bit = self.contexts.get_mut(prev).map_or(0, |cx| mq.decode(cx));
            prev = (prev << 1) | usize::from(bit);
        }
        (prev - (1usize << self.code_len)) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ArithIntBank, ArithIntDecoder, ArithIntEncoder, IaIdDecoder, IaIdEncoder, symbol_code_len,
    };
    use crate::mq::{MqDecoder, MqEncoder};

    #[test]
    fn symbol_code_len_boundaries() {
        assert_eq!(symbol_code_len(0), 0);
        assert_eq!(symbol_code_len(1), 0);
        assert_eq!(symbol_code_len(2), 1);
        assert_eq!(symbol_code_len(3), 2);
        assert_eq!(symbol_code_len(4), 2);
        assert_eq!(symbol_code_len(5), 3);
        assert_eq!(symbol_code_len(16), 4);
        assert_eq!(symbol_code_len(17), 5);
        assert_eq!(symbol_code_len(300), 9);
    }

    #[test]
    fn arith_int_all_range_boundaries_and_oob() {
        let boundaries: [Option<i32>; 28] = [
            Some(0),
            None, // OOB
            Some(1),
            Some(-1),
            Some(3),
            Some(-3),
            Some(4),
            Some(-4),
            Some(19),
            Some(-19),
            Some(20),
            Some(-20),
            Some(83),
            Some(-83),
            Some(84),
            Some(-84),
            Some(339),
            Some(-339),
            Some(340),
            Some(-340),
            Some(4435),
            Some(-4435),
            Some(4436),
            Some(-4436),
            Some(i32::MAX),
            Some(i32::MIN + 1),
            Some(i32::MIN),
            None,
        ];

        let mut mq = MqEncoder::new();
        let mut enc = ArithIntEncoder::new();
        for &val in &boundaries {
            enc.encode_opt(&mut mq, val);
        }
        let bytes = mq.finish();

        let mut dmq = MqDecoder::new(&bytes);
        let mut dec = ArithIntDecoder::new();
        for (i, &expected) in boundaries.iter().enumerate() {
            assert_eq!(dec.decode(&mut dmq), expected, "mismatch at index {i}");
        }
    }

    #[test]
    fn arith_int_full_range_minus_5000_to_5000() {
        let range = if cfg!(miri) { -128..=128 } else { -5000..=5000 };
        let mut values = Vec::with_capacity(if cfg!(miri) { 300 } else { 10_200 });
        for v in range {
            values.push(Some(v));
            if v % 97 == 0 {
                values.push(None);
            }
        }
        if cfg!(miri) {
            for extra in [-4436, -340, -339, 339, 340, 4435, 4436, 5000, -5000] {
                values.push(Some(extra));
            }
        }

        let mut mq = MqEncoder::new();
        let mut enc = ArithIntEncoder::new();
        for &v in &values {
            enc.encode_opt(&mut mq, v);
        }
        let bytes = mq.finish();

        let mut dmq = MqDecoder::new(&bytes);
        let mut dec = ArithIntDecoder::new();
        for &expected in &values {
            assert_eq!(dec.decode(&mut dmq), expected);
        }
    }

    #[test]
    fn iaid_roundtrip_multiple_dictionary_sizes() {
        let mut seed = 0x1234_5678_9ABC_DEF0u64;
        let mut next_u32 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u32
        };

        let samples = if cfg!(miri) { 32usize } else { 500usize };
        for num_symbols in [1u32, 2, 3, 16, 300] {
            let mut ids = Vec::with_capacity(samples);
            for _ in 0..samples {
                ids.push(next_u32() % num_symbols);
            }

            let mut mq = MqEncoder::new();
            let mut enc = IaIdEncoder::for_symbol_count(num_symbols);
            for &id in &ids {
                enc.encode(&mut mq, id);
            }
            let bytes = mq.finish();

            let mut dmq = MqDecoder::new(&bytes);
            let mut dec = IaIdDecoder::with_code_len(enc.code_len());
            for (i, &expected) in ids.iter().enumerate() {
                assert_eq!(dec.decode(&mut dmq), expected, "num_symbols={num_symbols} idx={i}");
            }
        }
    }

    #[test]
    fn interleaved_bank_and_iaid_shared_mq() {
        let mut mq = MqEncoder::new();
        let mut bank = ArithIntBank::new();
        let mut iaid = IaIdEncoder::for_symbol_count(19);

        bank.iadh.encode(&mut mq, 12);
        bank.iadw.encode(&mut mq, 8);
        bank.iadw.encode_oob(&mut mq);
        bank.iaex.encode(&mut mq, 0);
        bank.iaex.encode(&mut mq, 1);
        bank.iafs.encode(&mut mq, 42);
        bank.iads.encode(&mut mq, -3);
        bank.iads.encode_oob(&mut mq);
        bank.iait.encode(&mut mq, 2);
        bank.iari.encode(&mut mq, 1);
        bank.iardw.encode(&mut mq, -1);
        bank.iardh.encode(&mut mq, 1);
        bank.iardx.encode(&mut mq, -1);
        bank.iardy.encode(&mut mq, 0);
        bank.iaai.encode_oob(&mut mq);
        iaid.encode(&mut mq, 17);
        let bytes = mq.finish();

        let mut dmq = MqDecoder::new(&bytes);
        let mut d_iadh = ArithIntDecoder::new();
        let mut d_iadw = ArithIntDecoder::new();
        let mut d_iaex = ArithIntDecoder::new();
        let mut d_iafs = ArithIntDecoder::new();
        let mut d_iads = ArithIntDecoder::new();
        let mut d_iait = ArithIntDecoder::new();
        let mut d_iari = ArithIntDecoder::new();
        let mut d_iardw = ArithIntDecoder::new();
        let mut d_iardh = ArithIntDecoder::new();
        let mut d_iardx = ArithIntDecoder::new();
        let mut d_iardy = ArithIntDecoder::new();
        let mut d_iaai = ArithIntDecoder::new();
        let mut d_iaid = IaIdDecoder::with_code_len(iaid.code_len());

        assert_eq!(d_iadh.decode(&mut dmq), Some(12));
        assert_eq!(d_iadw.decode(&mut dmq), Some(8));
        assert_eq!(d_iadw.decode(&mut dmq), None);
        assert_eq!(d_iaex.decode(&mut dmq), Some(0));
        assert_eq!(d_iaex.decode(&mut dmq), Some(1));
        assert_eq!(d_iafs.decode(&mut dmq), Some(42));
        assert_eq!(d_iads.decode(&mut dmq), Some(-3));
        assert_eq!(d_iads.decode(&mut dmq), None);
        assert_eq!(d_iait.decode(&mut dmq), Some(2));
        assert_eq!(d_iari.decode(&mut dmq), Some(1));
        assert_eq!(d_iardw.decode(&mut dmq), Some(-1));
        assert_eq!(d_iardh.decode(&mut dmq), Some(1));
        assert_eq!(d_iardx.decode(&mut dmq), Some(-1));
        assert_eq!(d_iardy.decode(&mut dmq), Some(0));
        assert_eq!(d_iaai.decode(&mut dmq), None);
        assert_eq!(d_iaid.decode(&mut dmq), 17);
    }
}
