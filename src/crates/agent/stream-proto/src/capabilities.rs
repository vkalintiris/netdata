// SPDX-License-Identifier: GPL-3.0-or-later
//! What the two ends of a stream can do (`stream-capabilities.[ch]`). The bits travel in the handshake and the names
//! in the stream path, so neither may change.

use std::fmt;

bitflags::bitflags! {
    /// A set of streaming capabilities.
    #[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
    pub struct Capabilities: u32 {
        /// The oldest protocol.
        const V1 = 1 << 3;
        /// The second protocol, with host labels.
        const V2 = 1 << 4;
        /// Version numbers 3, 4 and 5.
        const VN = 1 << 5;
        /// Capability bits instead of versions.
        const VCAPS = 1 << 6;
        const HLABELS = 1 << 7;
        const CLAIM = 1 << 8;
        const CLABELS = 1 << 9;
        const LZ4 = 1 << 10;
        const FUNCTIONS = 1 << 11;
        const REPLICATION = 1 << 12;
        const BINARY = 1 << 13;
        const INTERPOLATED = 1 << 14;
        const IEEE754 = 1 << 15;
        /// Never offered, but old nodes name it in the stream path.
        const DATA_WITH_ML = 1 << 16;
        const SLOTS = 1 << 18;
        const ZSTD = 1 << 19;
        const GZIP = 1 << 20;
        const BROTLI = 1 << 21;
        const PROGRESS = 1 << 22;
        const DYNCFG = 1 << 23;
        const NODE_ID = 1 << 24;
        const PATHS = 1 << 25;
        const ML_MODELS = 1 << 26;
        const FLOAT_BASELINE = 1 << 27;
        const FUNCTION_DEL = 1 << 28;
    }
}

/// Names in the order they are listed.
const NAMES: [(Capabilities, &str); 25] = [
    (Capabilities::V1, "V1"),
    (Capabilities::V2, "V2"),
    (Capabilities::VN, "VN"),
    (Capabilities::VCAPS, "VCAPS"),
    (Capabilities::HLABELS, "HLABELS"),
    (Capabilities::CLAIM, "CLAIM"),
    (Capabilities::CLABELS, "CLABELS"),
    (Capabilities::LZ4, "LZ4"),
    (Capabilities::FUNCTIONS, "FUNCTIONS"),
    (Capabilities::FUNCTION_DEL, "FUNCDEL"),
    (Capabilities::REPLICATION, "REPLICATION"),
    (Capabilities::BINARY, "BINARY"),
    (Capabilities::INTERPOLATED, "INTERPOLATED"),
    (Capabilities::IEEE754, "IEEE754"),
    (Capabilities::DATA_WITH_ML, "ML"),
    (Capabilities::ML_MODELS, "MLMODELS"),
    (Capabilities::DYNCFG, "DYNCFG"),
    (Capabilities::SLOTS, "SLOTS"),
    (Capabilities::ZSTD, "ZSTD"),
    (Capabilities::GZIP, "GZIP"),
    (Capabilities::BROTLI, "BROTLI"),
    (Capabilities::PROGRESS, "PROGRESS"),
    (Capabilities::NODE_ID, "NODEID"),
    (Capabilities::PATHS, "PATHS"),
    (Capabilities::FLOAT_BASELINE, "FLOATBASELINE"),
];

impl Capabilities {
    /// The compression algorithms, all built in.
    pub const COMPRESSIONS: Self = Self::LZ4
        .union(Self::ZSTD)
        .union(Self::BROTLI)
        .union(Self::GZIP);

    /// What this daemon offers, without the `disabled` ones (`stream_our_capabilities`).
    ///
    /// A child passes in `disabled` the compressions that failed for its parent, and [`Self::ML_MODELS`] when ML
    /// neither runs for the host nor arrives from the host's own child.
    pub fn ours(disabled: Self) -> Self {
        let all = NAMES
            .iter()
            .fold(Self::empty(), |all, (cap, _)| all.union(*cap));
        all.difference(Self::DATA_WITH_ML).difference(disabled)
    }

    /// The common set of `ours` and a peer that announced `version`: an old version number or the capability bits
    /// (`convert_stream_version_to_capabilities`).
    pub fn negotiate(version: i32, ours: Self) -> Self {
        let claim = Self::VN | Self::HLABELS | Self::CLAIM;
        let mut peer = match version {
            ..=1 => Self::V1,
            2 => Self::V2 | Self::HLABELS,
            3 => claim,
            4 => claim | Self::CLABELS,
            5 => claim | Self::CLABELS | Self::LZ4,
            bits => Self::from_bits_retain(bits as u32),
        };

        if peer.contains(Self::VCAPS) {
            peer.remove(Self::V1 | Self::V2 | Self::VN);
        }
        if peer.contains(Self::VN) {
            peer.remove(Self::V1 | Self::V2);
        }
        if peer.contains(Self::V2) {
            peer.remove(Self::V1);
        }

        let mut common = peer & ours;
        if !common.contains(Self::INTERPOLATED) {
            common.remove(Self::ML_MODELS);
        }
        common
    }

    /// The version number told to a peer that negotiates numbers (`stream_capabilities_to_vn`).
    pub(crate) fn old_version(self) -> i32 {
        if self.contains(Self::LZ4) {
            5
        } else if self.contains(Self::CLABELS) {
            4
        } else {
            3
        }
    }

    /// The names of the set, in the order they are listed.
    pub fn names(self) -> impl Iterator<Item = &'static str> {
        NAMES
            .iter()
            .filter(move |(cap, _)| self.contains(*cap))
            .map(|(_, name)| *name)
    }

    /// The capability of a name; empty for an unknown one.
    pub(crate) fn from_cap_name(name: &str) -> Self {
        NAMES
            .iter()
            .find(|(_, n)| *n == name)
            .map_or(Self::empty(), |(cap, _)| *cap)
    }
}

/// The names separated and followed by a space, as the logs show them.
impl fmt::Display for Capabilities {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.names().try_for_each(|name| write!(f, "{name} "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Expected values: compiled from stream-capabilities.c with all compressions enabled.
    #[test]
    fn our_capabilities_are_the_bits_of_c() {
        let ours = Capabilities::ours(Capabilities::empty());
        assert_eq!(ours.bits(), 0x1ffc_fff8);
        assert_eq!(ours.names().count(), 24);
    }

    #[test]
    fn versions_before_capabilities_are_negotiated_as_in_c() {
        let ours = Capabilities::ours(Capabilities::empty());
        let of = |v| Capabilities::negotiate(v, ours).to_string();
        assert_eq!(of(-1), "V1 ");
        assert_eq!(of(0), "V1 ");
        assert_eq!(of(2), "V2 HLABELS ");
        assert_eq!(of(3), "VN HLABELS CLAIM ");
        assert_eq!(of(4), "VN HLABELS CLAIM CLABELS ");
        assert_eq!(of(5), "VN HLABELS CLAIM CLABELS LZ4 ");
        // bits: VCAPS wins over the version flags, and models need interpolation
        assert_eq!(of(0x78 | 1 << 26), "VCAPS ");
        assert_eq!(Capabilities::negotiate(5, ours).old_version(), 5);
        assert_eq!(Capabilities::negotiate(3, ours).old_version(), 3);
    }
}
