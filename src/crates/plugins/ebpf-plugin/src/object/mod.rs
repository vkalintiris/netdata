// SPDX-License-Identifier: GPL-3.0-or-later
//! An ELF file with programs for the kernel: corrected so that `aya` reads it, and the list of its programs.

mod correct;
mod fields;
mod old_kernels;

use object::{
    LittleEndian as LE,
    elf::{FileHeader64, STT_FUNC},
    read::elf::FileHeader,
};

use crate::{
    kernel::{self, Kernel},
    points::{Hook, Point},
};

#[derive(Debug, thiserror::Error)]
pub enum BadObject {
    #[error("not a usable eBPF object file: {0}")]
    Elf(#[from] object::read::Error),
    #[error("not a usable eBPF object file: {0}")]
    Parts(#[from] aya_obj::ParseError),
    #[error("the tracepoint {tracepoint} has other fields here than the one at {offset}")]
    UnknownField { tracepoint: String, offset: usize },
}

pub struct ObjectFile {
    bytes: Vec<u8>,
}

impl ObjectFile {
    pub fn new(mut bytes: Vec<u8>, kernel: &Kernel) -> Result<Self, BadObject> {
        correct::syscall_sections(&mut bytes)?;
        correct::old_symbols(&mut bytes)?;
        fields::fit(&mut bytes, kernel::tracepoint_format)?;
        if !kernel.knows_types() {
            old_kernels::hide_types(&mut bytes)?;
        }
        Ok(Self { bytes })
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Every program of the file at the place that the name of its section tells: right for legacy files, which hold each counter once.
    /// Functions that not every kernel of the file's range has are optional.
    pub fn points(&self) -> Result<Vec<Point<'_>>, BadObject> {
        let header = FileHeader64::<LE>::parse(self.bytes())?;
        let sections = header.sections(LE, self.bytes())?;
        let symbols = sections.symbols(LE, self.bytes(), object::elf::SHT_SYMTAB)?;
        let mut points = Vec::new();
        for (index, symbol) in symbols.enumerate() {
            if symbol.st_type() != STT_FUNC {
                continue;
            }
            let Some(section) = symbols.symbol_section(LE, symbol, index)? else {
                continue;
            };
            let section = sections.section_name(LE, sections.section(section)?)?;
            let program = symbols.symbol_name(LE, symbol)?;
            if let (Ok(program), Some(hook)) = (
                str::from_utf8(program),
                str::from_utf8(section).ok().and_then(hook_of_section),
            ) {
                let mut point = Point::required(program, hook);
                point.required = !is_compatibility_hook(hook);
                if hook == Hook::Function("release_task") {
                    point = Point::required(program, Hook::Part("release_task")).or(program, hook);
                }
                if hook == Hook::Function("swap_readpage") {
                    // the new name of the same function, which Red Hat brought into 5.14
                    point = point.or(program, Hook::Function("swap_read_folio"));
                }
                points.push(point);
            }
        }
        Ok(points)
    }
}

fn hook_of_section(section: &str) -> Option<Hook<'_>> {
    let (kind, place) = section.split_once('/')?;
    match kind {
        "kprobe" | "kretprobe" => Some(match place.strip_prefix(correct::SYSCALL_MARK) {
            Some(call) => Hook::Syscall(call),
            None => Hook::Function(place),
        }),
        "tracepoint" => place
            .split_once('/')
            .map(|(category, name)| Hook::Tracepoint { category, name }),
        _ => None,
    }
}

fn is_compatibility_hook(hook: Hook) -> bool {
    matches!(
        hook,
        Hook::Function(
            "nfs4_file_open"
                | "blk_complete_request"
                | "swap_read_folio"
                | "swap_readpage"
                | "swap_writepage"
                | "__swap_writepage"
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::programs::CORE_FILES;

    #[test]
    fn sections_tell_the_place() {
        assert_eq!(
            hook_of_section("kprobe/vfs_read"),
            Some(Hook::Function("vfs_read"))
        );
        assert_eq!(
            hook_of_section("kretprobe/x/mount"),
            Some(Hook::Syscall("mount"))
        );
        assert_eq!(
            hook_of_section("tracepoint/irq/softirq_exit"),
            Some(Hook::Tracepoint {
                category: "irq",
                name: "softirq_exit"
            })
        );
        assert_eq!(hook_of_section("license"), None);
    }

    fn file_like_those_for_3_10() -> Vec<u8> {
        use object::{
            Architecture, BinaryFormat, Endianness, SectionKind, SymbolFlags, SymbolKind,
            SymbolScope,
            write::{Object, Symbol, SymbolSection},
        };
        let mut file = Object::new(BinaryFormat::Elf, Architecture::Bpf, Endianness::Little);
        let mut add = |section: &str, kind, symbols: &[(&str, u64)], length: usize| {
            let id = file.add_section(Vec::new(), section.as_bytes().to_vec(), kind);
            file.append_section_data(id, &vec![0; length], 8);
            for (name, value) in symbols {
                file.add_symbol(Symbol {
                    name: name.as_bytes().to_vec(),
                    value: *value,
                    size: 0,
                    kind: SymbolKind::Text,
                    scope: SymbolScope::Linkage,
                    weak: false,
                    section: SymbolSection::Section(id),
                    flags: SymbolFlags::Elf {
                        st_info: object::elf::STB_GLOBAL << 4,
                        st_other: 0,
                    },
                });
            }
        };
        add("ksyscall/mount", SectionKind::Text, &[("on_mount", 0)], 16);
        add(
            "kretsyscall/mount",
            SectionKind::Text,
            &[("after_mount", 0)],
            16,
        );
        add(
            "kprobe/swap_readpage",
            SectionKind::Text,
            &[("on_swap", 0)],
            16,
        );
        add("maps", SectionKind::Data, &[("one", 0), ("two", 28)], 56);
        file.write().unwrap()
    }

    #[test]
    fn a_corrected_file_tells_its_points() {
        let file = ObjectFile::new(file_like_those_for_3_10(), &kernel("6.1")).unwrap();
        let mut points = file.points().unwrap();
        points.sort_by_key(|p| p.one_of[0].program);
        assert_eq!(
            points,
            [
                Point::required("after_mount", Hook::Syscall("mount")),
                Point::required("on_mount", Hook::Syscall("mount")),
                Point::optional("on_swap", Hook::Function("swap_readpage"))
                    .or("on_swap", Hook::Function("swap_read_folio")),
            ]
        );
    }

    #[test]
    fn old_maps_get_their_size() {
        use object::read::elf::Sym;
        let file = ObjectFile::new(file_like_those_for_3_10(), &kernel("6.1")).unwrap();
        let header = FileHeader64::<LE>::parse(file.bytes()).unwrap();
        let symbols = header
            .sections(LE, file.bytes())
            .unwrap()
            .symbols(LE, file.bytes(), object::elf::SHT_SYMTAB)
            .unwrap();
        for map in ["one", "two"] {
            let symbol = symbols
                .iter()
                .find(|s| symbols.symbol_name(LE, s).unwrap() == map.as_bytes())
                .unwrap();
            assert_eq!(symbol.st_size(LE), 28, "{map}");
        }
    }

    fn kernel(release: &str) -> Kernel {
        Kernel::parse(release).unwrap()
    }

    #[test]
    fn files_for_old_kernels_have_no_types() {
        let what = "CO-RE files (NETDATA_EBPF_CORE_HEADERS at the build)";
        if !nd_test::has(what, !CORE_FILES.is_empty()) {
            return;
        }
        for (subject, file) in CORE_FILES {
            let new = ObjectFile::new(file.to_vec(), &kernel("6.1")).unwrap();
            let old = ObjectFile::new(file.to_vec(), &kernel("4.15")).unwrap();
            let parsed = |file: &ObjectFile| aya_obj::Object::parse(file.bytes()).unwrap();
            let (new, old) = (parsed(&new), parsed(&old));
            assert!(new.btf.is_some() && old.btf.is_none(), "{subject}");
            assert_eq!(new.maps.len(), old.maps.len());
            for (name, map) in new.maps {
                let numbers = |map: &aya_obj::Map| {
                    let sizes = (map.key_size(), map.value_size(), map.max_entries());
                    (map.map_type(), sizes, map.map_flags())
                };
                assert_eq!(numbers(&map), numbers(&old.maps[&name]), "{subject} {name}");
            }
        }
    }

    #[test]
    fn rubbish_is_refused() {
        assert!(ObjectFile::new(b"no ELF file".to_vec(), &kernel("6.1")).is_err());
        let mut cut = file_like_those_for_3_10();
        cut.truncate(cut.len() / 2);
        assert!(
            ObjectFile::new(cut, &kernel("6.1"))
                .and_then(|f| f.points().map(drop))
                .is_err()
        );
    }
}
