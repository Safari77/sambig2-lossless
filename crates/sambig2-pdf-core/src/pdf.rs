//! Pure-Rust PDF/A-2b (PDF 1.7 / ISO 19005-2) writer embedding lossless JBIG2 pages
//! (`/Filter /JBIG2Decode`).
//!
//! Uses `pdf_writer` and `xmp_writer` to emit a self-contained single- or multi-page archival
//! PDF/A-2b document with:
//! - Automatic exact stream `/Length` framing (ISO 19005-2 Clause 6.1.7),
//! - Calibrated `CalGray` color space on 1-bit JBIG2 image `XObject`s so no embedded ICC
//!   `OutputIntent` is required (ISO 19005-2 Clause 6.2.4),
//! - Uncompressed XMP metadata stream declaring `pdfaid:part=2` and `pdfaid:conformance=B`
//!   (ISO 19005-2 Clause 6.6.2),
//! - Synchronized `/Info` dictionary and XMP metadata fields (title, author, creator, producer,
//!   creation timestamp, modification timestamp),
//! - Deterministic 16-byte trailer `/ID` digest (ISO 19005-2 Clause 6.1.3), and
//! - Shared `/JBIG2Globals` stream object across all pages when
//!   [`PdfJbig2Streams::globals_stream`] is non-empty.

#[cfg(not(target_arch = "wasm32"))]
use std::time::{SystemTime, UNIX_EPOCH};
use std::{borrow::Cow, error::Error, fmt, str::FromStr};
#[cfg(all(feature = "fs", not(target_arch = "wasm32")))]
use std::{
    fs::{self, OpenOptions},
    io::{self, Write as _},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

use pdf_writer::{Content, Date, Filter, Name, Pdf, Rect, Ref, TextStr};
use xmp_writer::{DateTime, Timezone, XmpWriter};

use crate::{EncoderConfig, PdfJbig2Streams, bitmap::BitImage, encode_pdf_split};

/// Default PDF points-per-inch (`72.0 DPI`, where `1 pt == 1 px`).
const PDF_POINTS_PER_INCH: f64 = 72.0;

/// D65 CIE XYZ white point for `CalGray` color space (`[X_W, Y_W, Z_W]`).
const CAL_GRAY_WHITE_POINT: [f32; 3] = [0.9505, 1.0, 1.0890];

/// Gamma value for `CalGray` color space.
const CAL_GRAY_GAMMA: f32 = 2.2;

/// Error returned when validating inputs to [`build_pdf_from_streams`] or
/// [`build_pdf_from_streams_with_metadata`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfError {
    /// No pages were provided.
    EmptyDocument,
    /// `dimensions.len()` does not match `streams.page_streams.len()`.
    PageCountMismatch {
        /// Number of `(width, height)` page dimensions provided.
        dimensions: usize,
        /// Number of encoded page streams provided.
        streams: usize,
    },
}

impl fmt::Display for PdfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyDocument => f.write_str("cannot build PDF document with zero pages"),
            Self::PageCountMismatch { dimensions, streams } => write!(
                f,
                "PDF page count mismatch: got {dimensions} dimension entries and {streams} page streams"
            ),
        }
    }
}

impl Error for PdfError {}

/// Normalizes `\r\n` and standalone `\r` line endings to `\n` so PDF `/Info` strings and
/// `xmp-writer` XML packets stay synchronized without raw CR bytes (XML 1.0 §2.11).
fn normalize_newlines(s: &str) -> Cow<'_, str> {
    if !s.contains('\r') {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\r' {
            if chars.peek() == Some(&'\n') {
                let _ = chars.next();
            }
            out.push('\n');
        } else {
            out.push(ch);
        }
    }
    Cow::Owned(out)
}

/// Monotonic counter ensuring unique temporary filenames across threads in [`write_atomic`].
#[cfg(all(feature = "fs", not(target_arch = "wasm32")))]
static ATOMIC_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Error returned when parsing or constructing a [`PdfTimestamp`] fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PdfTimestampError {
    /// Input string does not match `YYYY-MM-DDTHH:MM:SSZ` or `YYYY-MM-DDTHH:MM:SS±HH:MM`.
    InvalidFormat(String),
    /// A calendar or clock component is outside its valid range.
    OutOfRange(&'static str),
}

impl fmt::Display for PdfTimestampError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFormat(raw) => write!(
                f,
                "invalid timestamp '{raw}': expected ISO 8601 format YYYY-MM-DDTHH:MM:SSZ or YYYY-MM-DDTHH:MM:SS±HH:MM"
            ),
            Self::OutOfRange(msg) => f.write_str(msg),
        }
    }
}

impl Error for PdfTimestampError {}

/// Validated calendar timestamp with an explicit UTC offset for PDF `/Info` and XMP metadata.
///
/// Converts identically to both PDF 1.7 date strings (`D:YYYYMMDDHHmmSSZ` / `±HH'mm`) and
/// XMP ISO 8601 timestamps (`YYYY-MM-DDTHH:MM:SSZ` / `±HH:MM`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PdfTimestamp {
    year: u16,
    month: u8,
    day: u8,
    hour: u8,
    minute: u8,
    second: u8,
    offset_hour: i8,
    offset_minute: u8,
}

