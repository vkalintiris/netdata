// SPDX-License-Identifier: GPL-3.0-or-later
//! Pages of samples of one metric: what collection appends to, what extents store and queries read.

pub mod gorilla;

use nd_base::{STORAGE_TIERS, SnFlags, StorageNumber, StorageNumberTier1, StoragePoint};

use gorilla::Gorilla;

/// The largest page a tier collects, in bytes of plain array form (C: `tier_page_size`).
pub const TIER_PAGE_SIZE: [usize; STORAGE_TIERS] = [4096, 2048, 384, 384, 384];

/// How the samples of a page are encoded. The numbers are stored on disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum PageType {
    /// One [`StorageNumber`] per slot.
    Array32 = 0,
    /// One [`StorageNumberTier1`] per slot: the higher tiers.
    ArrayTier1 = 1,
    /// [`StorageNumber`]s, Gorilla encoded.
    Gorilla32 = 2,
}

impl PageType {
    pub const fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Array32),
            1 => Some(Self::ArrayTier1),
            2 => Some(Self::Gorilla32),
            _ => None,
        }
    }

    /// Bytes of one decoded slot.
    pub const fn point_size(self) -> usize {
        match self {
            Self::Array32 | Self::Gorilla32 => 4,
            Self::ArrayTier1 => size_of::<StorageNumberTier1>(),
        }
    }
}

/// One collected sample. Tier 0 pages keep `value` and `flags` only.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    /// The value of tier 0, the sum of the higher tiers.
    pub value: f64,
    pub min: f64,
    pub max: f64,
    pub count: u16,
    pub anomaly_count: u16,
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
    data: Data,
}

impl Page {
    /// An empty page for collection, with room for `slots` samples.
    pub fn new(kind: PageType, slots: u16) -> Self {
        let data = match kind {
            PageType::Gorilla32 => Data::Gorilla(Gorilla::new()),
            _ => Data::Array(Vec::with_capacity(usize::from(slots) * kind.point_size())),
        };
        Self {
            kind,
            used: 0,
            slots,
            all_empty: true,
            loaded: false,
            data,
        }
    }

    /// A page from its stored bytes. `None` when they cannot be a page of this type.
    pub fn from_disk(kind: PageType, bytes: &[u8]) -> Option<Self> {
        if bytes.len() < kind.point_size() {
            return None;
        }
        let (data, used) = match kind {
            PageType::Gorilla32 => {
                let gorilla = Gorilla::from_bytes(bytes)?;
                let entries = gorilla.entries();
                (Data::Gorilla(gorilla), entries)
            }
            _ => (
                Data::Array(bytes.to_vec()),
                (bytes.len() / kind.point_size()) as u32,
            ),
        };
        // C keeps the count in 16 bits
        let used = used as u16;
        Some(Self {
            kind,
            used,
            slots: used,
            all_empty: false,
            loaded: true,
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
    /// Nothing worth storing: no samples, or only gaps.
    pub fn is_empty(&self) -> bool {
        self.used == 0 || self.all_empty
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
                let number = StorageNumber::pack(sample.value, sample.flags);
                self.all_empty &= !number.exists();
                if gorilla.push(number.0) {
                    grown = gorilla::BUFFER_BYTES;
                }
            }
            Data::Array(bytes) if self.kind == PageType::ArrayTier1 => {
                bytes.extend_from_slice(&(sample.value as f32).to_le_bytes());
                bytes.extend_from_slice(&(sample.min as f32).to_le_bytes());
                bytes.extend_from_slice(&(sample.max as f32).to_le_bytes());
                bytes.extend_from_slice(&sample.count.to_le_bytes());
                bytes.extend_from_slice(&sample.anomaly_count.to_le_bytes());
                self.all_empty &= sample.value.is_nan();
            }
            Data::Array(bytes) => {
                let number = StorageNumber::pack(sample.value, sample.flags);
                self.all_empty &= !number.exists();
                bytes.extend_from_slice(&number.0.to_le_bytes());
            }
        }
        Ok(grown)
    }

    /// Bytes the page takes in an extent.
    pub fn disk_len(&self) -> usize {
        if self.used == 0 {
            return 0;
        }
        match &self.data {
            Data::Gorilla(gorilla) => gorilla.byte_len(),
            Data::Array(bytes) => usize::from(self.used) * self.kind.point_size().min(bytes.len()),
        }
    }

    /// Writes the stored form. `dst` must be exactly [`Self::disk_len`] bytes.
    pub fn write_to(&self, dst: &mut [u8]) {
        assert_eq!(dst.len(), self.disk_len());
        if self.used == 0 {
            return;
        }
        match &self.data {
            Data::Gorilla(gorilla) => gorilla.write_to(dst),
            Data::Array(bytes) => dst.copy_from_slice(&bytes[..dst.len()]),
        }
    }
}

/// A read position in a page. It holds no reference, so a collected page can be appended to between reads.
#[derive(Clone, Debug)]
pub struct Cursor {
    position: u32,
    /// The samples the page had when the cursor was made.
    slots: u32,
    reader: Option<gorilla::Reader>,
}

impl Cursor {
    /// A cursor whose first point is that of slot `position`.
    pub fn new(page: &Page, position: u32) -> Self {
        let (slots, reader) = match &page.data {
            Data::Gorilla(gorilla) => {
                let slots = if page.loaded {
                    u32::from(page.slots)
                } else {
                    gorilla.entries()
                };
                let mut reader = gorilla::Reader::new(gorilla);
                for _ in 0..position.min(slots) {
                    if reader.read(gorilla).is_none() {
                        break;
                    }
                }
                (slots, Some(reader))
            }
            Data::Array(_) => (u32::from(page.used), None),
        };
        Self {
            position,
            slots,
            reader,
        }
    }

