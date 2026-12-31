// SPDX-License-Identifier: GPL-3.0-or-later
//! Corrects where programs of tracepoints find the fields of their event.
//!
//! A program of a tracepoint gets the event as bytes: some fields that all events have, 8 bytes in all, and then its own. The offsets are
//! fixed when the program is compiled. Red Hat gave the kernels of EL 9 one more common field, so all others moved, and an unchanged
//! program would read the wrong number. The kernel tells in the file `format` of each tracepoint where the fields are.
//!
//! An example, `irq/softirq_entry` with its one field `vec`:
//!
//! ```text
//! the program was compiled for   field:unsigned int vec;  offset:8;   and has   r1 = *(u32 *)(r6 + 8)
//! EL 9 says in `format`          field:unsigned int vec;  offset:12;  so it gets r1 = *(u32 *)(r6 + 12)
//! ```
//!
//! `moves` finds the pair 8 → 12 from `format`, `reads_of_event` finds the instruction, because `r6` holds the address of the event there.

use object::{
    LittleEndian as LE,
    elf::FileHeader64,
    read::elf::{FileHeader, SectionHeader},
};

use super::{BadObject, correct::range, hook_of_section};
use crate::points::Hook;

/// Where the fields of an event begin that are not common to all.
const OWN_FIELDS: usize = 8;

/// `format` gives the description of a tracepoint, by category and name.
pub(super) fn fit(
    bytes: &mut [u8],
    format: impl Fn(&str, &str) -> Option<String>,
) -> Result<(), BadObject> {
    let header = FileHeader64::<LE>::parse(&*bytes)?;
    let sections = header.sections(LE, &*bytes)?;
    let mut changes = Vec::new();
    for section in sections.iter() {
        let name = str::from_utf8(sections.section_name(LE, section)?).unwrap_or_default();
        let Some(Hook::Tracepoint { category, name }) = hook_of_section(name) else {
            continue;
        };
        let Some(code) = section.file_range(LE).and_then(range) else {
            continue;
        };
        let reads = bytes
            .get(code.clone())
            .map(reads_of_event)
            .unwrap_or_default();
        if reads.is_empty() {
            continue;
        }
        // without a description there is no such tracepoint either, and attaching tells that better
        let Some(moves) = format(category, name).and_then(|format| moves(&format)) else {
            continue;
        };
        for read in reads {
            let to = moves.iter().find(|(from, _)| *from == read.offset);
            let (_, to) = to.ok_or_else(|| BadObject::UnknownField {
                tracepoint: name.into(),
                offset: read.offset,
            })?;
            changes.push((code.start + read.at, *to));
        }
    }
    for (at, to) in changes {
        // the offsets of events are small, so the lower half of 32 bits is enough
        if let (Some(place), Ok(to)) = (bytes.get_mut(at..at + 2), u16::try_from(to)) {
            place.copy_from_slice(&to.to_le_bytes());
        }
    }
    Ok(())
}

/// For each own field where a program expects it and where it is. None when they did not move.
fn moves(format: &str) -> Option<Vec<(usize, usize)>> {
    let mut expected = OWN_FIELDS;
    let mut moves = Vec::new();
    for line in format.lines() {
        let Some(field) = Field::parse(line) else {
            continue;
        };
        if field.is_common {
            continue;
        }
        expected = expected.next_multiple_of(field.alignment);
        moves.push((expected, field.offset));
        expected += field.size;
    }
    let has_moved = moves.iter().any(|(from, to)| from != to);
    has_moved.then_some(moves)
}

struct Field {
    is_common: bool,
    offset: usize,
    size: usize,
    alignment: usize,
}

impl Field {
    /// A line as `field:char comm[16]; offset:12; size:16; signed:1;`.
    fn parse(line: &str) -> Option<Self> {
        let mut parts = line.trim().split(';').map(str::trim);
        let declaration = parts.next()?.strip_prefix("field:")?;
        let offset = parts.next()?.strip_prefix("offset:")?.parse().ok()?;
        let size: usize = parts.next()?.strip_prefix("size:")?.parse().ok()?;
        let name = declaration.rsplit(' ').next()?;
        // an array begins where one of its elements can
        let elements = name
            .split_once('[')
            .and_then(|(_, rest)| rest.strip_suffix(']')?.parse().ok())
            .unwrap_or(1);
        let alignment = size.checked_div(elements)?;
        Some(Self {
            is_common: name.starts_with("common_"),
            offset,
            size,
            alignment: if alignment.is_power_of_two() && alignment <= 8 {
                alignment
            } else {
                1
            },
        })
    }
}

/// A place in the code of a program that has the offset of a field.
#[derive(Debug, PartialEq, Eq)]
struct Read {
    /// Bytes from the beginning of the code to the number.
    at: usize,
    offset: usize,
}