impl PdfTimestamp {
    /// Creates a validated timestamp with explicit UTC offset components.
    ///
    /// Pass `offset_hour = 0` and `offset_minute = 0` for UTC (`Z`).
    ///
    /// # Errors
    ///
    /// Returns [`PdfTimestampError::OutOfRange`] if any date, time, or offset field is invalid.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        year: u16,
        month: u8,
        day: u8,
        hour: u8,
        minute: u8,
        second: u8,
        offset_hour: i8,
        offset_minute: u8,
    ) -> Result<Self, PdfTimestampError> {
        if year > 9999 {
            return Err(PdfTimestampError::OutOfRange("year must be in 0..=9999"));
        }
        if !(1..=12).contains(&month) {
            return Err(PdfTimestampError::OutOfRange("month must be in 1..=12"));
        }
        let max_day = days_in_month(year, month);
        if day == 0 || day > max_day {
            return Err(PdfTimestampError::OutOfRange("day is out of range for month"));
        }
        if hour > 23 {
            return Err(PdfTimestampError::OutOfRange("hour must be in 0..=23"));
        }
        if minute > 59 {
            return Err(PdfTimestampError::OutOfRange("minute must be in 0..=59"));
        }
        if second > 59 {
            return Err(PdfTimestampError::OutOfRange("second must be in 0..=59"));
        }
        if !(-23..=23).contains(&offset_hour) {
            return Err(PdfTimestampError::OutOfRange("utc offset hour must be in -23..=23"));
        }
        if offset_minute > 59 {
            return Err(PdfTimestampError::OutOfRange("utc offset minute must be in 0..=59"));
        }
        Ok(Self { year, month, day, hour, minute, second, offset_hour, offset_minute })
    }

    /// Returns the current wall-clock time in UTC (`Z`).
    #[cfg(not(target_arch = "wasm32"))]
    #[must_use]
    pub fn now_utc() -> Self {
        let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        Self::from_unix_secs_utc(secs)
    }

    /// Converts non-negative seconds since the Unix epoch (`1970-01-01T00:00:00Z`) to UTC.
    #[must_use]
    pub fn from_unix_secs_utc(secs: u64) -> Self {
        let days = (secs / 86_400) as i64;
        let secs_of_day = secs % 86_400;
        let hour = (secs_of_day / 3_600) as u8;
        let minute = ((secs_of_day % 3_600) / 60) as u8;
        let second = (secs_of_day % 60) as u8;

        // Civil date from Unix days (Howard Hinnant's civil_from_days algorithm).
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097) as u64;
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let y = (yoe as i64) + era * 400;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
        let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u8;
        let year = (y + i64::from(month <= 2)).clamp(0, 9999) as u16;

        Self { year, month, day, hour, minute, second, offset_hour: 0, offset_minute: 0 }
    }

    /// Returns the four-digit calendar year.
    #[must_use]
    pub const fn year(self) -> u16 {
        self.year
    }

    /// Returns the calendar month (`1..=12`).
    #[must_use]
    pub const fn month(self) -> u8 {
        self.month
    }

    /// Returns the day of the month (`1..=31`).
    #[must_use]
    pub const fn day(self) -> u8 {
        self.day
    }

    /// Returns the hour of the day (`0..=23`).
    #[must_use]
    pub const fn hour(self) -> u8 {
        self.hour
    }

    /// Returns the minute (`0..=59`).
    #[must_use]
    pub const fn minute(self) -> u8 {
        self.minute
    }

    /// Returns the second (`0..=59`).
    #[must_use]
    pub const fn second(self) -> u8 {
        self.second
    }

    /// Returns the UTC offset in hours (`-23..=23`) and minutes (`0..=59`).
    #[must_use]
    pub const fn utc_offset(self) -> (i8, u8) {
        (self.offset_hour, self.offset_minute)
    }

    fn to_pdf_date(self) -> Date {
        Date::new(self.year)
            .month(self.month)
            .day(self.day)
            .hour(self.hour)
            .minute(self.minute)
            .second(self.second)
            .utc_offset_hour(self.offset_hour)
            .utc_offset_minute(self.offset_minute)
    }

    fn to_xmp_datetime(self) -> DateTime {
        let tz = if self.offset_hour == 0 && self.offset_minute == 0 {
            Timezone::Utc
        } else {
            Timezone::Local { hour: self.offset_hour, minute: self.offset_minute as i8 }
        };
        DateTime::new(self.year, self.month, self.day, self.hour, self.minute, self.second, tz)
    }
}

impl fmt::Display for PdfTimestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )?;
        if self.offset_hour == 0 && self.offset_minute == 0 {
            f.write_str("Z")
        } else {
            write!(f, "{:+03}:{:02}", self.offset_hour, self.offset_minute)
        }
    }
}

impl FromStr for PdfTimestamp {
    type Err = PdfTimestampError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        let bytes = trimmed.as_bytes();
        // Minimum length: `YYYY-MM-DDTHH:MM:SSZ` (20 bytes).
        if bytes.len() < 20 {
            return Err(PdfTimestampError::InvalidFormat(trimmed.to_owned()));
        }
        let sep_date_1 = bytes.get(4).copied();
        let sep_date_2 = bytes.get(7).copied();
        let sep_dt = bytes.get(10).copied();
        let sep_time_1 = bytes.get(13).copied();
        let sep_time_2 = bytes.get(16).copied();
        if sep_date_1 != Some(b'-')
            || sep_date_2 != Some(b'-')
            || !matches!(sep_dt, Some(b'T' | b't' | b' '))
            || sep_time_1 != Some(b':')
            || sep_time_2 != Some(b':')
        {
            return Err(PdfTimestampError::InvalidFormat(trimmed.to_owned()));
        }

        let parse_u16 = |range: std::ops::Range<usize>| -> Result<u16, PdfTimestampError> {
            trimmed
                .get(range)
                .filter(|part| part.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|part| part.parse().ok())
                .ok_or_else(|| PdfTimestampError::InvalidFormat(trimmed.to_owned()))
        };
        let parse_u8 = |range: std::ops::Range<usize>| -> Result<u8, PdfTimestampError> {
            trimmed
                .get(range)
                .filter(|part| part.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|part| part.parse().ok())
                .ok_or_else(|| PdfTimestampError::InvalidFormat(trimmed.to_owned()))
        };

        let year = parse_u16(0..4)?;
        let month = parse_u8(5..7)?;
        let day = parse_u8(8..10)?;
        let hour = parse_u8(11..13)?;
        let minute = parse_u8(14..16)?;
        let second = parse_u8(17..19)?;

        let tz_part = trimmed.get(19..).unwrap_or("");
        let (offset_hour, offset_minute) = if matches!(tz_part, "Z" | "z") {
            (0i8, 0u8)
        } else if tz_part.len() == 6 && tz_part.as_bytes().get(3) == Some(&b':') {
            let sign = match tz_part.as_bytes().first().copied() {
                Some(b'+') => 1i8,
                Some(b'-') => -1i8,
                _ => return Err(PdfTimestampError::InvalidFormat(trimmed.to_owned())),
            };
            let tz_h = tz_part
                .get(1..3)
                .filter(|part| part.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|part| part.parse::<i8>().ok())
                .ok_or_else(|| PdfTimestampError::InvalidFormat(trimmed.to_owned()))?;
            let tz_m = tz_part
                .get(4..6)
                .filter(|part| part.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|part| part.parse::<u8>().ok())
                .ok_or_else(|| PdfTimestampError::InvalidFormat(trimmed.to_owned()))?;
            if sign < 0 && tz_h == 0 && tz_m > 0 {
                return Err(PdfTimestampError::OutOfRange(
                    "negative sub-hour zero offset (-00:MM) is not representable in PDF dates",
                ));
            }
            (sign.saturating_mul(tz_h), tz_m)
        } else {
            return Err(PdfTimestampError::InvalidFormat(trimmed.to_owned()));
        };

