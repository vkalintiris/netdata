// SPDX-License-Identifier: GPL-3.0-or-later
//! Pages of samples of one metric: what collection appends to, what extents store and queries read.

pub mod gorilla;

use std::iter;

use nd_base::{STORAGE_TIERS, Seconds, SnFlags, StorageNumber, StorageNumberTier1, StoragePoint};

use crate::format::BLOCK_SIZE;
use gorilla::Gorilla;

/// The largest page a tier collects, in bytes of plain array form (C: `tier_page_size`).
pub(crate) const TIER_PAGE_SIZE: [usize; STORAGE_TIERS] = [4096, 2048, 384, 384, 384];

/// Bytes before the samples of a counter page: the counter before its first sample, an `f64`.
const COUNTER_HEADER_BYTES: usize = 8;

/// How the samples of a page are encoded. The numbers are stored on disk.
///
/// The samples of a counter page are rates, and the page also stores the counter they start from. That makes the
/// counter at every sample known without reading older pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PageType {
    /// One [`StorageNumber`] per slot.
    Array32 = 0,
    /// One [`StorageNumberTier1`] per slot: the higher tiers.
    ArrayTier1 = 1,
    /// [`StorageNumber`]s, Gorilla encoded.
    Gorilla32 = 2,
    Array32Counter = 3,
    /// 24 bytes per slot: sum, min and max as `f32`, then count, anomaly count and flags as `u32`.
    ArrayTier1Counter = 4,
    Gorilla32Counter = 5,
}

impl PageType {
    pub(crate) const fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Array32),
            1 => Some(Self::ArrayTier1),
            2 => Some(Self::Gorilla32),
            3 => Some(Self::Array32Counter),
            4 => Some(Self::ArrayTier1Counter),
            5 => Some(Self::Gorilla32Counter),
            _ => None,
        }
    }

    pub(crate) const fn is_counter(self) -> bool {
        matches!(
            self,
            Self::Array32Counter | Self::ArrayTier1Counter | Self::Gorilla32Counter
        )
    }

    pub const fn is_gorilla(self) -> bool {
        matches!(self, Self::Gorilla32 | Self::Gorilla32Counter)
    }

    /// The type with the same encoding for counters, or for everything else.
    #[must_use]
    pub const fn for_counter(self, counter: bool) -> Self {
        match self {
            Self::Array32 | Self::Array32Counter if counter => Self::Array32Counter,
            Self::Array32 | Self::Array32Counter => Self::Array32,
            Self::ArrayTier1 | Self::ArrayTier1Counter if counter => Self::ArrayTier1Counter,
            Self::ArrayTier1 | Self::ArrayTier1Counter => Self::ArrayTier1,
            Self::Gorilla32 | Self::Gorilla32Counter if counter => Self::Gorilla32Counter,
            Self::Gorilla32 | Self::Gorilla32Counter => Self::Gorilla32,
        }
    }

    /// Bytes of one decoded slot.
    pub(crate) const fn point_size(self) -> usize {
        match self {
            Self::Array32 | Self::Gorilla32 | Self::Array32Counter | Self::Gorilla32Counter => 4,
            Self::ArrayTier1 => size_of::<StorageNumberTier1>(),
            Self::ArrayTier1Counter => 24,
        }
    }

    /// Bytes stored before the samples.
    pub(crate) const fn header_len(self) -> usize {
        if self.is_counter() {
            COUNTER_HEADER_BYTES
        } else {
            0
        }
    }

    /// Bytes of the largest page an extent takes. Gorilla pages grow by whole buffers and may need more than a block.
    pub(crate) const fn max_disk_len(self) -> usize {
        if self.is_gorilla() {
            BLOCK_SIZE + 2 * gorilla::BUFFER_BYTES + self.header_len()
        } else {
            BLOCK_SIZE
        }
    }

    /// What a page of this type gives back for `sample`, without its times and its counter.
    pub fn retained(self, sample: &Sample) -> StoragePoint {
        match self {
            Self::ArrayTier1 => tier1_point(&tier1_bytes(sample)),
            Self::ArrayTier1Counter => tier1_counter_point(&tier1_counter_bytes(sample)),
            _ => self.number_point(self.number(sample)),
        }
    }

    fn number(self, sample: &Sample) -> StorageNumber {
        if self.is_counter() {
            StorageNumber::pack_counter(sample.value, sample.flags)
        } else {
            StorageNumber::pack(sample.value, sample.flags)
        }
    }

    fn number_point(self, number: StorageNumber) -> StoragePoint {
        if self.is_counter() {
            counter_point(number)
        } else {
            ordinary_point(number)
        }
    }
}

