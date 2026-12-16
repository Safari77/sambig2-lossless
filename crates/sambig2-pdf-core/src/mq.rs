//! ITU-T T.88 Annex E (MQ) binary arithmetic coder.
//!
//! Implements the exact 47-entry `Qe` probability-estimation state table
//! (Table E.1), `INITENC`, `ENCODE`, `CODEMPS`, `CODELPS`, `RENORME`,
//! `BYTEOUT` (with `0xFF` bit-stuffing and carry propagation), and `FLUSH`
//! (`SETBITS` plus trailing `0xFF 0xAC` termination).

/// Single entry in the ITU-T T.88 Table E.1 probability estimation table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct QeEntry {
    qe: u32,
    nmps: u8,
    nlps: u8,
    switch: bool,
}

#[cfg(test)]
const DEFAULT_QE: QeEntry = QeEntry { qe: 0x5601, nmps: 1, nlps: 1, switch: true };

/// Exact 47-state `Qe` table from ITU-T T.88 Table E.1.
const QE_TABLE: [QeEntry; 47] = [
    QeEntry { qe: 0x5601, nmps: 1, nlps: 1, switch: true }, // 0
    QeEntry { qe: 0x3401, nmps: 2, nlps: 6, switch: false }, // 1
    QeEntry { qe: 0x1801, nmps: 3, nlps: 9, switch: false }, // 2
    QeEntry { qe: 0x0AC1, nmps: 4, nlps: 12, switch: false }, // 3
    QeEntry { qe: 0x0521, nmps: 5, nlps: 29, switch: false }, // 4
    QeEntry { qe: 0x0221, nmps: 38, nlps: 33, switch: false }, // 5
    QeEntry { qe: 0x5601, nmps: 7, nlps: 6, switch: true }, // 6
    QeEntry { qe: 0x5401, nmps: 8, nlps: 14, switch: false }, // 7
    QeEntry { qe: 0x4801, nmps: 9, nlps: 14, switch: false }, // 8
    QeEntry { qe: 0x3801, nmps: 10, nlps: 14, switch: false }, // 9
    QeEntry { qe: 0x3001, nmps: 11, nlps: 17, switch: false }, // 10
    QeEntry { qe: 0x2401, nmps: 12, nlps: 18, switch: false }, // 11
    QeEntry { qe: 0x1C01, nmps: 13, nlps: 20, switch: false }, // 12
    QeEntry { qe: 0x1601, nmps: 29, nlps: 21, switch: false }, // 13
    QeEntry { qe: 0x5601, nmps: 15, nlps: 14, switch: true }, // 14
    QeEntry { qe: 0x5401, nmps: 16, nlps: 14, switch: false }, // 15
    QeEntry { qe: 0x5101, nmps: 17, nlps: 15, switch: false }, // 16
    QeEntry { qe: 0x4801, nmps: 18, nlps: 16, switch: false }, // 17
    QeEntry { qe: 0x3801, nmps: 19, nlps: 17, switch: false }, // 18
    QeEntry { qe: 0x3401, nmps: 20, nlps: 18, switch: false }, // 19
    QeEntry { qe: 0x3001, nmps: 21, nlps: 19, switch: false }, // 20
    QeEntry { qe: 0x2801, nmps: 22, nlps: 19, switch: false }, // 21
    QeEntry { qe: 0x2401, nmps: 23, nlps: 20, switch: false }, // 22
    QeEntry { qe: 0x2201, nmps: 24, nlps: 21, switch: false }, // 23
    QeEntry { qe: 0x1C01, nmps: 25, nlps: 22, switch: false }, // 24
    QeEntry { qe: 0x1801, nmps: 26, nlps: 23, switch: false }, // 25
    QeEntry { qe: 0x1601, nmps: 27, nlps: 24, switch: false }, // 26
    QeEntry { qe: 0x1401, nmps: 28, nlps: 25, switch: false }, // 27
    QeEntry { qe: 0x1201, nmps: 29, nlps: 26, switch: false }, // 28
    QeEntry { qe: 0x1101, nmps: 30, nlps: 27, switch: false }, // 29
    QeEntry { qe: 0x0AC1, nmps: 31, nlps: 28, switch: false }, // 30
    QeEntry { qe: 0x09C1, nmps: 32, nlps: 29, switch: false }, // 31
    QeEntry { qe: 0x08A1, nmps: 33, nlps: 30, switch: false }, // 32
    QeEntry { qe: 0x0521, nmps: 34, nlps: 31, switch: false }, // 33
    QeEntry { qe: 0x0441, nmps: 35, nlps: 32, switch: false }, // 34
    QeEntry { qe: 0x02A1, nmps: 36, nlps: 33, switch: false }, // 35
    QeEntry { qe: 0x0221, nmps: 37, nlps: 34, switch: false }, // 36
    QeEntry { qe: 0x0141, nmps: 38, nlps: 35, switch: false }, // 37
    QeEntry { qe: 0x0111, nmps: 39, nlps: 36, switch: false }, // 38
    QeEntry { qe: 0x0085, nmps: 40, nlps: 37, switch: false }, // 39
    QeEntry { qe: 0x0049, nmps: 41, nlps: 38, switch: false }, // 40
    QeEntry { qe: 0x0025, nmps: 42, nlps: 39, switch: false }, // 41
    QeEntry { qe: 0x0015, nmps: 43, nlps: 40, switch: false }, // 42
    QeEntry { qe: 0x0009, nmps: 44, nlps: 41, switch: false }, // 43
    QeEntry { qe: 0x0005, nmps: 45, nlps: 42, switch: false }, // 44
    QeEntry { qe: 0x0001, nmps: 45, nlps: 43, switch: false }, // 45
    QeEntry { qe: 0x5601, nmps: 46, nlps: 46, switch: false }, // 46
];