        Self::new(year, month, day, hour, minute, second, offset_hour, offset_minute)
    }
}

fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let is_leap =
                (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400);
            if is_leap { 29 } else { 28 }
        }
        _ => 0,
    }
}

/// Document metadata written identically to both the PDF `/Info` dictionary and the XMP stream.
///
/// Synchronizing `/Info` and XMP properties ensures conformance with PDF/A-2b metadata
/// consistency checks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PdfMetadata {
    /// Document title (`/Title` and `dc:title`).
    pub title: Option<String>,
    /// Document author (`/Author` and `dc:creator`).
    pub author: Option<String>,
    /// Creating application (`/Creator` and `xmp:CreatorTool`).
    pub creator: Option<String>,
    /// PDF producer (`/Producer` and `pdf:Producer`).
    pub producer: Option<String>,
    /// Document creation timestamp (`/CreationDate` and `xmp:CreateDate`).
    pub creation_date: Option<PdfTimestamp>,
    /// Document modification timestamp (`/ModDate` and `xmp:ModifyDate`).
    pub mod_date: Option<PdfTimestamp>,
}

impl PdfMetadata {
    /// Creates an empty [`PdfMetadata`] with all optional fields unset.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the document title (`/Title` and `dc:title`).
    #[must_use]
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Sets the document author (`/Author` and `dc:creator`).
    #[must_use]
    pub fn with_author(mut self, author: impl Into<String>) -> Self {
        self.author = Some(author.into());
        self
    }

    /// Sets the creating application name (`/Creator` and `xmp:CreatorTool`).
    #[must_use]
    pub fn with_creator(mut self, creator: impl Into<String>) -> Self {
        self.creator = Some(creator.into());
        self
    }

    /// Sets the PDF producer name (`/Producer` and `pdf:Producer`).
    #[must_use]
    pub fn with_producer(mut self, producer: impl Into<String>) -> Self {
        self.producer = Some(producer.into());
        self
    }

    /// Sets the creation timestamp (`/CreationDate` and `xmp:CreateDate`).
    #[must_use]
    pub fn with_creation_date(mut self, timestamp: PdfTimestamp) -> Self {
        self.creation_date = Some(timestamp);
        self
    }

    /// Sets the modification timestamp (`/ModDate` and `xmp:ModifyDate`).
    #[must_use]
    pub fn with_mod_date(mut self, timestamp: PdfTimestamp) -> Self {
        self.mod_date = Some(timestamp);
        self
    }

    /// Returns `true` if no metadata fields are populated.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.author.is_none()
            && self.creator.is_none()
            && self.producer.is_none()
            && self.creation_date.is_none()
            && self.mod_date.is_none()
    }
}

/// Encodes `pages` using [`encode_pdf_split`] and wraps the streams in a PDF/A-2b document.
///
/// Page `/MediaBox` dimensions use `config.x_resolution` / `config.y_resolution` when set
/// (converting pixels/meter to 72-DPI PDF points), or default to `1 pt == 1 px` (`72 DPI`)
/// when resolution metadata is unset (`0`).
#[must_use]
pub fn encode_pdf_document(pages: &[BitImage], config: &EncoderConfig) -> Vec<u8> {
    encode_pdf_document_with_metadata(pages, config, &PdfMetadata::default())
}

/// Encodes `pages` using [`encode_pdf_split`] and wraps the streams in a PDF/A-2b document
/// with synchronized `/Info` and XMP `metadata`.
#[must_use]
pub fn encode_pdf_document_with_metadata(
    pages: &[BitImage],
    config: &EncoderConfig,
    metadata: &PdfMetadata,
) -> Vec<u8> {
    let streams = encode_pdf_split(pages, config);
    let dims: Vec<(u32, u32)> = pages.iter().map(|p| (p.width(), p.height())).collect();
    let x_dpi = if config.x_resolution > 0 {
        f64::from(config.x_resolution) * 0.0254
    } else {
        PDF_POINTS_PER_INCH
    };
    let y_dpi = if config.y_resolution > 0 {
        f64::from(config.y_resolution) * 0.0254
    } else {
        PDF_POINTS_PER_INCH
    };
    build_pdf_from_streams_inner(&dims, &streams, x_dpi, y_dpi, metadata)
}

/// Builds a multi-page PDF/A-2b (PDF 1.7) document from pre-encoded [`PdfJbig2Streams`].
///
/// Each `(width, height)` entry in `dimensions` pairs with the corresponding stream in
/// `streams.page_streams`. Non-positive DPI values default to `72.0` (`1 pt == 1 px`).
///
/// # Errors
///
/// Returns [`PdfError::EmptyDocument`] if `dimensions` is empty, or
/// [`PdfError::PageCountMismatch`] if `dimensions.len() != streams.page_streams.len()`.
pub fn build_pdf_from_streams(
    dimensions: &[(u32, u32)],
    streams: &PdfJbig2Streams,
    x_dpi: f64,
    y_dpi: f64,
) -> Result<Vec<u8>, PdfError> {
    build_pdf_from_streams_with_metadata(dimensions, streams, x_dpi, y_dpi, &PdfMetadata::default())
}

/// Builds a multi-page PDF/A-2b (PDF 1.7) document from pre-encoded [`PdfJbig2Streams`]
/// with synchronized `/Info` and XMP `metadata`.
///
/// Uses calibrated `CalGray` color space on each 1-bit `/JBIG2Decode` image `XObject` so no
/// embedded ICC `OutputIntent` is required, embeds an uncompressed PDF/A-2b XMP packet via
/// `xmp_writer`, normalizes `\r\n`/`\r` to `\n` across `/Info` and XMP strings, and sets a
/// deterministic 16-byte trailer `/ID`.
///
/// # Errors
///
/// Returns [`PdfError::EmptyDocument`] if `dimensions` is empty, or
/// [`PdfError::PageCountMismatch`] if `dimensions.len() != streams.page_streams.len()`.
pub fn build_pdf_from_streams_with_metadata(
    dimensions: &[(u32, u32)],
    streams: &PdfJbig2Streams,
    x_dpi: f64,
    y_dpi: f64,
    metadata: &PdfMetadata,
) -> Result<Vec<u8>, PdfError> {
    if dimensions.len() != streams.page_streams.len() {
        return Err(PdfError::PageCountMismatch {
            dimensions: dimensions.len(),
            streams: streams.page_streams.len(),
        });
    }
    if dimensions.is_empty() {
        return Err(PdfError::EmptyDocument);
    }
    Ok(build_pdf_from_streams_inner(dimensions, streams, x_dpi, y_dpi, metadata))
}

