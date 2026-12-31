// SPDX-License-Identifier: GPL-3.0-or-later
//! Two corrections of the file in memory, without which `aya` refuses it or finds nothing in it. Both keep the length of everything.

use std::ops::Range;

use object::{
    LittleEndian as LE, SectionIndex,
    elf::{
        FileHeader64, SHF_EXECINSTR, SHT_SYMTAB, STB_GLOBAL, STT_FUNC, STT_NOTYPE, STT_OBJECT,
        Sym64,
    },
    read::elf::{FileHeader, SectionHeader, Sym},
};

use super::BadObject;

/// Marks a section `kprobe/x/mount` that was `ksyscall/mount`. No function of the kernel has a `/` in its name.
pub(super) const SYSCALL_MARK: &str = "x/";

const RENAMES: [(&[u8], &[u8]); 2] = [
    (b"ksyscall/", b"kprobe/x/"),
    (b"kretsyscall/", b"kretprobe/x/"),
];

/// `aya` does not know the kinds `ksyscall` and `kretsyscall` of libbpf. They are probes like others, at a function whose name libbpf finds.
pub(super) fn syscall_sections(bytes: &mut [u8]) -> Result<(), BadObject> {
    let header = FileHeader64::<LE>::parse(&*bytes)?;
    let names = header.section_strings_index(LE, &*bytes)?;
    let names = header.sections(LE, &*bytes)?.section(names)?.file_range(LE);
    let Some(names) = names.and_then(range).and_then(|names| bytes.get_mut(names)) else {
        return Ok(());
    };
    for (from, to) in RENAMES {
        let mut rest = &mut *names;
        while let Some(at) = rest.windows(from.len()).position(|w| w == from) {
            let (name, after) = rest.split_at_mut(at).1.split_at_mut(from.len());
            name.copy_from_slice(to);
            rest = after;
        }
    }
    Ok(())
}

/// Compilers gave the symbols of the files for Linux 3.10 neither a length nor, for functions, a type. Without them `aya` refuses the maps
/// and sees no programs. In these files each function has a section of its own, and the maps share one, all with the same length.
pub(super) fn old_symbols(bytes: &mut [u8]) -> Result<(), BadObject> {
    let header = FileHeader64::<LE>::parse(&*bytes)?;
    let sections = header.sections(LE, &*bytes)?;
    let Some((maps, section)) = sections.section_by_name(LE, b"maps") else {
        return Ok(());
    };
    let symbols = sections.symbols(LE, &*bytes, SHT_SYMTAB)?;
    let Some(table) = sections
        .section(symbols.section())?
        .file_range(LE)
        .and_then(range)
    else {
        return Ok(());
    };

    let bare: Vec<_> = symbols
        .enumerate()
        .filter(|(_, s)| {
            s.st_bind() == STB_GLOBAL && s.st_type() == STT_NOTYPE && s.st_size(LE) == 0
        })
        .map(|(index, s)| (index.0, usize::from(s.st_shndx(LE)), s.st_value(LE)))
        .collect();
    let count_of_maps = bare.iter().filter(|(_, at, _)| *at == maps.0).count() as u64;
    let size_of_map = section.sh_size(LE).checked_div(count_of_maps).unwrap_or(0);

    let mut changes = Vec::new();
    for (index, at, value) in bare {
        if at == maps.0 {
            changes.push((index, STT_OBJECT, size_of_map));
        } else if let Ok(section) = sections.section(SectionIndex(at))
            && section.sh_flags(LE) & u64::from(SHF_EXECINSTR) != 0
        {
            changes.push((index, STT_FUNC, section.sh_size(LE).saturating_sub(value)));
        }
    }
    for (index, kind, size) in changes {
        let symbol = bytes.get_mut(table.start + index * size_of::<Sym64<LE>>()..);
        if let Some(Ok((symbol, _))) = symbol.map(object::pod::from_bytes_mut::<Sym64<LE>>) {
            symbol.set_st_info(STB_GLOBAL, kind);
            symbol.st_size.set(LE, size);
        }
    }
    Ok(())
}

pub(super) fn range((start, length): (u64, u64)) -> Option<Range<usize>> {
    let start = usize::try_from(start).ok()?;
    Some(start..start.checked_add(usize::try_from(length).ok()?)?)
}
