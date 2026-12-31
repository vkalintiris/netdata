// SPDX-License-Identifier: GPL-3.0-or-later
//! The unsafe part of stack traces: the walk over the frames and the list of the loaded modules.

use std::ffi::{CStr, c_int, c_void};

// of ELF, and so the same everywhere; `libc` has them for some systems only
const PT_LOAD: u32 = 1;
const PT_NOTE: u32 = 4;
const PF_X: u32 = 1;

/// The most of a build id that is kept: that of SHA-1.
pub(super) const BUILD_ID_MAX: usize = 20;

/// The most executable segments of one module that are looked at.
const NOTES_MAX: usize = 1024;

/// An executable or a shared library, as it is in memory.
pub(super) struct Module {
    pub(crate) name: String,
    /// What the addresses of its file are shifted by.
    pub(crate) base: u64,
    /// Its code, as addresses in memory.
    pub(crate) code: Vec<(u64, u64)>,
    /// In hexadecimal, empty when it has none.
    pub(crate) build_id: String,
}

/// Gives the instruction pointers of the calling thread to `frame`, innermost first, until it returns `false`.
///
/// Async-signal-safe after one first call, when the unwinder finds the frame tables of a module without a lock
/// (`_dl_find_object()` of glibc 2.35, static musl). Older libraries take the lock of the loader.
pub(super) fn walk(mut frame: impl FnMut(u64) -> bool) {
    // SAFETY: what "unsynchronized" leaves out is a lock of the `backtrace` crate, which guards its symbolizer and
    // the Windows debug library; the walk itself is that of the unwinder of the platform, which is thread-safe.
    unsafe { backtrace::trace_unsynchronized(|f| frame(f.ip() as u64)) };
}

/// The GNU build id in the notes of a segment.
fn build_id(notes: &[u8]) -> Option<String> {
    let word = |at: usize| {
        let bytes = notes.get(at..at.checked_add(4)?)?;
        Some(u32::from_ne_bytes(bytes.try_into().ok()?) as usize)
    };
    let mut at = 0;
    for _ in 0..NOTES_MAX {
        let (name_len, data_len, kind) = (word(at)?, word(at + 4)?, word(at + 8)?);
        let name = at + 12;
        let data = name.checked_add(name_len.checked_next_multiple_of(4)?)?;
        // NT_GNU_BUILD_ID of the owner "GNU"
        if kind == 3 && notes.get(name..name.checked_add(name_len)?)? == b"GNU\0" {
            let id = notes.get(data..data.checked_add(data_len.min(BUILD_ID_MAX))?)?;
            return Some(id.iter().map(|b| format!("{b:02x}")).collect());
        }
        at = data.checked_add(data_len.checked_next_multiple_of(4)?)?;
    }
    None
}

// the fields of a 32-bit build are narrower
#[allow(clippy::unnecessary_cast)]
unsafe extern "C" fn add(
    info: *mut libc::dl_phdr_info,
    _: libc::size_t,
    data: *mut c_void,
) -> c_int {
    // SAFETY: the loader gives a valid record for the time of the call, and `data` is the vector of modules().
    let (info, found) = unsafe { (&*info, &mut *data.cast::<Vec<Module>>()) };
    let base = info.dlpi_addr as u64;
    let name = if info.dlpi_name.is_null() {
        ""
    } else {
        // SAFETY: a name of the loader ends with a NUL.
        unsafe { CStr::from_ptr(info.dlpi_name) }
            .to_str()
            .unwrap_or("")
    };
    // without directories, which may tell who built or installed it
    let name = name.rsplit('/').next().unwrap_or_default();
    let mut module = Module {
        // the program comes first: glibc gives it no name, musl that of its file
        name: if found.is_empty() {
            "netdata".to_owned()
        } else {
            name.to_owned()
        },
        base,
        code: Vec::new(),
        build_id: String::new(),
    };
    let headers = if info.dlpi_phdr.is_null() {
        &[]
    } else {
        // SAFETY: the loader says that there are `dlpi_phnum` headers there.
        unsafe { std::slice::from_raw_parts(info.dlpi_phdr, usize::from(info.dlpi_phnum)) }
    };
    for header in headers {
        let start = base.wrapping_add(header.p_vaddr as u64);
        let size = header.p_memsz as u64;
        if header.p_type == PT_LOAD && header.p_flags & PF_X != 0 {
            module.code.push((start, start.saturating_add(size)));
        }
        // notes are read in memory, so they must be in what was loaded from the file
        let loaded = headers.iter().any(|load| {
            load.p_type == PT_LOAD
                && header.p_vaddr >= load.p_vaddr
                && header.p_vaddr + header.p_filesz <= load.p_vaddr + load.p_filesz
        });
        if header.p_type == PT_NOTE && loaded && module.build_id.is_empty() {
            // SAFETY: the segment is inside a loaded one, which stays mapped while the module is.
            let notes = unsafe {
                std::slice::from_raw_parts(start as usize as *const u8, header.p_filesz as usize)
            };
            module.build_id = build_id(notes).unwrap_or_default();
        }
    }
    found.push(module);
    0
}

/// The modules loaded now, the program first. It allocates and takes the lock of the loader: not for signal handlers.
pub(super) fn modules() -> Vec<Module> {
    let mut found: Vec<Module> = Vec::new();
    // SAFETY: the callback gets the pointer to `found`, which lives longer than the call.
    unsafe { libc::dl_iterate_phdr(Some(add), (&raw mut found).cast()) };
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_build_id_is_found_among_notes() {
        let note = |kind: u32, name: &[u8], data: &[u8]| {
            let mut bytes = Vec::new();
            for word in [name.len() as u32, data.len() as u32, kind] {
                bytes.extend(word.to_ne_bytes());
            }
            for part in [name, data] {
                bytes.extend(part);
                bytes.resize(bytes.len().next_multiple_of(4), 0);
            }
            bytes
        };
        let mut notes = note(1, b"GNU\0", &[0; 16]);
        notes.extend(note(3, b"GNU\0", &[0xab, 0x01]));
        assert_eq!(build_id(&notes).as_deref(), Some("ab01"));
        assert_eq!(build_id(&notes[..notes.len() - 4]), None);
        assert_eq!(build_id(&[0xff; 12]), None);
    }
}
