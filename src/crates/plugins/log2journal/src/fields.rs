// SPDX-License-Identifier: GPL-3.0-or-later
//! The fields of the entry that is being built.
//!
//! A name has one [`Field`], which keeps its buffer from line to line. A field with no value is not part of the
//! entry. A line costs what its own fields cost, not what all the names ever seen would: a log can make names
//! without end, request ids as keys of JSON for instance, so those that the configuration does not name are
//! forgotten when there are too many.

use crate::config::Rename;
use crate::pattern::Pattern;
use crate::report::report;
use std::collections::HashMap;

pub type FieldId = usize;

/// The most fields that are remembered for the names that only the log has.
const MOST_FROM_LOG: usize = 4096;

struct Field {
    name: Vec<u8>,
    value: Vec<u8>,
    /// The line has this field, even if its value is empty.
    from_line: bool,
    /// A rewrite rule with `stop` has matched.
    rewritten: bool,
    /// Where the value goes that is read from the log under this name.
    renamed_to: FieldId,
    /// What the filters said, once they were asked.
    shown: Option<bool>,
    /// The line has set it: it is in [`Fields::touched`].
    touched: bool,
}

#[derive(Default)]
struct Filters {
    include: Option<Pattern>,
    exclude: Option<Pattern>,
}

#[derive(Default)]
pub struct Fields {
    fields: Vec<Field>,
    ids: HashMap<Vec<u8>, FieldId>,
    /// The first fields, which are never forgotten.
    kept: usize,
    /// The fields that the line has set.
    touched: Vec<FieldId>,
    /// The last line that wrote an entry: its fields, and the same sorted by name, the order of the output. Most
    /// logs have the same fields in every line, which then are not sorted again.
    last_touched: Vec<FieldId>,
    sorted: Vec<FieldId>,
    /// Old name to new name.
    renames: HashMap<Vec<u8>, Vec<u8>>,
    filters: Filters,
}