#[expect(
    clippy::indexing_slicing,
    reason = "compile-time constant table initialization with proven in-bounds indices 0..47"
)]
const QE_BY_STATE: [u16; 256] = {
    let mut table = [0x5601u16; 256];
    let mut i = 0usize;
    while i < 47 {
        let qe = QE_TABLE[i].qe as u16;
        table[i * 2] = qe;
        table[i * 2 + 1] = qe;
        i += 1;
    }
    table
};

#[expect(
    clippy::indexing_slicing,
    reason = "compile-time constant table initialization with proven in-bounds indices 0..47"
)]
const NEXT_STATE: [u8; 512] = {
    let mut table = [2u8; 512];
    let mut i = 0usize;
    while i < 47 {
        let nmps = QE_TABLE[i].nmps << 1;
        let nlps = QE_TABLE[i].nlps << 1;
        let sw = QE_TABLE[i].switch as u8;
        // Interleaved layout: index = (state << 1) | is_lps.
        let s0 = i * 2;
        let s1 = s0 + 1;
        table[s0 * 2] = nmps;
        table[s0 * 2 + 1] = nlps | sw;
        table[s1 * 2] = nmps | 1;
        table[s1 * 2 + 1] = nlps | (1 ^ sw);
        i += 1;
    }
    table
};

#[cfg(test)]
#[inline]
fn qe_entry(index: u8) -> QeEntry {
    QE_TABLE.get(usize::from(index)).copied().unwrap_or(DEFAULT_QE)
}

/// Compact 1-byte adaptive context state storing Table E.1 index (bits 1..=6) and MPS (bit 0).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ContextState(u8);

impl ContextState {
    /// Creates an initial context (`I(CX) = 0`, `MPS(CX) = 0`).
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self(0)
    }

    /// Returns the Table E.1 state index (`0..=46`).
    #[inline]
    #[must_use]
    pub const fn index(self) -> u8 {
        self.0 >> 1
    }

    /// Returns the most probable symbol (`0` or `1`).
    #[inline]
    #[must_use]
    pub const fn mps(self) -> u8 {
        self.0 & 1
    }

    #[cfg(test)]
    #[inline]
    const fn set(&mut self, index: u8, mps: u8) {
        self.0 = (index << 1) | (mps & 1);
    }
}

