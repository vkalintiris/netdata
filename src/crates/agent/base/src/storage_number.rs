// SPDX-License-Identifier: GPL-3.0-or-later
//! The 32-bit number of tier 0. It is stored on disk and sent to other tools, so packing must match the C daemon to
//! the last bit.
//!
//! Bits, from the top: sign, multiply (else divide), exponent (3 bits), base 100 (else 10), reset, not anomalous,
//! and 24 bits of value.

/// Flags that travel with a stored value.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(transparent)]
pub struct SnFlags(pub u32);

impl SnFlags {
    pub const NONE: Self = Self(0);
    /// The anomaly bit is stored inverted: a missing flag means anomalous.
    pub const NOT_ANOMALOUS: Self = Self(1 << 24);
    /// The counter was reset or overflowed.
    pub const RESET: Self = Self(1 << 25);
    /// The flags a collector may set. The rest belong to the number format.
    pub const USER: Self = Self(Self::NOT_ANOMALOUS.0 | Self::RESET.0);
    pub const DEFAULT: Self = Self::NOT_ANOMALOUS;

    // What a decoded point says about itself. These bits are never part of a packed number.
    /// The value is shown negative. Counter pages store magnitudes.
    pub const NEGATIVE_PRESENTATION: Self = Self(1);
    pub const HAS_GAP: Self = Self(1 << 1);
    pub const COUNT_UNKNOWN: Self = Self(1 << 2);
    pub const ANOMALY_COUNT_UNKNOWN: Self = Self(1 << 3);
    pub const GAP_UNKNOWN: Self = Self(1 << 4);
    pub const RESET_UNKNOWN: Self = Self(1 << 5);
    /// `StoragePoint::counter` is set.
    pub const COUNTER_VALUE_VALID: Self = Self(1 << 6);
    /// The counter cannot be followed over this point.
    pub const COUNTER_INVALID: Self = Self(1 << 7);
    /// The point is the rate of a counter.
    pub const COUNTER_SOURCE: Self = Self(1 << 8);
    pub const ORDINARY_SOURCE: Self = Self(1 << 9);
    pub const SOURCE: Self = Self(Self::COUNTER_SOURCE.0 | Self::ORDINARY_SOURCE.0);
    /// What counter pages of the higher tiers store.
    pub const COUNTER_DISK: Self = Self(
        Self::USER.0 | Self::NEGATIVE_PRESENTATION.0 | Self::HAS_GAP.0 | Self::ROLLUP_UNKNOWN.0,
    );
    /// What ordinary pages of the higher tiers cannot tell.
    pub const ROLLUP_UNKNOWN: Self = Self(
        Self::COUNT_UNKNOWN.0
            | Self::ANOMALY_COUNT_UNKNOWN.0
            | Self::GAP_UNKNOWN.0
            | Self::RESET_UNKNOWN.0,
    );

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
    #[must_use]
    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }
}

impl std::fmt::Debug for SnFlags {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SnFlags({:#010x})", self.0)
    }
}

const BASE_100: u32 = 1 << 26;
const MULTIPLY: u32 = 1 << 30;
const NEGATIVE: u32 = 1 << 31;
const VALUE_MASK: u32 = 0x00ff_ffff;
const VALUE_MAX: f64 = 0x00ff_ffff as f64;
/// Below this, a value can be multiplied by 10 and still fit in 24 bits.
const SCALE_UP_BELOW: f64 = 0x0019_999e as f64;

/// Indexed by base 100, multiply and exponent. The C daemon computes the divisors as `1 / 10^i`; the literal
/// divisions keep the same rounding.
const FACTORS: [f64; 32] = [
    1.0,
    1.0 / 1e1,
    1.0 / 1e2,
    1.0 / 1e3,
    1.0 / 1e4,
    1.0 / 1e5,
    1.0 / 1e6,
    1.0 / 1e7, //
    1.0,
    1e1,
    1e2,
    1e3,
    1e4,
    1e5,
    1e6,
    1e7, //
    1.0,
    1.0 / 1e2,
    1.0 / 1e4,
    1.0 / 1e6,
    1.0 / 1e8,
    1.0 / 1e10,
    1.0 / 1e12,
    1.0 / 1e14, //
    1.0,
    1e2,
    1e4,
    1e6,
    1e8,
    1e10,
    1e12,
    1e14,
];

/// A packed tier 0 value.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct StorageNumber(pub u32);

impl StorageNumber {
    /// The slot of a missing value. An anomalous zero packs to 0, so the two stay distinct.
    pub const EMPTY: Self = Self(BASE_100);