fn build_pdf_from_streams_inner(
    dimensions: &[(u32, u32)],
    streams: &PdfJbig2Streams,
    x_dpi: f64,
    y_dpi: f64,
    metadata: &PdfMetadata,
) -> Vec<u8> {
    let count = dimensions.len().min(streams.page_streams.len());
    let norm_title = metadata.title.as_deref().map(normalize_newlines);
    let norm_author = metadata.author.as_deref().map(normalize_newlines);
    let norm_creator = metadata.creator.as_deref().map(normalize_newlines);
    let norm_producer = metadata.producer.as_deref().map(normalize_newlines);
    let norm_meta = PdfMetadata {
        title: norm_title.as_deref().map(str::to_owned),
        author: norm_author.as_deref().map(str::to_owned),
        creator: norm_creator.as_deref().map(str::to_owned),
        producer: norm_producer.as_deref().map(str::to_owned),
        creation_date: metadata.creation_date,
        mod_date: metadata.mod_date,
    };
    let has_globals = !streams.globals_stream.is_empty();
    let safe_x_dpi = if x_dpi.is_finite() && x_dpi > 0.0 { x_dpi } else { PDF_POINTS_PER_INCH };
    let safe_y_dpi = if y_dpi.is_finite() && y_dpi > 0.0 { y_dpi } else { PDF_POINTS_PER_INCH };

    let file_id = compute_file_id(dimensions, streams, safe_x_dpi, safe_y_dpi, &norm_meta);

    let est_size = streams.globals_stream.len()
        + streams.page_streams.iter().map(Vec::len).sum::<usize>()
        + 2048
        + count * 512;
    let mut pdf = Pdf::with_capacity(est_size);
    pdf.set_version(1, 7);
    pdf.set_binary_marker(b"\xE2\xE3\xCF\xD3");
    pdf.set_file_id((file_id.to_vec(), file_id.to_vec()));

    let mut next_ref = Ref::new(1);
    let catalog_id = next_ref.bump();
    let page_tree_id = next_ref.bump();
    let metadata_id = next_ref.bump();
    let info_id = if metadata.is_empty() { None } else { Some(next_ref.bump()) };
    let globals_id = if has_globals { Some(next_ref.bump()) } else { None };

    let mut page_refs = Vec::with_capacity(count);
    for _ in 0..count {
        let page_id = next_ref.bump();
        let image_id = next_ref.bump();
        let content_id = next_ref.bump();
        page_refs.push((page_id, image_id, content_id));
    }

    // 1. Catalog referencing page tree and uncompressed XMP metadata.
    pdf.catalog(catalog_id).pages(page_tree_id).metadata(metadata_id);

    // 2. Optional `/Info` dictionary synchronized with XMP properties.
    if let Some(info_ref) = info_id {
        let mut info = pdf.document_info(info_ref);
        if let Some(title) = norm_meta.title.as_deref() {
            info.title(TextStr(title));
        }
        if let Some(author) = norm_meta.author.as_deref() {
            info.author(TextStr(author));
        }
        if let Some(creator) = norm_meta.creator.as_deref() {
            info.creator(TextStr(creator));
        }
        if let Some(producer) = norm_meta.producer.as_deref() {
            info.producer(TextStr(producer));
        }
        if let Some(dt) = norm_meta.creation_date {
            info.creation_date(dt.to_pdf_date());
        }
        if let Some(dt) = norm_meta.mod_date {
            info.modified_date(dt.to_pdf_date());
        }
    }

    // 3. Page tree.
    let page_count = i32::try_from(count).unwrap_or(i32::MAX);
    pdf.pages(page_tree_id)
        .kids(page_refs.iter().map(|&(page_id, _, _)| page_id))
        .count(page_count);

    // 4. Optional shared `/JBIG2Globals` stream.
    if let Some(gid) = globals_id {
        pdf.stream(gid, &streams.globals_stream);
    }

    // 5. Pages, 1-bit JBIG2 image XObjects (calibrated CalGray), and content streams.
    for (i, &(page_id, image_id, content_id)) in page_refs.iter().enumerate() {
        let (w, h) = dimensions.get(i).copied().unwrap_or((0, 0));
        let page_stream = streams.page_streams.get(i).map_or(&[][..], Vec::as_slice);
        let width_px = i32::try_from(w).unwrap_or(i32::MAX);
        let height_px = i32::try_from(h).unwrap_or(i32::MAX);
        let width_pt = (f64::from(w) * PDF_POINTS_PER_INCH / safe_x_dpi) as f32;
        let height_pt = (f64::from(h) * PDF_POINTS_PER_INCH / safe_y_dpi) as f32;

        {
            let mut page = pdf.page(page_id);
            page.parent(page_tree_id);
            page.media_box(Rect::new(0.0, 0.0, width_pt, height_pt));
            page.contents(content_id);
            page.resources().x_objects().pair(Name(b"Im0"), image_id);
        }

        {
            let mut image = pdf.image_xobject(image_id, page_stream);
            image.filter(Filter::Jbig2Decode);
            image.width(width_px);
            image.height(height_px);
            image.bits_per_component(1);
            image.interpolate(false);
            image.color_space().cal_gray(CAL_GRAY_WHITE_POINT, None, Some(CAL_GRAY_GAMMA));
            if let Some(gid) = globals_id {
                image.decode_parms().pair(Name(b"JBIG2Globals"), gid);
            }
        }

        let mut content = Content::new();
        content.save_state();
        content.transform([width_pt, 0.0, 0.0, height_pt, 0.0, 0.0]);
        content.x_object(Name(b"Im0"));
        content.restore_state();
        let content_bytes = content.finish();
        pdf.stream(content_id, &content_bytes);
    }

    // 6. Uncompressed XMP packet declaring PDF/A-2b conformance and matching `/Info`.
    let mut xmp = XmpWriter::new();
    xmp.pdfa_part(2);
    xmp.pdfa_conformance("B");
    if let Some(title) = norm_meta.title.as_deref() {
        xmp.title([(None, title)]);
    }
    if let Some(author) = norm_meta.author.as_deref() {
        xmp.creator([author]);
    }
    if let Some(creator) = norm_meta.creator.as_deref() {
        xmp.creator_tool(creator);
    }
    if let Some(producer) = norm_meta.producer.as_deref() {
        xmp.producer(producer);
    }
    if let Some(dt) = norm_meta.creation_date {
        xmp.create_date(dt.to_xmp_datetime());
    }
    if let Some(dt) = norm_meta.mod_date {
        xmp.modify_date(dt.to_xmp_datetime());
    }
    let xmp_bytes = xmp.finish(None);
    pdf.metadata(metadata_id, xmp_bytes.as_bytes());

    pdf.finish()
}