/// ITU-T T.88 Annex E MQ arithmetic encoder.
#[derive(Debug, Clone)]
pub struct MqEncoder {
    a: u32,
    c: u32,
    ct: u8,
    b: u8,
    has_b: bool,
    out: Vec<u8>,
    byte_limit: usize,
}

impl Default for MqEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl MqEncoder {
    /// Creates a new encoder initialized per `INITENC` (Figure E.19).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            a: 0x8000,
            c: 0,
            ct: 12,
            b: 0,
            has_b: false,
            out: Vec::new(),
            byte_limit: usize::MAX,
        }
    }

    /// Creates a new encoder with preallocated output capacity.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            a: 0x8000,
            c: 0,
            ct: 12,
            b: 0,
            has_b: false,
            out: Vec::with_capacity(capacity),
            byte_limit: usize::MAX,
        }
    }

    /// Creates a new encoder appending its arithmetic payload directly onto an existing prefix buffer.
    #[inline]
    #[must_use]
    pub(crate) fn with_prefix(out: Vec<u8>) -> Self {
        Self { a: 0x8000, c: 0, ct: 12, b: 0, has_b: false, out, byte_limit: usize::MAX }
    }

    /// Creates a new encoder appending onto `out` with an early-abort output byte threshold.
    ///
    /// Once `out.len() >= byte_limit`, [`Self::is_over_limit`] returns `true` so callers can
    /// stop encoding candidates that cannot beat an existing smaller encoding.
    #[inline]
    #[must_use]
    pub(crate) fn with_prefix_and_limit(out: Vec<u8>, byte_limit: usize) -> Self {
        Self { a: 0x8000, c: 0, ct: 12, b: 0, has_b: false, out, byte_limit }
    }

    /// Returns `true` once the accumulated output buffer has reached or exceeded `byte_limit`.
    #[inline]
    #[must_use]
    pub(crate) const fn is_over_limit(&self) -> bool {
        self.out.len() >= self.byte_limit
    }

    /// Encodes a single binary decision `bit` (`0` or `1`) under context `cx`.
    #[inline]
    pub fn encode(&mut self, cx: &mut ContextState, bit: u8) {
        let state = cx.0;
        let qe = u32::from(QE_BY_STATE.get(usize::from(state)).copied().unwrap_or(0x5601));
        let old_a = self.a;
        let a = old_a - qe;
        let is_lps = (bit ^ state) & 1;
        if is_lps == 0 && (a & 0x8000) != 0 {
            self.a = a;
            self.c += qe;
            return;
        }
        let use_qe = (old_a < (qe << 1)) ^ (is_lps != 0);
        self.a = if use_qe { qe } else { a };
        self.c += if use_qe { 0 } else { qe };
        let next_idx = (usize::from(state) << 1) | usize::from(is_lps);
        cx.0 = NEXT_STATE.get(next_idx).copied().unwrap_or(2);
        self.renorme();
    }

    /// Encodes `count` consecutive `0` bits under `cx`, collapsing non-renormalizing
    /// MPS streaks into a single interval update.
    #[inline]
    pub(crate) fn encode_zeros(&mut self, cx: &mut ContextState, mut count: u32) {
        let state = cx.0;
        if (state & 1) == 0 {
            let qe = u32::from(QE_BY_STATE.get(usize::from(state)).copied().unwrap_or(0x5601));
            let room = self.a - 0x8000;
            let total = u64::from(qe) * u64::from(count);
            if total <= u64::from(room) {
                let delta = total as u32;
                self.a -= delta;
                self.c += delta;
                return;
            }
        }
        self.encode_zeros_slow(cx, &mut count);
    }

    #[cold]
    #[inline(never)]
    fn encode_zeros_slow(&mut self, cx: &mut ContextState, count: &mut u32) {
        let mut remaining = *count;
        while remaining > 0 {
            let state = cx.0;
            if (state & 1) == 0 {
                let qe = u32::from(QE_BY_STATE.get(usize::from(state)).copied().unwrap_or(0x5601));
                let room = self.a - 0x8000;
                if room >= qe {
                    let step = (room / qe).min(remaining);
                    let delta = step * qe;
                    self.a -= delta;
                    self.c += delta;
                    remaining -= step;
                    if remaining == 0 {
                        *count = 0;
                        return;
                    }
                }
            }
            self.encode(cx, 0);
            remaining -= 1;
        }
        *count = 0;
    }

    /// `RENORME` (Figure E.6), shifting multiple bits per step via `leading_zeros`.
    #[inline]
    fn renorme(&mut self) {
        let shift = (self.a.leading_zeros() - 16) as u8;
        self.a <<= shift;
        if shift < self.ct {
            self.c <<= shift;
            self.ct -= shift;
        } else {
            self.renorme_slow(shift);
        }
    }

    #[cold]
    #[inline(never)]
    fn renorme_slow(&mut self, mut shift: u8) {
        while shift >= self.ct {
            let ct = self.ct;
            self.c <<= ct;
            shift -= ct;
            self.byte_out();
        }
        self.c <<= shift;
        self.ct -= shift;
    }

    /// `BYTEOUT` (Figure E.7) with `0xFF` bit-stuffing and carry propagation.
    #[cold]
    #[inline(never)]
    fn byte_out(&mut self) {
        if self.b == 0xFF {
            self.emit_stuffed();
            return;
        }
        if (self.c & 0x0800_0000) != 0 {
            self.b = self.b.wrapping_add(1);
            if self.b == 0xFF {
                self.c &= 0x07FF_FFFF;
                self.emit_stuffed();
                return;
            }
        }
        if self.has_b {
            self.out.push(self.b);
        }
        self.b = ((self.c >> 19) & 0xFF) as u8;
        self.c &= 0x0007_FFFF;
        self.ct = 8;
        self.has_b = true;
    }

    #[inline]
    fn emit_stuffed(&mut self) {
        if self.has_b {
            self.out.push(self.b);
        }
        self.b = ((self.c >> 20) & 0xFF) as u8;
        self.c &= 0x000F_FFFF;
        self.ct = 7;
        self.has_b = true;
    }

    /// `SETBITS` (Figure E.9).
    #[inline]
    fn set_bits(&mut self) {
        let temp_c = self.c + self.a;
        self.c |= 0x0000_FFFF;
        if self.c >= temp_c {
            self.c -= 0x0000_8000;
        }
    }

    /// Runs `FLUSH` (Figure E.8), removes any dangling trailing `0xFF`, and appends `0xFF 0xAC`.
    #[must_use]
    pub fn finish(mut self) -> Vec<u8> {
        self.set_bits();
        self.c <<= self.ct;
        self.byte_out();
        self.c <<= self.ct;
        self.byte_out();
        if self.has_b && self.b != 0xFF {
            self.out.push(self.b);
        }
        self.out.push(0xFF);
        self.out.push(0xAC);
        self.out
    }

    /// Returns the number of committed bytes emitted so far (before `FLUSH`).
    #[inline]
    #[must_use]
    pub fn bytes_written(&self) -> usize {
        self.out.len() + usize::from(self.has_b)
    }
}