#[inline]
fn ordinary_point(number: StorageNumber) -> StoragePoint {
    let flags = number.flags().with(SnFlags::ORDINARY_SOURCE);
    one_sample(number.unpack(), number.is_anomalous(), flags)
}

fn counter_point(number: StorageNumber) -> StoragePoint {
    let mut flags = number.flags().with(SnFlags::COUNTER_SOURCE);
    if number.is_negative() {
        flags = flags.with(SnFlags::NEGATIVE_PRESENTATION);
    }
    if number.is_counter_gap() {
        return one_sample(f64::NAN, false, flags.with(SnFlags::HAS_GAP));
    }
    one_sample(number.unpack(), number.is_anomalous(), flags)
}

fn one_sample(value: f64, anomalous: bool, flags: SnFlags) -> StoragePoint {
    StoragePoint {
        min: value,
        max: value,
        sum: value,
        count: 1,
        anomaly_count: u32::from(anomalous),
        flags,
        ..StoragePoint::UNSET
    }
}

fn tier1_bytes(sample: &Sample) -> [u8; 16] {
    let mut raw = [0; 16];
    raw[0..4].copy_from_slice(&(sample.value as f32).to_le_bytes());
    raw[4..8].copy_from_slice(&(sample.min as f32).to_le_bytes());
    raw[8..12].copy_from_slice(&(sample.max as f32).to_le_bytes());
    // the format has 16 bits for each
    raw[12..14].copy_from_slice(&(sample.count as u16).to_le_bytes());
    raw[14..16].copy_from_slice(&(sample.anomaly_count as u16).to_le_bytes());
    raw
}

#[inline]
fn tier1_point(raw: &[u8; 16]) -> StoragePoint {
    let float = |i: usize| f32::from_le_bytes(raw[i..i + 4].try_into().expect("4 bytes"));
    let short = |i: usize| u16::from_le_bytes(raw[i..i + 2].try_into().expect("2 bytes"));
    let anomaly_count = u32::from(short(14));
    let flags = if anomaly_count != 0 {
        SnFlags::NONE
    } else {
        SnFlags::NOT_ANOMALOUS
    };
    StoragePoint {
        sum: f64::from(float(0)),
        min: f64::from(float(4)),
        max: f64::from(float(8)),
        count: u32::from(short(12)),
        anomaly_count,
        flags: flags
            .with(SnFlags::ROLLUP_UNKNOWN)
            .with(SnFlags::ORDINARY_SOURCE),
        ..StoragePoint::UNSET
    }
}

fn tier1_counter_bytes(sample: &Sample) -> [u8; 24] {
    let sum = sample.value;
    let (mut min, mut max) = (sample.min.abs() as f32, sample.max.abs() as f32);
    if min > max {
        (min, max) = (max, min);
    }
    let mut flags = SnFlags(sample.flags.0 & SnFlags::COUNTER_DISK.0);
    if sum.is_finite() && sum.is_sign_negative() {
        flags = flags.with(SnFlags::NEGATIVE_PRESENTATION);
    }
    if !sum.is_finite() {
        flags = flags.with(SnFlags::HAS_GAP);
    }
    flags = if sample.anomaly_count != 0 {
        flags.without(SnFlags::NOT_ANOMALOUS)
    } else {
        flags.with(SnFlags::NOT_ANOMALOUS)
    };

    let mut raw = [0; 24];
    raw[0..4].copy_from_slice(&(sum.abs() as f32).to_le_bytes());
    raw[4..8].copy_from_slice(&min.to_le_bytes());
    raw[8..12].copy_from_slice(&max.to_le_bytes());
    raw[12..16].copy_from_slice(&sample.count.to_le_bytes());
    raw[16..20].copy_from_slice(&sample.anomaly_count.to_le_bytes());
    raw[20..24].copy_from_slice(&flags.0.to_le_bytes());
    raw
}

