// SPDX-License-Identifier: GPL-3.0-or-later

//! The counter types of `winperf.h`. A type is a set of bits: the width of the value, the clock it goes with, and
//! the arithmetic that turns raw numbers into what is shown.

/// The type of a counter as the block stores it. The names are those of `winperf.h` without `PERF_`, `COUNTER_` and
/// `_TYPE`.
///
/// The four `MULTI_TIMER` types are left out: no collector needs one, and Microsoft's own descriptions disagree on
/// the unit of the value and on where the number of timed items is. They have no [`Formula`], so they give a gap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CounterType(pub u32);

impl CounterType {
    pub const RAWCOUNT_HEX: Self = Self(0x0000_0000);
    pub const LARGE_RAWCOUNT_HEX: Self = Self(0x0000_0100);
    pub const TEXT: Self = Self(0x0000_0b00);
    pub const RAWCOUNT: Self = Self(0x0001_0000);
    pub const LARGE_RAWCOUNT: Self = Self(0x0001_0100);
    pub const DELTA: Self = Self(0x0040_0400);
    pub const LARGE_DELTA: Self = Self(0x0040_0500);
    pub const SAMPLE_COUNTER: Self = Self(0x0041_0400);
    pub const QUEUELEN: Self = Self(0x0045_0400);
    pub const LARGE_QUEUELEN: Self = Self(0x0045_0500);
    pub const QUEUELEN_100NS: Self = Self(0x0055_0500);
    pub const OBJ_TIME_QUEUELEN: Self = Self(0x0065_0500);
    pub const COUNTER: Self = Self(0x1041_0400);
    pub const BULK_COUNT: Self = Self(0x1041_0500);
    pub const RAW_FRACTION: Self = Self(0x2002_0400);
    pub const LARGE_RAW_FRACTION: Self = Self(0x2002_0500);
    pub const COUNTER_TIMER: Self = Self(0x2041_0500);
    pub const PRECISION_SYSTEM_TIMER: Self = Self(0x2047_0500);
    pub const TIMER_100NS: Self = Self(0x2051_0500);
    pub const PRECISION_100NS_TIMER: Self = Self(0x2057_0500);
    pub const OBJ_TIME_TIMER: Self = Self(0x2061_0500);
    pub const PRECISION_OBJECT_TIMER: Self = Self(0x2067_0500);
    pub const SAMPLE_FRACTION: Self = Self(0x20c2_0400);
    pub const COUNTER_TIMER_INV: Self = Self(0x2141_0500);
    pub const TIMER_100NS_INV: Self = Self(0x2151_0500);
    pub const AVERAGE_TIMER: Self = Self(0x3002_0400);
    pub const ELAPSED_TIME: Self = Self(0x3024_0500);
    pub const NODATA: Self = Self(0x4000_0200);
    pub const AVERAGE_BULK: Self = Self(0x4002_0500);
    pub const SAMPLE_BASE: Self = Self(0x4003_0401);
    pub const AVERAGE_BASE: Self = Self(0x4003_0402);
    pub const RAW_BASE: Self = Self(0x4003_0403);
    /// Also `PERF_PRECISION_TIMESTAMP`, the base of the precision timers.
    pub const LARGE_RAW_BASE: Self = Self(0x4003_0500);
    pub const HISTOGRAM: Self = Self(0x8000_0000);

    /// Bytes of the value by its type: 4 or 8; `None` for text and for types without a value.
    pub(crate) fn width(self) -> Option<usize> {
        match self.0 & 0x0300 {
            0x0000 => Some(4),
            0x0100 => Some(8),
            _ => None,
        }
    }

    /// A base serves the counter defined before it and is never shown.
    pub(crate) fn is_base(self) -> bool {
        self.0 & 0x000f_0000 == 0x0003_0000
    }

    pub(crate) fn clock(self) -> ClockSource {
        if self.0 & 0x0020_0000 != 0 {
            ClockSource::Object
        } else if self.0 & 0x0010_0000 != 0 {
            ClockSource::Nanos100
        } else {
            ClockSource::Ticks
        }
    }

    /// What to do with the raw numbers; `None` for bases, text, histograms and types that are not known.
    pub fn formula(self) -> Option<Formula> {
        Some(match self {
            Self::RAWCOUNT
            | Self::LARGE_RAWCOUNT
            | Self::RAWCOUNT_HEX
            | Self::LARGE_RAWCOUNT_HEX => Formula::Raw,
            Self::DELTA | Self::LARGE_DELTA => Formula::Delta,
            Self::COUNTER | Self::BULK_COUNT | Self::SAMPLE_COUNTER => Formula::Rate,
            Self::QUEUELEN
            | Self::LARGE_QUEUELEN
            | Self::QUEUELEN_100NS
            | Self::OBJ_TIME_QUEUELEN => Formula::QueueLength,
            Self::COUNTER_TIMER | Self::TIMER_100NS | Self::OBJ_TIME_TIMER => Formula::Percent,
            Self::PRECISION_SYSTEM_TIMER
            | Self::PRECISION_100NS_TIMER
            | Self::PRECISION_OBJECT_TIMER => Formula::PrecisionPercent,
            Self::COUNTER_TIMER_INV | Self::TIMER_100NS_INV => Formula::InversePercent,
            Self::SAMPLE_FRACTION => Formula::SampleFraction,
            Self::RAW_FRACTION | Self::LARGE_RAW_FRACTION => Formula::RawFraction,
            Self::AVERAGE_TIMER => Formula::AverageTime,
            Self::AVERAGE_BULK => Formula::AverageCount,
            Self::ELAPSED_TIME => Formula::Elapsed,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ClockSource {
    Ticks,
    Nanos100,
    Object,
}

/// The arithmetic of a counter type. N is the value, B the base, T the clock, F its ticks in a second; d is the
/// increase between two samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Formula {
    /// N.
    Raw,
    /// dN.
    Delta,
    /// dN / (dT / F): per second.
    Rate,
    /// dN / dT: the average length of a queue.
    QueueLength,
    /// 100 * dN / dT: the share of the time that something was busy.
    Percent,
    /// 100 * dN / dB, where the base is a time stamp of the provider.
    PrecisionPercent,
    /// 100 * (1 - dN / dT): N counts idle time, the value is the busy share.
    InversePercent,
    /// 100 * dN / dB.
    SampleFraction,
    /// 100 * N / B.
    RawFraction,
    /// (dN / F) / dB: seconds for each operation.
    AverageTime,
    /// dN / dB: for example bytes for each operation.
    AverageCount,
    /// (T - N) / F: seconds since N.
    Elapsed,
}