/// Companion ITU-T T.88 Annex E MQ arithmetic decoder used for verification tests.
#[cfg(test)]
#[derive(Debug, Clone)]
pub(crate) struct MqDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    a: u32,
    c: u32,
    ct: u8,
}

#[cfg(test)]
impl<'a> MqDecoder<'a> {
    /// Initializes decoder state per `INITDEC` (Figure E.15).
    #[must_use]
    pub(crate) fn new(data: &'a [u8]) -> Self {
        let first = data.first().copied().unwrap_or(0xFF);
        let mut dec = Self { data, pos: 0, a: 0x8000, c: u32::from(first) << 16, ct: 0 };
        dec.byte_in();
        dec.c <<= 7;
        dec.ct = dec.ct.saturating_sub(7);
        dec
    }

    /// Decodes one binary decision under context `cx` (`DECODE`, Figure E.12).
    pub(crate) fn decode(&mut self, cx: &mut ContextState) -> u8 {
        let entry = qe_entry(cx.index());
        self.a -= entry.qe;
        let c_high = self.c >> 16;
        if c_high < entry.qe {
            let d = self.lps_exchange(cx, entry);
            self.renormd();
            d
        } else {
            self.c -= entry.qe << 16;
            if (self.a & 0x8000) == 0 {
                let d = self.mps_exchange(cx, entry);
                self.renormd();
                d
            } else {
                cx.mps()
            }
        }
    }

