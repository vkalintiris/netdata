// SPDX-License-Identifier: GPL-3.0-or-later
//! Files for kernels that do not know types (BTF) yet, or not everywhere. `aya` sends them nevertheless: before 4.18 with each map, before
//! 5.0 with each program, and the kernel refuses all of it. The programs do not need them; only the maps are described by types. So the
//! maps get the older description, a few numbers, and the types are hidden.

use aya_obj::Object;
use object::{
    LittleEndian as LE, U32,
    elf::{FileHeader64, SHT_SYMTAB, SectionHeader64},
    read::elf::{FileHeader, SectionHeader, Sym},
};

use super::{BadObject, correct::range};

pub(super) fn hide_types(bytes: &mut [u8]) -> Result<(), BadObject> {
    let described = Object::parse(bytes)?.maps;
    let header = FileHeader64::<LE>::parse(&*bytes)?;
    let sections = header.sections(LE, &*bytes)?;
    let Some((index, maps)) = sections.section_by_name(LE, b".maps") else {
        return Ok(());
    };
    let Some(maps) = maps.file_range(LE).and_then(range) else {
        return Ok(());
    };

    let symbols = sections.symbols(LE, &*bytes, SHT_SYMTAB)?;
    let mut changes = Vec::new();
    for symbol in symbols.iter() {
        let name = str::from_utf8(symbols.symbol_name(LE, symbol)?).unwrap_or_default();
        let Some(map) = described.get(name) else {
            continue;
        };
        if usize::from(symbol.st_shndx(LE)) != index.0 {
            continue;
        }
        // the type, then the sizes: these are zeros in the file so far
        let numbers = [
            map.map_type(),
            map.key_size(),
            map.value_size(),
            map.max_entries(),
            map.map_flags(),
        ];
        let at = maps.start + symbol.st_value(LE) as usize;
        let numbers = numbers.iter().flat_map(|number| number.to_le_bytes());
        changes.push((at, numbers.collect::<Vec<u8>>()));
    }

    // `.maps` is the new description and `maps` the old one, and nobody looks for `BTF` without a dot
    let table = header.e_shoff.get(LE) as usize;
    for (index, section) in sections.iter().enumerate() {
        if matches!(
            sections.section_name(LE, section)?,
            b".maps" | b".BTF" | b".BTF.ext"
        ) {
            let without_dot = U32::<LE>::new(LE, section.sh_name(LE) + 1);
            let at = table + index * size_of::<SectionHeader64<LE>>();
            changes.push((at, object::pod::bytes_of(&without_dot).to_vec()));
        }
    }
    for (at, new) in changes {
        if let Some(place) = bytes.get_mut(at..at + new.len()) {
            place.copy_from_slice(&new);
        }
    }
    Ok(())
}
