// SPDX-License-Identifier: GPL-3.0-or-later
//! The tables of the firmware as `GetSystemFirmwareTable` gives them: a header, then structures of a type and a length, each
//! with its texts behind it.

use crate::HardwareValue;

const HEADER: usize = 8;
const END_OF_TABLES: u8 = 127;

const BIOS: u8 = 0;
const SYSTEM: u8 = 1;
const BOARD: u8 = 2;
const CHASSIS: u8 = 3;

/// A structure: its fixed bytes, and the texts that they name by number.
struct Structure<'a> {
    bytes: &'a [u8],
    texts: &'a [u8],
}

impl<'a> Structure<'a> {
    fn kind(&self) -> Option<u8> {
        self.bytes.first().copied()
    }

    /// The first structure, and what is behind it.
    fn split(tables: &'a [u8]) -> Option<(Self, &'a [u8])> {
        let length = usize::from(*tables.get(1)?);
        // type, length and handle are always there
        let (bytes, rest) = (length >= 4).then(|| tables.split_at_checked(length))??;
        let end = rest.windows(2).position(|two| two == [0, 0])?;
        let (texts, rest) = rest.split_at_checked(end + 2)?;
        Some((Self { bytes, texts }, rest))
    }

    /// The text whose number is at `offset`. Older firmware has shorter structures.
    fn text(&self, offset: usize) -> Option<Vec<u8>> {
        let before = usize::from(*self.bytes.get(offset)?).checked_sub(1)?;
        let text = self.texts.split(|byte| *byte == 0).nth(before)?;
        (!text.is_empty()).then(|| text.to_vec())
    }

    fn uuid(&self) -> Option<Vec<u8>> {
        let id: [u8; 16] = self.bytes.get(8..24)?.try_into().ok()?;
        if id == [0; 16] || id == [0xff; 16] {
            return None;
        }
        // the first three numbers are little endian
        let [a, b, c, d, e, f, g, h, rest @ ..] = id;
        let first = u32::from_le_bytes([a, b, c, d]);
        let (second, third) = (u16::from_le_bytes([e, f]), u16::from_le_bytes([g, h]));
        let rest = u64::from_be_bytes(rest);
        let (fourth, last) = (rest >> 48, rest & 0xffff_ffff_ffff);
        Some(format!("{first:08x}-{second:04x}-{third:04x}-{fourth:04x}-{last:012x}").into_bytes())
    }

    fn release(&self) -> Option<Vec<u8>> {
        let (major, minor) = (self.bytes.get(20)?, self.bytes.get(21)?);
        // what the firmware does not know is 255
        (*major != 0xff && *minor != 0xff).then(|| format!("{major}.{minor}").into_bytes())
    }

    fn chassis_type(&self) -> Option<Vec<u8>> {
        // the first bit says that there is a lock
        Some((self.bytes.get(5)? & 0x7f).to_string().into_bytes())
    }
}

fn structures(table: &[u8]) -> impl Iterator<Item = Structure<'_>> {
    let mut rest = table.get(HEADER..).unwrap_or_default();
    std::iter::from_fn(move || {
        let (structure, behind) = Structure::split(rest)?;
        rest = behind;
        Some(structure)
    })
    .take_while(|structure| structure.kind() != Some(END_OF_TABLES))
}

/// A value of the first structure that can have it. A machine may have several boards and chassis; the first is the main one.
pub(crate) fn value(table: &[u8], value: HardwareValue) -> Option<Vec<u8>> {
    use HardwareValue as V;
    let first = |kind| structures(table).find(|structure| structure.kind() == Some(kind));
    match value {
        V::ProductId => None,
        V::BiosVendor => first(BIOS)?.text(4),
        V::BiosVersion => first(BIOS)?.text(5),
        V::BiosDate => first(BIOS)?.text(8),
        V::BiosRelease => first(BIOS)?.release(),
        V::SystemVendor => first(SYSTEM)?.text(4),
        V::ProductName => first(SYSTEM)?.text(5),
        V::ProductVersion => first(SYSTEM)?.text(6),
        V::SystemUuid => first(SYSTEM)?.uuid(),
        V::ProductSku => first(SYSTEM)?.text(25),
        V::ProductFamily => first(SYSTEM)?.text(26),
        V::BoardVendor => first(BOARD)?.text(4),
        V::BoardName => first(BOARD)?.text(5),
        V::BoardVersion => first(BOARD)?.text(6),
        V::ChassisVendor => first(CHASSIS)?.text(4),
        V::ChassisType => first(CHASSIS)?.chassis_type(),
        V::ChassisVersion => first(CHASSIS)?.text(6),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn structure(table: &mut Vec<u8>, kind: u8, fixed: &[u8], texts: &[&str]) {
        table.extend([kind, u8::try_from(fixed.len() + 4).unwrap(), 0, 0]);
        table.extend(fixed);
        for text in texts {
            table.extend(text.as_bytes());
            table.push(0);
        }
        table.extend(if texts.is_empty() { &[0, 0][..] } else { &[0] });
    }

    fn table() -> Vec<u8> {
        let mut table = vec![0; HEADER];
        structure(&mut table, 9, &[], &[]);
        structure(
            &mut table,
            SYSTEM,
            &[1, 2, 0, 3],
            &["Maker", "Model", "serial"],
        );
        let mut bios = [0; 18];
        (bios[0], bios[1], bios[4], bios[16], bios[17]) = (1, 3, 2, 4, 1);
        structure(&mut table, BIOS, &bios, &["Phoenix", "04/01/2014", "1.2"]);
        structure(&mut table, CHASSIS, &[1, 0x83, 0], &["Case"]);
        structure(&mut table, CHASSIS, &[1, 9, 0], &["Another"]);
        structure(&mut table, END_OF_TABLES, &[], &[]);
        structure(&mut table, BOARD, &[1, 0, 0], &["behind the end"]);
        table
    }

    #[test]
    fn values_are_found_by_number() {
        use HardwareValue as V;
        let table = table();
        for (wanted, expected) in [
            (V::SystemVendor, Some("Maker")),
            (V::ProductName, Some("Model")),
            (V::ProductVersion, None),
            (V::SystemUuid, None),
            (V::ProductFamily, None),
            (V::BiosVendor, Some("Phoenix")),
            (V::BiosVersion, Some("1.2")),
            (V::BiosDate, Some("04/01/2014")),
            (V::BiosRelease, Some("4.1")),
            (V::ChassisType, Some("3")),
            (V::ChassisVendor, Some("Case")),
            (V::BoardVendor, None),
        ] {
            let found = value(&table, wanted);
            assert_eq!(found.as_deref(), expected.map(str::as_bytes), "{wanted:?}");
        }
    }

    #[test]
    fn the_uuid_is_written_as_windows_does() {
        let of = |id: &[u8]| {
            let mut table = vec![0; HEADER];
            structure(&mut table, SYSTEM, &[&[0; 4], id].concat(), &[]);
            value(&table, HardwareValue::SystemUuid)
        };
        let id: Vec<u8> = (0..16).collect();
        let text = b"03020100-0504-0706-0809-0a0b0c0d0e0f";
        assert_eq!(of(&id).as_deref(), Some(&text[..]));
        assert_eq!(of(&[0; 16]), None);
    }

    #[test]
    fn a_damaged_table_ends() {
        let table = table();
        for length in 0..table.len() {
            value(&table[..length], HardwareValue::BoardName);
        }
        let without_length = [[0; HEADER], [SYSTEM, 0, 0, 0, 0, 0, 0, 0]].concat();
        assert_eq!(value(&without_length, HardwareValue::ProductName), None);
    }
}