    fn mps_exchange(&mut self, cx: &mut ContextState, entry: QeEntry) -> u8 {
        if self.a < entry.qe {
            let d = 1 - cx.mps();
            let next_mps = cx.mps() ^ u8::from(entry.switch);
            cx.set(entry.nlps, next_mps);
            d
        } else {
            let d = cx.mps();
            cx.set(entry.nmps, cx.mps());
            d
        }
    }

    fn lps_exchange(&mut self, cx: &mut ContextState, entry: QeEntry) -> u8 {
        if self.a < entry.qe {
            self.a = entry.qe;
            let d = cx.mps();
            cx.set(entry.nmps, cx.mps());
            d
        } else {
            self.a = entry.qe;
            let d = 1 - cx.mps();
            let next_mps = cx.mps() ^ u8::from(entry.switch);
            cx.set(entry.nlps, next_mps);
            d
        }
    }

    fn renormd(&mut self) {
        while (self.a & 0x8000) == 0 {
            if self.ct == 0 {
                self.byte_in();
            }
            self.a <<= 1;
            self.c <<= 1;
            self.ct -= 1;
        }
    }

    /// `BYTEIN` (Figure E.18).
    fn byte_in(&mut self) {
        let b = self.data.get(self.pos).copied().unwrap_or(0xFF);
        let b1 = self.data.get(self.pos + 1).copied().unwrap_or(0xFF);
        if b == 0xFF {
            if b1 > 0x8F {
                self.c += 0xFF00;
                self.ct = 8;
            } else {
                self.pos += 1;
                self.c += u32::from(b1) << 9;
                self.ct = 7;
            }
        } else {
            self.pos += 1;
            let next = self.data.get(self.pos).copied().unwrap_or(0xFF);
            self.c += u32::from(next) << 8;
            self.ct = 8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{ContextState, MqDecoder, MqEncoder};

    /// ITU-T T.88 Annex H.2 normative arithmetic coding test sequence.
    #[test]
    fn annex_h2_test_vector_matches_byte_for_byte() {
        let input: [u8; 32] = [
            0x00, 0x02, 0x00, 0x51, 0x00, 0x00, 0x00, 0xC0, 0x03, 0x52, 0x87, 0x2A, 0xAA, 0xAA,
            0xAA, 0xAA, 0x82, 0xC0, 0x20, 0x00, 0xFC, 0xD7, 0x9E, 0xF6, 0xBF, 0x7F, 0xED, 0x90,
            0x4F, 0x46, 0xA3, 0xBF,
        ];
        let expected: [u8; 30] = [
            0x84, 0xC7, 0x3B, 0xFC, 0xE1, 0xA1, 0x43, 0x04, 0x02, 0x20, 0x00, 0x00, 0x41, 0x0D,
            0xBB, 0x86, 0xF4, 0x31, 0x7F, 0xFF, 0x88, 0xFF, 0x37, 0x47, 0x1A, 0xDB, 0x6A, 0xDF,
            0xFF, 0xAC,
        ];

        let mut enc = MqEncoder::new();
        let mut enc_cx = ContextState::new();
        for &byte in &input {
            for shift in (0..8).rev() {
                enc.encode(&mut enc_cx, (byte >> shift) & 1);
            }
        }
        let encoded = enc.finish();
        assert_eq!(encoded.as_slice(), expected.as_slice());

        let mut dec = MqDecoder::new(&encoded);
        let mut dec_cx = ContextState::new();
        let mut decoded = [0u8; 32];
        for dst in &mut decoded {
            let mut byte = 0u8;
            for shift in (0..8).rev() {
                byte |= dec.decode(&mut dec_cx) << shift;
            }
            *dst = byte;
        }
        assert_eq!(decoded, input);
    }

    #[test]
    fn roundtrip_skewed_and_random_sequences() {
        // Deterministic xorshift64 generator (zero external dependencies).
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next_u64 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        let thresholds: &[u64] =
            if cfg!(miri) { &[0, 64, 128, 255] } else { &[0, 1, 8, 64, 128, 192, 247, 255, 256] };
        let lengths: &[usize] =
            if cfg!(miri) { &[1, 7, 15, 64] } else { &[1, 2, 7, 8, 15, 64, 513, 4096] };
        for &threshold in thresholds {
            for &len in lengths {
                let mut bits = Vec::with_capacity(len);
                let mut ctx_ids = Vec::with_capacity(len);
                for _ in 0..len {
                    let r = next_u64();
                    bits.push(u8::from((r & 0xFF) < threshold));
                    ctx_ids.push(((r >> 8) & 7) as usize);
                }

                let mut enc = MqEncoder::new();
                let mut enc_ctx = [ContextState::new(); 8];
                for (&b, &cid) in bits.iter().zip(ctx_ids.iter()) {
                    if let Some(cx) = enc_ctx.get_mut(cid) {
                        enc.encode(cx, b);
                    }
                }
                let bytes = enc.finish();

                // Verify bit-stuffing invariant: no 0xFF followed by > 0x7F before final marker.
                let body = bytes.get(..bytes.len().saturating_sub(2)).unwrap_or(&[]);
                for pair in body.windows(2) {
                    if let [a, b] = pair
                        && *a == 0xFF
                    {
                        assert!(*b <= 0x7F, "invalid unstuffed byte after 0xFF: {b:#04x}");
                    }
                }

                let mut dec = MqDecoder::new(&bytes);
                let mut dec_ctx = [ContextState::new(); 8];
                for (i, (&expected_bit, &cid)) in bits.iter().zip(ctx_ids.iter()).enumerate() {
                    if let Some(cx) = dec_ctx.get_mut(cid) {
                        let actual = dec.decode(cx);
                        assert_eq!(
                            actual, expected_bit,
                            "mismatch at bit {i} (len={len}, threshold={threshold})"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn roundtrip_carry_stress_all_ones_and_alternating() {
        for pattern in [0u8, 1u8, 2u8] {
            let mut enc = MqEncoder::new();
            let mut cx = ContextState::new();
            let len = if cfg!(miri) { 256usize } else { 8192usize };
            for i in 0..len {
                let bit = match pattern {
                    0 => 0,
                    1 => 1,
                    _ => (i & 1) as u8,
                };
                enc.encode(&mut cx, bit);
            }
            let bytes = enc.finish();
            let mut dec = MqDecoder::new(&bytes);
            let mut dcx = ContextState::new();
            for i in 0..len {
                let expected = match pattern {
                    0 => 0,
                    1 => 1,
                    _ => (i & 1) as u8,
                };
                assert_eq!(dec.decode(&mut dcx), expected, "pattern={pattern} i={i}");
            }
        }
    }
}