    pub fn pack(value: f64, flags: SnFlags) -> Self {
        if !value.is_finite() {
            return Self::EMPTY;
        }
        let mut raw = flags.0 & SnFlags::USER.0;
        if value == 0.0 || value.is_subnormal() {
            return Self(raw);
        }

        let mut n = value;
        if n < 0.0 {
            raw |= NEGATIVE;
            n = -n;
        }
        let mut factor = 10.0;
        if n / 10_000_000.0 > VALUE_MAX {
            factor = 100.0;
            raw |= BASE_100;
        }

        let mut exponent = 0u32;
        while exponent < 7 && n > VALUE_MAX {
            n /= factor;
            exponent += 1;
        }
        if exponent > 0 {
            raw |= MULTIPLY | (exponent << 27);
            if n > VALUE_MAX {
                return Self(raw | VALUE_MASK);
            }
        } else {
            while exponent < 7 && n < SCALE_UP_BELOW {
                n *= 10.0;
                exponent += 1;
            }
            if n > VALUE_MAX {
                n /= 10.0;
                exponent -= 1;
            }
            raw |= exponent << 27;
        }
        // C adds the rounded value, and lrint() rounds ties to even.
        Self(raw.wrapping_add(n.round_ties_even() as u32))
    }

    /// The value, or NaN for an empty slot.
    pub fn unpack(self) -> f64 {
        if self == Self::EMPTY {
            return f64::NAN;
        }
        let sign = if self.0 & NEGATIVE != 0 { -1.0 } else { 1.0 };
        let index = usize::from(self.0 & BASE_100 != 0) * 16
            + usize::from(self.0 & MULTIPLY != 0) * 8
            + ((self.0 >> 27) & 7) as usize;
        sign * FACTORS[index] * f64::from(self.0 & VALUE_MASK)
    }

    pub const fn exists(self) -> bool {
        self.0 != Self::EMPTY.0
    }
    pub const fn is_reset(self) -> bool {
        self.0 & SnFlags::RESET.0 != 0
    }
    pub const fn is_anomalous(self) -> bool {
        self.exists() && self.0 & SnFlags::NOT_ANOMALOUS.0 == 0
    }
    pub const fn flags(self) -> SnFlags {
        SnFlags(self.0 & SnFlags::USER.0)
    }

    /// The number of a counter page: the magnitude, with the sign as presentation. Unlike in ordinary pages a gap
    /// keeps its flags, so that a reset is not lost with a missing value.
    pub fn pack_counter(value: f64, flags: SnFlags) -> Self {
        let mut raw = Self::pack(value.abs(), flags).0;
        if !value.is_finite() {
            raw |= flags.0 & SnFlags::USER.0;
        }
        if flags.contains(SnFlags::NEGATIVE_PRESENTATION)
            || (value.is_finite() && value.is_sign_negative())
        {
            raw |= NEGATIVE;
        }
        Self(raw)
    }
    /// Whether a number of a counter page is a gap.
    pub const fn is_counter_gap(self) -> bool {
        self.0 & !(SnFlags::USER.0 | NEGATIVE) == Self::EMPTY.0
    }
    pub const fn is_negative(self) -> bool {
        self.0 & NEGATIVE != 0
    }
}

impl std::fmt::Debug for StorageNumber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "StorageNumber({:#010x} = {})", self.0, self.unpack())
    }
}

/// A point of the higher tiers, in the layout of the database files.
#[derive(Clone, Copy, PartialEq, Debug)]
#[repr(C)]
pub struct StorageNumberTier1 {
    pub sum: f32,
    pub min: f32,
    pub max: f32,
    pub count: u16,
    pub anomaly_count: u16,
}

const _: () = assert!(size_of::<StorageNumberTier1>() == 16);