/// A record that cannot be right comes back with [`SnFlags::COUNTER_INVALID`].
fn tier1_counter_point(raw: &[u8; 24]) -> StoragePoint {
    let float = |i: usize| f32::from_le_bytes(raw[i..i + 4].try_into().expect("4 bytes"));
    let word = |i: usize| u32::from_le_bytes(raw[i..i + 4].try_into().expect("4 bytes"));
    let flags = SnFlags(word(20));
    if flags.intersects(SnFlags(!SnFlags::COUNTER_DISK.0)) {
        return INVALID_POINT;
    }
    let (sum, min, max) = (float(0), float(4), float(8));
    let mut point = StoragePoint {
        sum: f64::from(sum),
        min: f64::from(min),
        max: f64::from(max),
        count: word(12),
        anomaly_count: word(16),
        flags: flags.with(SnFlags::COUNTER_SOURCE),
        ..StoragePoint::UNSET
    };
    let bad_values = sum.is_finite()
        && (!min.is_finite() || !max.is_finite() || sum < 0.0 || min < 0.0 || max < min);
    let bad_counts =
        !flags.contains(SnFlags::ANOMALY_COUNT_UNKNOWN) && point.anomaly_count > point.count;
    if bad_values || bad_counts {
        point.flags = point.flags.with(SnFlags::COUNTER_INVALID);
    } else if flags.contains(SnFlags::NEGATIVE_PRESENTATION) {
        (point.min, point.max, point.sum) = (-point.max, -point.min, -point.sum);
    }
    point
}

const INVALID_POINT: StoragePoint = StoragePoint {
    flags: SnFlags::COUNTER_INVALID,
    ..StoragePoint::GAP
};

/// One collected sample. Tier 0 pages keep `value` and `flags` only.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    /// The value of tier 0, the sum of the higher tiers.
    pub value: f64,
    pub min: f64,
    pub max: f64,
    pub count: u32,
    pub anomaly_count: u32,
    pub flags: SnFlags,
}

impl Sample {
    /// A single collected value.
    pub fn of(value: f64, flags: SnFlags) -> Self {
        Self {
            value,
            min: value,
            max: value,
            count: 1,
            anomaly_count: 0,
            flags,
        }
    }