/// What journald does not take is said once for each name; the field is sent anyway.
fn check_name(name: &[u8]) {
    let shown = String::from_utf8_lossy(name);
    if name.len() > 64 {
        report(format_args!(
            "WARNING: key '{shown}' has length {}, which is more than 64, the max systemd-journal allows",
            name.len()
        ));
    }
    if !name
        .iter()
        .all(|&c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
    {
        report(format_args!(
            "WARNING: key '{shown}' contains characters that are not allowed by systemd-journal."
        ));
    }
    if name.first().is_some_and(u8::is_ascii_digit) {
        report(format_args!(
            "WARNING: key '{shown}' starts with a digit and may not be accepted by systemd-journal."
        ));
    }
    if name.first() == Some(&b'_') {
        report(format_args!(
            "WARNING: key '{shown}' starts with an underscore, which makes it a systemd-journal trusted field. \
             Such fields are accepted by systemd-journal-remote, but not by systemd-journald."
        ));
    }
}

/// Appends `name=value`. A newline inside a value would end the field; it is written as the two characters `\n`,
/// which `systemd-cat-native` turns back into a newline.
pub fn write_field(out: &mut Vec<u8>, name: &[u8], value: &[u8]) {
    out.extend_from_slice(name);
    out.push(b'=');
    let mut start = 0;
    for at in memchr::memchr_iter(b'\n', value) {
        out.extend_from_slice(value.get(start..at).unwrap_or_default());
        out.extend_from_slice(b"\\n");
        start = at + 1;
    }
    out.extend_from_slice(value.get(start..).unwrap_or_default());
    out.push(b'\n');
}

impl Fields {
    pub fn new(renames: &[Rename], include: Option<Pattern>, exclude: Option<Pattern>) -> Self {
        let mut map = HashMap::new();
        for rename in renames {
            // of two rules for one name, the first counts
            map.entry(rename.old_key.clone().into_bytes())
                .or_insert_with(|| rename.new_key.clone().into_bytes());
        }
        Self {
            renames: map,
            filters: Filters { include, exclude },
            ..Self::default()
        }
    }

    /// The field of this name, made when it is new.
    pub fn id(&mut self, name: &[u8]) -> FieldId {
        if let Some(&id) = self.ids.get(name) {
            return id;
        }
        let id = self.add(name);
        if let Some(new_name) = self.renames.get(name).cloned() {
            // the field of this name is already known, so rules that go in a circle end here; a value is
            // renamed only once, whatever the rule of the new name says
            let target = self.id(&new_name);
            if let Some(field) = self.fields.get_mut(id) {
                field.renamed_to = target;
            }
        }
        id
    }

    fn add(&mut self, name: &[u8]) -> FieldId {
        let id = self.fields.len();
        self.fields.push(Field {
            name: name.to_vec(),
            value: Vec::new(),
            from_line: false,
            rewritten: false,
            renamed_to: id,
            shown: None,
            touched: false,
        });
        self.ids.insert(name.to_vec(), id);
        id
    }

    /// The fields that exist now are never forgotten, and their ids stay good.
    pub fn keep(&mut self) {
        self.kept = self.fields.len();
    }

    /// The field, to set it: what is set belongs to the line.
    fn touch(&mut self, id: FieldId) -> Option<&mut Field> {
        let field = self.fields.get_mut(id)?;
        if !field.touched {
            field.touched = true;
            self.touched.push(id);
        }
        Some(field)
    }

    pub fn value(&self, id: FieldId) -> &[u8] {
        self.fields.get(id).map_or(&[], |f| &f.value)
    }

    /// Where a value read from the log under the name of `id` goes.
    pub fn renamed(&self, id: FieldId) -> FieldId {
        self.fields.get(id).map_or(id, |f| f.renamed_to)
    }

    /// The value of a field that the line has. Renames are already applied to `id`.
    pub fn set_from_line(&mut self, id: FieldId, value: &[u8]) {
        if let Some(field) = self.touch(id) {
            field.value.clear();
            field.value.extend_from_slice(value);
            field.from_line = true;
        }
    }

    /// A value read from the log under `name`.
    pub fn extracted(&mut self, name: &[u8], value: &[u8]) {
        let id = self.id(name);
        let target = self.renamed(id);
        self.set_from_line(target, value);
    }

    /// Gives a field the value that was built in `value`, and takes its old buffer in exchange.
    pub fn swap_value(&mut self, id: FieldId, value: &mut Vec<u8>) {
        if let Some(field) = self.touch(id) {
            std::mem::swap(&mut field.value, value);
        }
    }

    /// Whether rewrite rules look at this field: it is in the entry, or the line has it.
    pub fn is_present(&self, id: FieldId) -> bool {
        self.fields
            .get(id)
            .is_some_and(|f| f.from_line || !f.value.is_empty())
    }

    pub fn is_rewritten(&self, id: FieldId) -> bool {
        self.fields.get(id).is_some_and(|f| f.rewritten)
    }

    pub fn set_rewritten(&mut self, id: FieldId) {
        if let Some(field) = self.fields.get_mut(id) {
            field.rewritten = true;
        }
    }

    /// Appends the fields of the entry that pass the filters, and gets ready for the next line.
    pub fn write(&mut self, out: &mut Vec<u8>) {
        if self.touched != self.last_touched {
            self.last_touched.clone_from(&self.touched);
            self.sorted.clone_from(&self.touched);
            let fields = &self.fields;
            self.sorted
                .sort_unstable_by_key(|&id| fields.get(id).map(|f| f.name.as_slice()));
        }
        for &id in &self.sorted {
            let Some(field) = self.fields.get_mut(id) else {
                continue;
            };
            // A field without a name is never sent: what reads the entries further on takes its line for the end
            // of one, so that the value, which the log chooses, would make up the next entry.
            if !field.value.is_empty() && !field.name.is_empty() {
                let filters = &mut self.filters;
                let shown = *field.shown.get_or_insert_with(|| {
                    check_name(&field.name);
                    filters
                        .include
                        .as_mut()
                        .is_none_or(|p| p.matches(&field.name))
                        && !filters
                            .exclude
                            .as_mut()
                            .is_some_and(|p| p.matches(&field.name))
                });
                if shown {
                    write_field(out, &field.name, &field.value);
                }
            }
        }
        self.clear();
    }

    /// Forgets the values of the line, and the names of the log when there are too many.
    pub fn clear(&mut self) {
        for &id in &self.touched {
            if let Some(field) = self.fields.get_mut(id) {
                field.value.clear();
                field.from_line = false;
                field.rewritten = false;
                field.touched = false;
            }
        }
        self.touched.clear();

        if self.fields.len() > self.kept + MOST_FROM_LOG {
            self.fields.truncate(self.kept);
            self.ids.retain(|_, id| *id < self.kept);
            // the ids are used again, for other names
            self.last_touched.clear();
            self.sorted.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(fields: &mut Fields, names: &[&str]) -> String {
        for name in names {
            fields.extracted(name.as_bytes(), b"v");
        }
        let mut out = Vec::new();
        fields.write(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    }

    #[test]
    fn the_fields_of_each_line_are_sorted() {
        let mut fields = Fields::default();
        assert_eq!(entry(&mut fields, &["B", "A"]), "A=v\nB=v\n");
        assert_eq!(entry(&mut fields, &["B", "A"]), "A=v\nB=v\n");
        assert_eq!(entry(&mut fields, &["C", "B"]), "B=v\nC=v\n");
        assert_eq!(entry(&mut fields, &[]), "");
    }

    #[test]
    fn names_of_the_log_are_forgotten_and_those_of_the_configuration_are_not() {
        let mut fields = Fields::default();
        let kept = fields.id(b"KEPT");
        fields.keep();
        for i in 0..3 * MOST_FROM_LOG {
            let name = format!("N{i}");
            assert_eq!(
                entry(&mut fields, &[&name, "KEPT"]),
                format!("KEPT=v\n{name}=v\n")
            );
            assert!(fields.fields.len() <= 1 + MOST_FROM_LOG);
            assert_eq!(fields.ids.len(), fields.fields.len());
        }
        assert_eq!(fields.id(b"KEPT"), kept);
    }
}
