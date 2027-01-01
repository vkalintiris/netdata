// SPDX-License-Identifier: GPL-3.0-or-later
//! The walk over the calls of a thread. The rules of Apple for arm64 demand that each function keeps a record of its call: two
//! numbers on the stack, the place of the record of the caller and the address to return to. The register `fp` has the place
//! of the last one. So the walk takes no lock, no memory and no table of an unwinder.

use std::ops::Range;

/// The bits of an address of a program. Those above can have a signature of the pointer.
const ADDRESS: u64 = (1 << 47) - 1;
const RECORD_SIZE: u64 = 16;

/// The stack of the calling thread. Async-signal-safe: for the calling thread both calls read a field of it.
pub fn stack_of_this_thread() -> Range<u64> {
    // SAFETY: always safe to call for the calling thread
    let (top, size) = unsafe {
        let this = libc::pthread_self();
        (
            libc::pthread_get_stackaddr_np(this) as usize as u64,
            libc::pthread_get_stacksize_np(this) as u64,
        )
    };
    top.saturating_sub(size)..top
}

/// Whether a record can be at an address: wholly in the stack, and where the rules put it.
pub fn is_record_in(stack: &Range<u64>, address: u64) -> bool {
    address.is_multiple_of(8)
        && address >= stack.start
        && address
            .checked_add(RECORD_SIZE)
            .is_some_and(|end| end <= stack.end)
}

/// Writes the addresses that the calls return to, innermost first, and tells how many.
///
/// `link` is the register `lr`, `record` the register `fp`. `read` gives the record at an address, `None` where none can be.
///
/// A function that has not made its record yet, or never does because it calls nothing, returns to `lr`. In others `lr` is
/// what their own last call returned to: then the function that was interrupted is twice in the list, which is better than to
/// miss its caller.
pub fn walk(
    link: u64,
    record: u64,
    out: &mut [u64],
    read: impl Fn(u64) -> Option<[u64; 2]>,
) -> usize {
    let mut count = 0;
    let mut add = |address: u64| {
        let Some(slot) = out.get_mut(count) else {
            return false;
        };
        *slot = address;
        count += 1;
        true
    };
    let (link, mut at) = (link & ADDRESS, record);
    let first = read(at).map_or(0, |[_, back]| back & ADDRESS);
    if link != 0 && link != first && !add(link) {
        return count;
    }
    while let Some([next, back]) = read(at) {
        let back = back & ADDRESS;
        // the stack grows down, so a caller is further up. The first function of a thread has no caller
        if back == 0 || !add(back) || next <= at {
            break;
        }
        at = next;
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stack from 1000 to 1100 with these records.
    fn walked<const N: usize>(link: u64, records: &[(u64, [u64; 2])], room: usize) -> [u64; N] {
        let stack = 1000..1100;
        let mut out = vec![0; room];
        let count = walk(link, 1000, &mut out, |at| {
            let found = records.iter().find(|(place, _)| *place == at);
            found
                .filter(|_| is_record_in(&stack, at))
                .map(|(_, record)| *record)
        });
        out[..count].try_into().unwrap()
    }

    #[test]
    fn records_lead_to_the_callers() {
        let records = [(1000, [1032, 7]), (1032, [1064, 8]), (1064, [0, 9])];
        assert_eq!(walked(7, &records, 9), [7, 8, 9]);
        // a function without a record of its own
        assert_eq!(walked(6, &records, 9), [6, 7, 8, 9]);
        assert_eq!(walked(6, &records, 2), [6, 7]);
        assert_eq!(walked(6, &records, 0), []);
        // with a signature
        assert_eq!(walked(7 | 1 << 60, &records, 9), [7, 8, 9]);
    }

    #[test]
    fn a_broken_stack_ends_the_walk() {
        // a ring, a place that is not aligned, one outside
        assert_eq!(
            walked(7, &[(1000, [1032, 7]), (1032, [1000, 8])], 9),
            [7, 8]
        );
        assert_eq!(walked(7, &[(1000, [1033, 7]), (1033, [0, 8])], 9), [7]);
        assert_eq!(walked(7, &[(1000, [1088, 7]), (1088, [0, 8])], 9), [7]);
        assert_eq!(walked(7, &[(1000, [0, 0])], 9), [7]);
        assert_eq!(walked(0, &[], 9), []);
    }

    #[test]
    fn a_thread_knows_its_stack() {
        let here = 0u64;
        let stack = stack_of_this_thread();
        assert!(stack.contains(&(&raw const here as usize as u64)));
    }
}