/// Writes `data` atomically to `target` via a temporary sibling file in the target directory.
///
/// Creates a uniquely named sibling temporary file with `create_new(true)` (respecting the
/// process `umask`, matching `std::fs::File::create`), writes and syncs all bytes, and renames
/// it atomically over `target`. Cleans up the temporary file if writing, syncing, or renaming
/// fails.
///
/// # Errors
///
/// Returns an [`io::Error`] if creating, writing, syncing, or renaming the temporary file fails.
#[cfg(all(feature = "fs", not(target_arch = "wasm32")))]
pub fn write_atomic(target: &Path, data: &[u8]) -> io::Result<()> {
    let dir = match target.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let base_name = target.file_name().and_then(|n| n.to_str()).unwrap_or("out");
    let pid = std::process::id();

    let (tmp_path, mut file) = loop {
        let seq = ATOMIC_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = dir.join(format!(".{base_name}.tmp.{pid}.{seq}"));
        match OpenOptions::new().write(true).create_new(true).open(&tmp_path) {
            Ok(file) => break (tmp_path, file),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    };

    if let Err(err) = file.write_all(data).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    drop(file);

    if let Err(err) = fs::rename(&tmp_path, target) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

/// Computes a deterministic 16-byte file identifier from the document contents and metadata.
fn compute_file_id(
    dimensions: &[(u32, u32)],
    streams: &PdfJbig2Streams,
    x_dpi: f64,
    y_dpi: f64,
    metadata: &PdfMetadata,
) -> [u8; 16] {
    let cap = 64
        + dimensions.len() * 8
        + streams.globals_stream.len()
        + streams.page_streams.iter().map(Vec::len).sum::<usize>();
    let mut transcript = Vec::with_capacity(cap);
    transcript.extend_from_slice(concat!(env!("CARGO_PKG_NAME"), "/pdfa-2b/v1\0").as_bytes());
    transcript.extend_from_slice(&x_dpi.to_bits().to_le_bytes());
    transcript.extend_from_slice(&y_dpi.to_bits().to_le_bytes());
    transcript.extend_from_slice(&(dimensions.len() as u64).to_le_bytes());
    for &(w, h) in dimensions {
        transcript.extend_from_slice(&w.to_le_bytes());
        transcript.extend_from_slice(&h.to_le_bytes());
    }
    transcript.extend_from_slice(&(streams.globals_stream.len() as u64).to_le_bytes());
    transcript.extend_from_slice(&streams.globals_stream);
    transcript.extend_from_slice(&(streams.page_streams.len() as u64).to_le_bytes());
    for page in &streams.page_streams {
        transcript.extend_from_slice(&(page.len() as u64).to_le_bytes());
        transcript.extend_from_slice(page);
    }

    let push_opt_str = |buf: &mut Vec<u8>, val: Option<&str>| match val {
        Some(s) => {
            buf.push(1);
            buf.extend_from_slice(&(s.len() as u64).to_le_bytes());
            buf.extend_from_slice(s.as_bytes());
        }
        None => buf.push(0),
    };
    let push_opt_ts = |buf: &mut Vec<u8>, val: Option<PdfTimestamp>| match val {
        Some(ts) => {
            buf.push(1);
            buf.extend_from_slice(&ts.year.to_le_bytes());
            buf.extend_from_slice(&[
                ts.month,
                ts.day,
                ts.hour,
                ts.minute,
                ts.second,
                ts.offset_hour as u8,
                ts.offset_minute,
            ]);
        }
        None => buf.push(0),
    };

    push_opt_str(&mut transcript, metadata.title.as_deref());
    push_opt_str(&mut transcript, metadata.author.as_deref());
    push_opt_str(&mut transcript, metadata.creator.as_deref());
    push_opt_str(&mut transcript, metadata.producer.as_deref());
    push_opt_ts(&mut transcript, metadata.creation_date);
    push_opt_ts(&mut transcript, metadata.mod_date);

    md5_digest(&transcript)
}

/// Computes an RFC 1321 MD5 digest for deterministic PDF trailer `/ID` generation
/// (ISO 32000-1 §14.4, ISO 19005-2 Clause 6.1.3).
fn md5_digest(input: &[u8]) -> [u8; 16] {
    #[rustfmt::skip]
    const S: [u32; 64] = [
        7, 12, 17, 22,  7, 12, 17, 22,  7, 12, 17, 22,  7, 12, 17, 22,
        5,  9, 14, 20,  5,  9, 14, 20,  5,  9, 14, 20,  5,  9, 14, 20,
        4, 11, 16, 23,  4, 11, 16, 23,  4, 11, 16, 23,  4, 11, 16, 23,
        6, 10, 15, 21,  6, 10, 15, 21,  6, 10, 15, 21,  6, 10, 15, 21,
    ];
    #[rustfmt::skip]
    const K: [u32; 64] = [
        0xd76a_a478, 0xe8c7_b756, 0x2420_70db, 0xc1bd_ceee,
        0xf57c_0faf, 0x4787_c62a, 0xa830_4613, 0xfd46_9501,
        0x6980_98d8, 0x8b44_f7af, 0xffff_5bb1, 0x895c_d7be,
        0x6b90_1122, 0xfd98_7193, 0xa679_438e, 0x49b4_0821,
        0xf61e_2562, 0xc040_b340, 0x265e_5a51, 0xe9b6_c7aa,
        0xd62f_105d, 0x0244_1453, 0xd8a1_e681, 0xe7d3_fbc8,
        0x21e1_cde6, 0xc337_07d6, 0xf4d5_0d87, 0x455a_14ed,
        0xa9e3_e905, 0xfcef_a3f8, 0x676f_02d9, 0x8d2a_4c8a,
        0xfffa_3942, 0x8771_f681, 0x6d9d_6122, 0xfde5_380c,
        0xa4be_ea44, 0x4bde_cfa9, 0xf6bb_4b60, 0xbebf_bc70,
        0x289b_7ec6, 0xeaa1_27fa, 0xd4ef_3085, 0x0488_1d05,
        0xd9d4_d039, 0xe6db_99e5, 0x1fa2_7cf8, 0xc4ac_5665,
        0xf429_2244, 0x432a_ff97, 0xab94_23a7, 0xfc93_a039,
        0x655b_59c3, 0x8f0c_cc92, 0xffef_f47d, 0x8584_5dd1,
        0x6fa8_7e4f, 0xfe2c_e6e0, 0xa301_4314, 0x4e08_11a1,
        0xf753_7e82, 0xbd3a_f235, 0x2ad7_d2bb, 0xeb86_d391,
    ];

    let process_block = |state: &mut [u32; 4], block: &[u8; 64]| {
        let mut m = [0u32; 16];
        for (dst, &chunk) in m.iter_mut().zip(block.as_chunks::<4>().0) {
            *dst = u32::from_le_bytes(chunk);
        }
        let [mut a, mut b, mut c, mut d] = *state;
        for (i, (&k, &s)) in K.iter().zip(S.iter()).enumerate() {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let word = m.get(g).copied().unwrap_or(0);
            let temp = d;
            d = c;
            c = b;
            b = b.wrapping_add(a.wrapping_add(f).wrapping_add(k).wrapping_add(word).rotate_left(s));
            a = temp;
        }
        let [sa, sb, sc, sd] = *state;
        *state = [sa.wrapping_add(a), sb.wrapping_add(b), sc.wrapping_add(c), sd.wrapping_add(d)];
    };

    let mut state = [0x6745_2301u32, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    let (blocks, rem) = input.as_chunks::<64>();
    for block in blocks {
        process_block(&mut state, block);
    }

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut tail = Vec::with_capacity(128);
    tail.extend_from_slice(rem);
    tail.push(0x80);
    while tail.len() % 64 != 56 {
        tail.push(0x00);
    }
    tail.extend_from_slice(&bit_len.to_le_bytes());
    for block in tail.as_chunks::<64>().0 {
        process_block(&mut state, block);
    }

    let [a, b, c, d] = state;
    let mut out = [0u8; 16];
    for (dst, src) in out.as_chunks_mut::<4>().0.iter_mut().zip([a, b, c, d]) {
        *dst = src.to_le_bytes();
    }
    out
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    #[cfg(not(miri))]
    #[cfg(all(feature = "fs", not(miri), not(target_arch = "wasm32")))]
    use super::write_atomic;
    use super::{
        PdfError, PdfMetadata, PdfTimestamp, build_pdf_from_streams_with_metadata,
        encode_pdf_document, encode_pdf_document_with_metadata, md5_digest,
    };
    use crate::{
        EncoderConfig, EncodingMode, PdfJbig2Streams,
        bitmap::{BitImage, BitmapError},
    };

    fn format_hex_16(bytes: &[u8; 16]) -> String {
        let mut hex = String::with_capacity(32);
        for &byte in bytes {
            let _ = write!(hex, "{byte:02x}");
        }
        hex
    }

    fn find_bytes(haystack: &[u8], needle: &[u8], start: usize) -> Option<usize> {
        let slice = haystack.get(start..)?;
        slice.windows(needle.len()).position(|w| w == needle).map(|pos| start + pos)
    }

    fn assert_all_stream_lengths_exact(pdf: &[u8]) {
        let mut cursor = 0usize;
        let mut stream_count = 0usize;
        while let Some(stream_kw) = find_bytes(pdf, b"\nstream\n", cursor) {
            let dict_start =
                find_bytes(pdf, b"<<", cursor).filter(|&pos| pos < stream_kw).unwrap_or(cursor);
            let dict_str = String::from_utf8_lossy(pdf.get(dict_start..stream_kw).unwrap_or(&[]));

            let declared_len: Option<usize> = dict_str
                .split("/Length")
                .nth(1)
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|num| num.parse().ok());
            assert!(
                declared_len.is_some(),
                "stream #{stream_count} missing parseable /Length in dict: {dict_str}"
            );
            let declared_len = declared_len.unwrap_or(0);

            let data_start = stream_kw + b"\nstream\n".len();
            let expected_endstream = data_start + declared_len;
            assert_eq!(
                pdf.get(expected_endstream..expected_endstream + b"\nendstream".len()),
                Some(&b"\nendstream"[..]),
                "stream #{stream_count} /Length {declared_len} does not land on \\nendstream"
            );

            stream_count += 1;
            cursor = expected_endstream + b"\nendstream".len();
        }
        assert!(stream_count >= 3, "expected at least 3 streams (image, content, XMP)");
    }

    #[test]
    fn md5_matches_rfc1321_test_vectors() {
        let vectors: [(&[u8], &str); 6] = [
            (b"", "d41d8cd98f00b204e9800998ecf8427e"),
            (b"a", "0cc175b9c0f1b6a831c399e269772661"),
            (b"abc", "900150983cd24fb0d6963f7d28e17f72"),
            (b"message digest", "f96b697d7cb7938d525a2f31aaf161d0"),
            (b"abcdefghijklmnopqrstuvwxyz", "c3fcd3d76192e4007dfb496cca67e13b"),
            (
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
                "d174ab98d277d9f5a5611c2c9f419d9f",
            ),
        ];
        for (input, expected) in vectors {
            assert_eq!(format_hex_16(&md5_digest(input)), expected);
        }
    }

    #[test]
    fn pdf_timestamp_parsing_unix_conversion_and_validation() {
        let utc: Result<PdfTimestamp, _> = "2026-12-07T18:48:36Z".parse();
        assert!(utc.is_ok());
        if let Ok(ts) = utc {
            assert_eq!(ts.to_string(), "2026-12-07T18:48:36Z");
            assert_eq!(ts.utc_offset(), (0, 0));
        }

        let offset: Result<PdfTimestamp, _> = "2026-12-07T20:48:36+02:00".parse();
        assert!(offset.is_ok());
        if let Ok(ts) = offset {
            assert_eq!(ts.to_string(), "2026-12-07T20:48:36+02:00");
            assert_eq!(ts.utc_offset(), (2, 0));
        }

        let neg: Result<PdfTimestamp, _> = "2024-02-29T05:10:15-05:30".parse();
        assert!(neg.is_ok());
        if let Ok(ts) = neg {
            assert_eq!(ts.to_string(), "2024-02-29T05:10:15-05:30");
            assert_eq!(ts.utc_offset(), (-5, 30));
        }

        assert!("2023-02-29T00:00:00Z".parse::<PdfTimestamp>().is_err());
        assert!("2026-13-01T00:00:00Z".parse::<PdfTimestamp>().is_err());
        assert!("2026-12-07T24:00:00Z".parse::<PdfTimestamp>().is_err());
        assert!("2026-12-07T00:00:00".parse::<PdfTimestamp>().is_err());
        assert!("2026-12-07T00:00:00-00:30".parse::<PdfTimestamp>().is_err());

        assert_eq!(PdfTimestamp::from_unix_secs_utc(0).to_string(), "1970-01-01T00:00:00Z");
        assert_eq!(
            PdfTimestamp::from_unix_secs_utc(951_782_400).to_string(),
            "2000-02-29T00:00:00Z"
        );
        assert_eq!(
            PdfTimestamp::from_unix_secs_utc(1_700_000_000).to_string(),
            "2023-11-14T22:13:20Z"
        );
        assert_eq!(
            PdfTimestamp::from_unix_secs_utc(1_735_689_599).to_string(),
            "2024-12-31T23:59:59Z"
        );
    }

    #[test]
    fn pdf_a2b_metadata_calgray_lengths_and_determinism() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut p1 = BitImage::try_new(32, 24)?;
        for y in 4..12 {
            for x in 4..12 {
                p1.set_pixel(x, y, 1);
            }
        }
        const TEST_APP: &str = concat!(env!("CARGO_PKG_NAME"), " ", env!("CARGO_PKG_VERSION"));
        let created = PdfTimestamp::new(2026, 12, 7, 18, 48, 36, 0, 0).ok();
        let modified = PdfTimestamp::new(2026, 12, 7, 20, 48, 36, 2, 0).ok();
        let mut meta = PdfMetadata::new()
            .with_title("Archival Scan")
            .with_author("Scanner User")
            .with_creator(TEST_APP)
            .with_producer(TEST_APP);
        if let Some(ts) = created {
            meta = meta.with_creation_date(ts);
        }
        if let Some(ts) = modified {
            meta = meta.with_mod_date(ts);
        }

        let cfg = EncoderConfig::default().with_mode(EncodingMode::GenericOnly);
        let pdf1 = encode_pdf_document_with_metadata(std::slice::from_ref(&p1), &cfg, &meta);
        let pdf2 = encode_pdf_document_with_metadata(&[p1], &cfg, &meta);
        assert_eq!(pdf1, pdf2, "PDF generation must be deterministic");

        assert!(pdf1.starts_with(b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n"));
        assert!(pdf1.ends_with(b"%%EOF"));
        assert_all_stream_lengths_exact(&pdf1);

        let text = String::from_utf8_lossy(&pdf1);
        assert!(text.contains("/CalGray"));
        assert!(text.contains("/WhitePoint [0.9505 1 1.089]"));
        assert!(text.contains("/Gamma 2.2"));
        assert!(!text.contains("/DeviceGray"));
        assert!(text.contains("/Interpolate false"));
        assert!(text.contains("/Type /Metadata"));
        assert!(text.contains("/Subtype /XML"));
        assert!(text.contains("<pdfaid:part>2</pdfaid:part>"));
        assert!(text.contains("<pdfaid:conformance>B</pdfaid:conformance>"));
        assert!(text.contains("/Title (Archival Scan)"));
        assert!(text.contains("/Author (Scanner User)"));
        assert!(text.contains(&format!("/Creator ({TEST_APP})")));
        assert!(text.contains(&format!("/Producer ({TEST_APP})")));
        assert!(text.contains("/CreationDate (D:20261207184836Z)"));
        assert!(text.contains("/ModDate (D:20261207204836+02'00)"));
        assert!(text.contains("<xmp:CreateDate>2026-12-07T18:48:36Z</xmp:CreateDate>"));
        assert!(text.contains("<xmp:ModifyDate>2026-12-07T20:48:36+02:00</xmp:ModifyDate>"));
        assert!(text.contains(&format!("<xmp:CreatorTool>{TEST_APP}</xmp:CreatorTool>")));
        assert!(text.contains(&format!("<pdf:Producer>{TEST_APP}</pdf:Producer>")));
        assert!(text.contains("/ID ["));
        assert!(!text.contains("/Encrypt"));

        // Verify streams whose payload ends with `\n` keep exact `/Length`.
        let streams = PdfJbig2Streams {
            globals_stream: b"abc\n".to_vec(),
            page_streams: vec![b"xyz\n".to_vec()],
        };
        let pdf_eol = build_pdf_from_streams_with_metadata(&[(8, 8)], &streams, 72.0, 72.0, &meta)?;
        assert_all_stream_lengths_exact(&pdf_eol);

        #[cfg(not(miri))]
        {
            use std::process::Command;

            let path =
                std::env::temp_dir().join(format!("jbig2_pdfa2b_unit_{}.pdf", std::process::id()));
            if std::fs::write(&path, &pdf1).is_ok() {
                if crate::test_util::has_tool("qpdf") {
                    let out = Command::new("qpdf").arg("--check").arg(&path).output();
                    if let Ok(out) = out {
                        assert!(
                            out.status.success(),
                            "qpdf --check failed: {}\n{}",
                            String::from_utf8_lossy(&out.stdout),
                            String::from_utf8_lossy(&out.stderr)
                        );
                    }
                }
                if crate::test_util::has_tool("pdfinfo") {
                    let out = Command::new("pdfinfo").arg("-meta").arg(&path).output();
                    if let Ok(out) = out {
                        let stdout = String::from_utf8_lossy(&out.stdout);
                        assert!(
                            out.status.success(),
                            "pdfinfo -meta failed: {}",
                            String::from_utf8_lossy(&out.stderr)
                        );
                        assert!(stdout.contains("<pdfaid:part>2</pdfaid:part>"));
                        assert!(stdout.contains("<pdfaid:conformance>B</pdfaid:conformance>"));
                    }
                    let info_out = Command::new("pdfinfo").arg(&path).output();
                    if let Ok(info_out) = info_out {
                        let stdout = String::from_utf8_lossy(&info_out.stdout);
                        assert!(info_out.status.success());
                        assert!(stdout.contains("Archival Scan"));
                        assert!(stdout.contains("Scanner User"));
                        assert!(stdout.contains(TEST_APP));
                    }
                }
                let _ = std::fs::remove_file(&path);
            }
        }
        Ok(())
    }

    #[test]
    fn pdf_document_structure_single_and_multipage() -> Result<(), BitmapError> {
        let mut p1 = BitImage::try_new(32, 24)?;
        let mut p2 = BitImage::try_new(32, 24)?;
        for k in 0..3u32 {
            let ox = 2 + k * 8;
            for y in 4..10 {
                for x in 0..4 {
                    p1.set_pixel(ox + x, y, 1);
                    p2.set_pixel(ox + x, y + 6, 1);
                }
            }
        }

        let cfg = EncoderConfig::default().with_mode(EncodingMode::SymbolText);
        let pdf = encode_pdf_document(&[p1.clone(), p2.clone()], &cfg);
        assert!(pdf.starts_with(b"%PDF-1.7\n"));
        assert!(pdf.ends_with(b"%%EOF"));
        assert_all_stream_lengths_exact(&pdf);
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("/Count 2"));
        assert!(text.contains("/Filter /JBIG2Decode"));
        assert!(text.contains("/JBIG2Globals"));

        #[cfg(not(miri))]
        {
            use std::process::Command;

            if crate::test_util::has_tool("mutool") {
                let path =
                    std::env::temp_dir().join(format!("jbig2_pdf_unit_{}.pdf", std::process::id()));
                if std::fs::write(&path, &pdf).is_ok() {
                    let out1 = Command::new("mutool")
                        .args(["draw", "-q", "-F", "pbm", "-r", "72", "-o", "-"])
                        .arg(&path)
                        .arg("1")
                        .output();
                    let out2 = Command::new("mutool")
                        .args(["draw", "-q", "-F", "pbm", "-r", "72", "-o", "-"])
                        .arg(&path)
                        .arg("2")
                        .output();
                    let _ = std::fs::remove_file(&path);
                    if let (Ok(o1), Ok(o2)) = (out1, out2) {
                        assert!(o1.status.success());
                        assert!(o2.status.success());
                        assert_eq!(BitImage::from_pbm(&o1.stdout)?, p1);
                        assert_eq!(BitImage::from_pbm(&o2.stdout)?, p2);
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn build_pdf_validates_empty_and_mismatched_slices() {
        let empty = PdfJbig2Streams { globals_stream: Vec::new(), page_streams: Vec::new() };
        assert_eq!(
            build_pdf_from_streams_with_metadata(&[], &empty, 72.0, 72.0, &PdfMetadata::default()),
            Err(PdfError::EmptyDocument)
        );
        let one_stream =
            PdfJbig2Streams { globals_stream: Vec::new(), page_streams: vec![b"x".to_vec()] };
        assert_eq!(
            build_pdf_from_streams_with_metadata(
                &[(8, 8), (16, 16)],
                &one_stream,
                72.0,
                72.0,
                &PdfMetadata::default()
            ),
            Err(PdfError::PageCountMismatch { dimensions: 2, streams: 1 })
        );
    }

    #[test]
    fn metadata_normalizes_crlf_and_cr_in_info_and_xmp() -> Result<(), PdfError> {
        let streams =
            PdfJbig2Streams { globals_stream: Vec::new(), page_streams: vec![b"abc".to_vec()] };
        let meta = PdfMetadata::new()
            .with_title("Line 1\r\nLine 2\rLine 3")
            .with_author("A\r\nB")
            .with_creator("C\rD")
            .with_producer("P\r\nQ");
        let pdf = build_pdf_from_streams_with_metadata(&[(8, 8)], &streams, 72.0, 72.0, &meta)?;
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("<rdf:li xml:lang=\"x-default\">Line 1\nLine 2\nLine 3</rdf:li>"));
        assert!(text.contains("<rdf:li>A\nB</rdf:li>"));
        assert!(text.contains("<xmp:CreatorTool>C\nD</xmp:CreatorTool>"));
        assert!(text.contains("<pdf:Producer>P\nQ</pdf:Producer>"));
        assert!(text.contains(
            "/Title <FEFF004C0069006E006500200031000A004C0069006E006500200032000A004C0069006E006500200033>"
        ));
        assert!(text.contains("/Author <FEFF0041000A0042>"));
        assert!(text.contains("/Creator <FEFF0043000A0044>"));
        assert!(text.contains("/Producer <FEFF0050000A0051>"));
        assert!(!text.contains("000D"));
        assert!(!text.contains("<rdf:li xml:lang=\"x-default\">Line 1\r"));
        assert!(!text.contains("<rdf:li>A\r"));
        assert!(!text.contains("<xmp:CreatorTool>C\r"));
        assert!(!text.contains("<pdf:Producer>P\r"));
        let normalized_meta = PdfMetadata::new()
            .with_title("Line 1\nLine 2\nLine 3")
            .with_author("A\nB")
            .with_creator("C\nD")
            .with_producer("P\nQ");
        let pdf_norm = build_pdf_from_streams_with_metadata(
            &[(8, 8)],
            &streams,
            72.0,
            72.0,
            &normalized_meta,
        )?;
        assert_eq!(pdf, pdf_norm);
        Ok(())
    }

    #[cfg(all(feature = "fs", not(miri), not(target_arch = "wasm32")))]
    #[test]
    fn write_atomic_creates_and_replaces_file_with_umask_permissions() -> std::io::Result<()> {
        let path =
            std::env::temp_dir().join(format!("jbig2_write_atomic_{}.bin", std::process::id()));
        write_atomic(&path, b"first payload")?;
        assert_eq!(std::fs::read(&path)?, b"first payload");

        write_atomic(&path, b"second payload")?;
        assert_eq!(std::fs::read(&path)?, b"second payload");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let ref_path = std::env::temp_dir()
                .join(format!("jbig2_write_atomic_ref_{}.bin", std::process::id()));
            std::fs::File::create(&ref_path)?;
            let expected_mode = std::fs::metadata(&ref_path)?.permissions().mode() & 0o777;
            let _ = std::fs::remove_file(&ref_path);

            let mode = std::fs::metadata(&path)?.permissions().mode() & 0o777;
            assert_eq!(mode, expected_mode);
        }

        let _ = std::fs::remove_file(&path);
        Ok(())
    }
}