    /// The sample of a slot nothing was collected for, as the store path fills gaps.
    pub const GAP: Self = Self {
        value: f64::NAN,
        min: f64::NAN,
        max: f64::NAN,
        count: 1,
        anomaly_count: 0,
        flags: SnFlags::NONE,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AppendError {
    #[error("the page was loaded from disk")]
    ReadOnly,
    #[error("the sample is for slot {expected}, the page is at slot {used}")]
    Misaligned { used: u32, expected: u32 },
    #[error("the page is full")]
    Full,
}

#[derive(Clone, Debug)]
enum Data {
    Array(Vec<u8>),
    Gorilla(Gorilla),
}

/// A page, collected in memory or loaded from an extent.
#[derive(Clone, Debug)]
pub struct Page {
    kind: PageType,
    used: u16,
    slots: u16,
    /// Every appended sample was a gap. Such a page is never written.
    all_empty: bool,
    loaded: bool,
    /// The counter before the first sample. Unused in ordinary pages.
    anchor: f64,
    data: Data,
}

impl Page {
    /// An empty page for collection, with room for `slots` samples.
    pub fn new(kind: PageType, slots: u16) -> Self {
        let data = match kind {
            _ if kind.is_gorilla() => Data::Gorilla(Gorilla::new()),
            _ => Data::Array(Vec::with_capacity(usize::from(slots) * kind.point_size())),
        };
        Self {
            kind,
            used: 0,
            slots,
            all_empty: true,
            loaded: false,
            anchor: 0.0,
            data,
        }
    }

    /// An empty page for the samples of a counter that stands at `anchor`.
    pub fn new_counter(kind: PageType, slots: u16, anchor: f64) -> Self {
        debug_assert!(kind.is_counter());
        Self {
            anchor,
            ..Self::new(kind, slots)
        }
    }

    /// A page from its stored bytes. `None` when they cannot be a page of this type.
    pub fn from_disk(kind: PageType, bytes: &[u8]) -> Option<Self> {
        let (header, samples) = bytes.split_at_checked(kind.header_len())?;
        let anchor = header.try_into().map_or(0.0, f64::from_le_bytes);
        if samples.is_empty() || samples.len() > usize::from(u16::MAX) {
            return None;
        }
        let (data, used) = if kind.is_gorilla() {
            let gorilla = Gorilla::from_bytes(samples)?;
            let entries = gorilla.entries();
            (Data::Gorilla(gorilla), entries as usize)
        } else {
            if !samples.len().is_multiple_of(kind.point_size()) {
                return None;
            }
            (
                Data::Array(samples.to_vec()),
                samples.len() / kind.point_size(),
            )
        };
        let used = u16::try_from(used).ok().filter(|&used| used != 0)?;
        Some(Self {
            kind,
            used,
            slots: used,
            all_empty: false,
            loaded: true,
            anchor,
            data,
        })
    }

    pub fn kind(&self) -> PageType {
        self.kind
    }
    /// Samples in the page.
    pub fn used(&self) -> u16 {
        self.used
    }
    /// Samples the page has room for.
    pub fn slots(&self) -> u16 {
        self.slots
    }
    /// The counter before the first sample, for counter pages.
    pub fn counter_anchor(&self) -> Option<f64> {
        self.kind.is_counter().then_some(self.anchor)
    }
    /// Nothing worth storing: no samples, or only gaps. The gaps of a counter page may hold a reset, so they count.
    pub fn is_empty(&self) -> bool {
        self.used == 0 || (self.all_empty && !self.kind.is_counter())
    }

    /// Appends the sample of slot `slot`, which must be the next one. Returns the bytes the page grew by.
    pub fn append(&mut self, slot: u32, sample: Sample) -> Result<usize, AppendError> {
        if self.loaded {
            return Err(AppendError::ReadOnly);
        }
        if u32::from(self.used) != slot {
            return Err(AppendError::Misaligned {
                used: u32::from(self.used),
                expected: slot,
            });
        }
        if self.used >= self.slots {
            return Err(AppendError::Full);
        }
        self.used += 1;

        let mut grown = 0;
        match &mut self.data {
            Data::Gorilla(gorilla) => {
                let number = self.kind.number(&sample);
                self.all_empty &= !number.exists();
                if gorilla.push(number.0) {
                    grown = gorilla::BUFFER_BYTES;
                }
            }
            Data::Array(bytes) => match self.kind {
                PageType::ArrayTier1 => {
                    bytes.extend_from_slice(&tier1_bytes(&sample));
                    self.all_empty &= sample.value.is_nan();
                }
                PageType::ArrayTier1Counter => {
                    bytes.extend_from_slice(&tier1_counter_bytes(&sample))
                }
                _ => {
                    let number = self.kind.number(&sample);
                    self.all_empty &= !number.exists();
                    bytes.extend_from_slice(&number.0.to_le_bytes());
                }
            },
        }
        Ok(grown)
    }

    /// The point of slot `at` of an array page.
    fn array_point(&self, bytes: &[u8], at: usize) -> Option<StoragePoint> {
        Some(match self.kind {
            PageType::ArrayTier1 => tier1_point(bytes.as_chunks().0.get(at)?),
            PageType::ArrayTier1Counter => tier1_counter_point(bytes.as_chunks().0.get(at)?),
            _ => {
                let raw = bytes.as_chunks().0.get(at)?;
                self.kind
                    .number_point(StorageNumber(u32::from_le_bytes(*raw)))
            }
        })
    }

    /// Bytes of memory the samples take.
    pub(crate) fn memory_len(&self) -> usize {
        size_of::<Self>()
            + match &self.data {
                Data::Array(bytes) => bytes.capacity(),
                Data::Gorilla(gorilla) => gorilla.byte_len(),
            }
    }

    /// Bytes the page takes in an extent.
    pub fn disk_len(&self) -> usize {
        if self.used == 0 {
            return 0;
        }
        let samples = match &self.data {
            Data::Gorilla(gorilla) => gorilla.byte_len(),
            Data::Array(bytes) => bytes.len(),
        };
        self.kind.header_len() + samples
    }

    /// Writes the stored form. `dst` must be exactly [`Self::disk_len`] bytes.
    pub fn write_to(&self, dst: &mut [u8]) {
        assert_eq!(dst.len(), self.disk_len());
        if self.used == 0 {
            return;
        }
        let (header, dst) = dst.split_at_mut(self.kind.header_len());
        if !header.is_empty() {
            header.copy_from_slice(&self.anchor.to_le_bytes());
        }
        match &self.data {
            Data::Gorilla(gorilla) => gorilla.write_to(dst),
            Data::Array(bytes) => dst.copy_from_slice(bytes),
        }
    }
}

/// Writes points to the front of `out` with the times of slots that follow each other. Returns how many there were.
fn stamp_times(
    points: impl Iterator<Item = StoragePoint>,
    mut end: Seconds,
    step: Seconds,
    out: &mut [StoragePoint],
) -> usize {
    let mut count = 0;
    // `out` comes first: when it is full, no point is taken from the reader and lost
    for (place, point) in out.iter_mut().zip(points) {
        *place = StoragePoint {
            start_time: end - step,
            end_time: end,
            ..if point.count == 0 {
                StoragePoint::GAP
            } else {
                point
            }
        };
        end += step;
        count += 1;
    }
    count
}

/// A read position in a page. It holds no reference, so a collected page can be appended to between reads.
#[derive(Clone, Debug)]
pub struct Cursor {
    position: u32,
    /// The samples the page had when the cursor was made.
    slots: u32,
    reader: Option<gorilla::Reader>,
    /// Of a counter page: the seconds between samples, and the counter at `position`. `None` once a record could
    /// not be read, because the counter is not known from there on.
    counter: Option<(Seconds, Option<f64>)>,
}

impl Cursor {
    /// A cursor whose first point is that of slot `position`. `update_every_s` is the time between the samples; the
    /// counters of counter pages depend on it.
    pub fn new(page: &Page, position: u32, update_every_s: u32) -> Self {
        let (slots, reader) = match &page.data {
            Data::Gorilla(gorilla) => {
                let slots = if page.loaded {
                    u32::from(page.slots)
                } else {
                    gorilla.entries()
                };
                (slots, Some(gorilla::Reader::new(gorilla)))
            }
            Data::Array(_) => (u32::from(page.used), None),
        };
        let mut cursor = Self {
            position: 0,
            slots,
            reader,
            counter: page
                .counter_anchor()
                .map(|anchor| (Seconds::from(update_every_s), Some(anchor))),
        };
        if cursor.counter.is_some() {
            while cursor.position < position.min(slots) {
                if cursor.next(page).is_none() {
                    break;
                }
            }
        } else if let (Data::Gorilla(gorilla), Some(reader)) = (&page.data, &mut cursor.reader) {
            reader.skip(gorilla, position.min(slots));
        }
        cursor.position = position;
        cursor
    }

    /// The slot the next point comes from.
    pub(crate) fn position(&self) -> u32 {
        self.position
    }

    /// Of a counter page: the counter before the next slot. `None` when it is not known.
    pub(crate) fn counter(&self) -> Option<f64> {
        self.counter
            .and_then(|(_, counter)| counter)
            .filter(|counter| counter.is_finite())
    }

    /// Writes the points of the next slots of `page` to the front of `out`, with their times: the first one ends at `end`,
    /// each later one `step` seconds after the one before. A slot without samples is a gap. Returns how many there
    /// were, fewer than asked for where [`next`](Self::next) has none.
    pub(crate) fn read(
        &mut self,
        page: &Page,
        end: Seconds,
        step: Seconds,
        out: &mut [StoragePoint],
    ) -> usize {
        // One loop for each frequent kind of page, so that the kind is not looked at for each sample. They give what `next` does.
        match (&page.data, &mut self.reader) {
            (Data::Gorilla(gorilla), Some(reader)) if self.counter.is_none() => {
                let left = self.slots.saturating_sub(self.position) as usize;
                let numbers = iter::from_fn(|| reader.read(gorilla)).take(left);
                let points = numbers.map(|number| ordinary_point(StorageNumber(number)));
                let count = stamp_times(points, end, step, out);
                self.position += count as u32;
                count
            }
            (Data::Array(bytes), _) if page.kind == PageType::ArrayTier1 => {
                let used = bytes
                    .as_chunks()
                    .0
                    .get(self.position as usize..self.slots as usize);
                let points = used.unwrap_or_default().iter().map(tier1_point);
                let count = stamp_times(points, end, step, out);
                self.position += count as u32;
                count
            }
            _ => stamp_times(iter::from_fn(|| self.next(page)), end, step, out),
        }
    }

    /// The point of the next slot of `page`, the page the cursor was made for. Its times are left zero: they
    /// belong to the query. `None` past the end, or where a damaged page stops decoding. In counter pages, points
    /// after a damaged record are gaps with [`SnFlags::COUNTER_INVALID`].
    pub fn next(&mut self, page: &Page) -> Option<StoragePoint> {
        if self.position >= self.slots {
            return None;
        }
        let at = self.position as usize;
        self.position += 1;
        if let Some((_, None)) = self.counter {
            return Some(INVALID_POINT);
        }
        let decoded = match &page.data {
            Data::Gorilla(gorilla) => self
                .reader
                .as_mut()
                .and_then(|reader| reader.read(gorilla))
                .map(|number| page.kind.number_point(StorageNumber(number))),
            Data::Array(bytes) => page.array_point(bytes, at),
        };
        let Some(mut point) = decoded else {
            // the reader may decode later values, but the counter has lost this one
            if let Some((_, counter)) = &mut self.counter {
                *counter = None;
            }
            return None;
        };
        if let Some((duration, counter)) = &mut self.counter {
            if point.flags.contains(SnFlags::COUNTER_INVALID) {
                *counter = None;
            } else if let Some(value) = counter {
                if !point.advance_counter(value, *duration, true) {
                    // unknown until a reset
                    *value = f64::NAN;
                    point.flags = point.flags.with(SnFlags::COUNTER_INVALID);
                } else if point.sum.is_finite() {
                    point.counter = *value;
                    point.flags = point.flags.with(SnFlags::COUNTER_VALUE_VALID);
                }
            }
        }
        Some(point)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `read` has loops of its own for the frequent kinds of pages.
    #[test]
    fn many_points_at_once_are_the_same_as_one_by_one() {
        const SLOTS: u16 = 200;
        const STEP: Seconds = 10;
        let sample = |slot: u16| {
            let flags = match slot % 7 {
                0 => SnFlags::RESET,
                1 => SnFlags::NONE,
                _ => SnFlags::NOT_ANOMALOUS,
            };
            let value = f64::from(slot) * 1.5;
            match slot % 5 {
                4 => Sample::GAP,
                _ => Sample {
                    min: value - 1.0,
                    max: value + 1.0,
                    count: 3,
                    anomaly_count: u32::from(slot % 4),
                    ..Sample::of(value, flags)
                },
            }
        };
        let compare = |page: &Page, start: u32, size: usize| {
            let end = |slot: u32| 1000 + STEP * Seconds::from(slot);
            let mut one_by_one = Cursor::new(page, start, STEP as u32);
            let expected: Vec<_> = iter::from_fn(|| one_by_one.next(page))
                .zip(start..)
                .map(|(point, slot)| StoragePoint {
                    start_time: end(slot) - STEP,
                    end_time: end(slot),
                    ..if point.count == 0 {
                        StoragePoint::GAP
                    } else {
                        point
                    }
                })
                .collect();
            assert_eq!(expected.len(), usize::from(SLOTS) - start as usize);

            let mut cursor = Cursor::new(page, start, STEP as u32);
            let (mut read, mut out) = (Vec::new(), vec![StoragePoint::UNSET; size]);
            loop {
                let count = cursor.read(page, end(cursor.position()), STEP, &mut out);
                read.extend_from_slice(&out[..count]);
                assert_eq!(cursor.position() as usize, start as usize + read.len());
                if count < size {
                    break;
                }
            }
            // as text, because a gap is not equal to itself
            let place = format!("{:?} from {start}, {size} at once", page.kind);
            assert_eq!(format!("{read:?}"), format!("{expected:?}"), "{place}");
        };
        for base in [PageType::Array32, PageType::ArrayTier1, PageType::Gorilla32] {
            for kind in [base, base.for_counter(true)] {
                let mut page = Page::new(kind, SLOTS);
                for slot in 0..SLOTS {
                    page.append(slot.into(), sample(slot)).unwrap();
                }
                let mut bytes = vec![0; page.disk_len()];
                page.write_to(&mut bytes);
                let loaded = Page::from_disk(kind, &bytes).unwrap();
                for page in [&page, &loaded] {
                    for start in [0, 1, 63, 64, 199, 200] {
                        for size in [1, 7, 64, 300] {
                            compare(page, start, size);
                        }
                    }
                }
            }
        }
    }
}