    /// The slot the next point comes from.
    pub fn position(&self) -> u32 {
        self.position
    }

    /// The point of the next slot of `page`, the page the cursor was made for. Its times are left zero: they
    /// belong to the query. `None` past the end, or where a damaged page stops decoding.
    pub fn next(&mut self, page: &Page) -> Option<StoragePoint> {
        if self.position >= self.slots {
            return None;
        }
        let at = self.position as usize;
        self.position += 1;
        match &page.data {
            Data::Gorilla(gorilla) => {
                let number = self.reader.as_mut()?.read(gorilla)?;
                Some(number_point(StorageNumber(number)))
            }
            Data::Array(bytes) if page.kind == PageType::ArrayTier1 => {
                let raw = bytes.get(at * 16..at * 16 + 16)?;
                let float =
                    |i: usize| f32::from_le_bytes(raw[i..i + 4].try_into().expect("4 bytes"));
                let short =
                    |i: usize| u16::from_le_bytes(raw[i..i + 2].try_into().expect("2 bytes"));
                let anomaly_count = short(14);
                Some(StoragePoint {
                    sum: f64::from(float(0)),
                    min: f64::from(float(4)),
                    max: f64::from(float(8)),
                    count: u32::from(short(12)),
                    anomaly_count: u32::from(anomaly_count),
                    flags: if anomaly_count != 0 {
                        SnFlags::NONE
                    } else {
                        SnFlags::NOT_ANOMALOUS
                    },
                    start_time: 0,
                    end_time: 0,
                })
            }
            Data::Array(bytes) => {
                let raw = bytes.get(at * 4..at * 4 + 4)?;
                let number = u32::from_le_bytes(raw.try_into().expect("4 bytes"));
                Some(number_point(StorageNumber(number)))
            }
        }
    }
}

fn number_point(number: StorageNumber) -> StoragePoint {
    let value = number.unpack();
    StoragePoint {
        min: value,
        max: value,
        sum: value,
        start_time: 0,
        end_time: 0,
        count: 1,
        anomaly_count: u32::from(number.is_anomalous()),
        flags: number.flags(),
    }
}
