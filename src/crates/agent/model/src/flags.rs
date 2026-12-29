// SPDX-License-Identifier: GPL-3.0-or-later

/// Atomic access to the field `flags` of an object. Each change is one step and returns the flags before it.
macro_rules! atomic_flags {
    ($object:ty, $flags:ty) => {
        impl $object {
            pub fn flags(&self) -> $flags {
                <$flags>::from_bits_retain(self.flags.load(std::sync::atomic::Ordering::Acquire))
            }
            pub fn set_flags(&self, set: $flags) -> $flags {
                self.update_flags(set, <$flags>::empty())
            }
            pub fn clear_flags(&self, clear: $flags) -> $flags {
                self.update_flags(<$flags>::empty(), clear)
            }
            /// Clears, then sets, in one step.
            pub fn update_flags(&self, set: $flags, clear: $flags) -> $flags {
                use std::sync::atomic::Ordering::{AcqRel, Acquire};
                let mut old = self.flags.load(Acquire);
                while let Err(now) = self.flags.compare_exchange_weak(
                    old,
                    (old & !clear.bits()) | set.bits(),
                    AcqRel,
                    Acquire,
                ) {
                    old = now;
                }
                <$flags>::from_bits_retain(old)
            }
        }
    };
}
pub(crate) use atomic_flags;
