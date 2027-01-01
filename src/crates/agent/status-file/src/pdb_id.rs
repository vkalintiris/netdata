// SPDX-License-Identifier: GPL-3.0-or-later
//! Which PDB file belongs to a program of Windows: the linker writes the same id into both.

/// The most entries of the debug directory that are looked at; a linker writes up to five.
const ENTRIES_MAX: u32 = 32;
/// The size of an entry.
const ENTRY: u32 = 28;
const CODEVIEW: u32 = 2;

/// The id of the PDB file of a 64-bit image, written as symbol stores name their directories: the GUID without hyphens, then
/// the age. `read` copies what is at an offset of the image in memory, or says that it cannot.
pub(crate) fn pdb_id(read: impl Fn(u32, &mut [u8]) -> bool) -> Option<String> {
    let word = |at: Option<u32>| {
        let mut bytes = [0; 4];
        read(at?, &mut bytes).then(|| u32::from_le_bytes(bytes))
    };
    let header = word(Some(0x3c))?;
    let at = |offset: u32| header.checked_add(offset);
    // the mark of the optional header is that of 64 bits, which decides where the rest is
    let known = word(Some(header))?.to_le_bytes() == *b"PE\0\0" && word(at(24))? & 0xffff == 0x20b;
    // the debug directory is the seventh
    if !known || word(at(24 + 108))? < 7 {
        return None;
    }
    let (directory, size) = (word(at(24 + 160))?, word(at(24 + 164))?);
    (0..(size / ENTRY).min(ENTRIES_MAX)).find_map(|number| {
        let entry = directory.checked_add(number * ENTRY)?;
        if word(entry.checked_add(12))? != CODEVIEW {
            return None;
        }
        let data = word(entry.checked_add(20))?;
        let mut record = [0; 24];
        if !read(data, &mut record) {
            return None;
        }
        let guid = record.strip_prefix(b"RSDS")?;
        let (first, rest) = guid.split_first_chunk::<4>()?;
        let (second, rest) = rest.split_first_chunk::<2>()?;
        let (third, rest) = rest.split_first_chunk::<2>()?;
        let (last, age) = rest.split_first_chunk::<8>()?;
        Some(format!(
            "{:08X}{:04X}{:04X}{:016X}{:X}",
            u32::from_le_bytes(*first),
            u16::from_le_bytes(*second),
            u16::from_le_bytes(*third),
            u64::from_be_bytes(*last),
            u32::from_le_bytes(age.try_into().ok()?),
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(image: &[u8]) -> Option<String> {
        pdb_id(|at, out| {
            let at = at as usize;
            image
                .get(at..at + out.len())
                .map(|bytes| out.copy_from_slice(bytes))
                .is_some()
        })
    }

    #[test]
    fn the_id_is_that_of_a_symbol_store() {
        let mut image = vec![0; 0x400];
        let mut put = |at: usize, bytes: &[u8]| image[at..at + bytes.len()].copy_from_slice(bytes);
        put(0x3c, &[0x80, 0, 0, 0]);
        put(0x80, b"PE\0\0");
        put(0x98, &[0x0b, 0x02]);
        put(0x98 + 108, &[16]);
        put(0x98 + 160, &[0x00, 0x02, 0, 0, 56]);
        // the first entry is of another kind
        put(0x200 + 12, &[12]);
        put(0x200 + ENTRY as usize + 12, &[2]);
        put(0x200 + ENTRY as usize + 20, &[0x00, 0x03]);
        put(0x300, b"RSDS");
        put(
            0x304,
            &[
                0x78, 0x56, 0x34, 0x12, 0xbc, 0x0a, 0xef, 0xcd, 1, 2, 3, 4, 5, 6, 7, 8,
            ],
        );
        put(0x314, &[0x1a]);
        assert_eq!(
            id(&image).as_deref(),
            Some("123456780ABCCDEF01020304050607081A")
        );
        for end in [0, 0x90, 0x220, 0x310] {
            assert_eq!(id(&image[..end]), None);
        }
        image[0x98] = 0;
        assert_eq!(id(&image), None, "an image of 32 bits");
    }
}