/// Follows the address of the event, which a program gets in register 1, through the registers. Programs read what they need of the event
/// before anything else, so jumps do not matter.
fn reads_of_event(code: &[u8]) -> Vec<Read> {
    const MOVE: u8 = 0xbf;
    const ADD_NUMBER: u8 = 0x07;
    const CALL: u8 = 0x85;
    let is_load = |operation: u8| operation & 0x07 == 0x01;
    let is_arithmetic = |operation: u8| matches!(operation & 0x07, 0x00 | 0x04 | 0x07);

    // one bit for each register that has the address
    let mut event: u16 = 1 << 1;
    let mut reads = Vec::new();
    for (index, instruction) in code.as_chunks::<8>().0.iter().enumerate() {
        let [operation, registers, offset @ .., _, _, _, _] = *instruction;
        let [_, _, _, _, number @ ..] = *instruction;
        let (to, from) = (1 << (registers & 15), 1 << (registers >> 4));
        let mut read = |place: usize, offset: i32| {
            reads.extend(usize::try_from(offset).ok().map(|offset| Read {
                at: index * 8 + place,
                offset,
            }));
        };
        match operation {
            MOVE if event & from != 0 => {
                event |= to;
                continue;
            }
            // the address of a field, for a function that copies it
            ADD_NUMBER if event & to != 0 => read(4, i32::from_le_bytes(number)),
            // functions leave nothing in the first registers
            CALL => event &= !0b11_1111,
            _ if is_load(operation) && event & from != 0 => {
                read(2, i16::from_le_bytes(offset).into());
            }
            _ => {}
        }
        if is_load(operation) || is_arithmetic(operation) {
            event &= !to;
        }
    }
    reads
}

#[cfg(test)]
mod tests {
    use super::*;

    const EL_9: &str = "name: irq_handler_entry
ID: 152
format:
	field:unsigned short common_type;	offset:0;	size:2;	signed:0;
	field:unsigned char common_flags;	offset:2;	size:1;	signed:0;
	field:unsigned char common_preempt_count;	offset:3;	size:1;	signed:0;
	field:int common_pid;	offset:4;	size:4;	signed:1;
	field:unsigned char common_preempt_lazy_count;	offset:8;	size:1;	signed:0;

	field:int irq;	offset:12;	size:4;	signed:1;
	field:__data_loc char[] name;	offset:16;	size:4;	signed:1;

print fmt: \"irq=%d name=%s\", REC->irq, __get_str(name)
";

    #[test]
    fn fields_that_moved() {
        assert_eq!(moves(EL_9), Some(vec![(8, 12), (12, 16)]));
        let others = EL_9
            .replace("common_preempt_lazy_count", "common_of_no_size")
            .replace("offset:12", "offset:8")
            .replace("offset:16", "offset:12");
        assert_eq!(moves(&others), None);
    }

    #[test]
    fn fields_behind_a_gap_stay() {
        let format = "field:int __syscall_nr;	offset:12;	size:4;	signed:1;
            field:long ret;	offset:16;	size:8;	signed:1;";
        assert_eq!(moves(format), Some(vec![(8, 12), (16, 16)]));
        let format = "field:char parent_comm[16];	offset:12;	size:16;	signed:1;
            field:pid_t parent_pid;	offset:28;	size:4;	signed:1;";
        assert_eq!(moves(format), Some(vec![(8, 12), (24, 28)]));
    }

    /// r6 = r1; r2 = *(u32 *)(r6 + 8); call 14; r3 = r6; r3 += 12; r1 = *(u32 *)(r1 + 40)
    const CODE: [[u8; 8]; 6] = [
        [0xbf, 0x16, 0, 0, 0, 0, 0, 0],
        [0x61, 0x62, 8, 0, 0, 0, 0, 0],
        [0x85, 0, 0, 0, 14, 0, 0, 0],
        [0xbf, 0x63, 0, 0, 0, 0, 0, 0],
        [0x07, 0x03, 0, 0, 12, 0, 0, 0],
        [0x61, 0x11, 40, 0, 0, 0, 0, 0],
    ];

    #[test]
    fn the_event_is_followed() {
        let reads = [Read { at: 10, offset: 8 }, Read { at: 36, offset: 12 }];
        assert_eq!(reads_of_event(CODE.as_flattened()), reads);
    }

    fn file() -> Vec<u8> {
        use object::{Architecture, BinaryFormat, Endianness, SectionKind, write::Object};
        let mut file = Object::new(BinaryFormat::Elf, Architecture::Bpf, Endianness::Little);
        let name = b"tracepoint/irq/irq_handler_entry".to_vec();
        let section = file.add_section(Vec::new(), name, SectionKind::Text);
        file.append_section_data(section, CODE.as_flattened(), 8);
        file.write().unwrap()
    }

    #[test]
    fn a_program_reads_the_same_fields() {
        let mut bytes = file();
        let start = bytes.windows(8).position(|w| *w == CODE[0]).unwrap();
        fit(&mut bytes, |category, name| {
            assert_eq!((category, name), ("irq", "irq_handler_entry"));
            Some(EL_9.into())
        })
        .unwrap();
        let mut expected = CODE;
        expected[1][2] = 12;
        expected[4][4] = 16;
        assert_eq!(
            bytes[start..start + expected.as_flattened().len()],
            *expected.as_flattened()
        );
    }

    #[test]
    fn a_field_that_nobody_knows_is_refused() {
        let format = "field:char x[9];	offset:12;	size:9;	signed:1;";
        assert!(fit(&mut file(), |_, _| Some(format.into())).is_err());
        assert!(fit(&mut file(), |_, _| None).is_ok());
    }
}
