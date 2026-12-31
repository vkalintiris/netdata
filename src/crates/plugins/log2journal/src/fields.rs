// SPDX-License-Identifier: GPL-3.0-or-later
//! The fields of the entry that is being built.
//!
//! Every name that was ever seen has one [`Field`], which keeps its buffer from line to line. A field with no value
//! is not part of the entry.

use crate::config::Rename;
use crate::pattern::Pattern;
use std::collections::HashMap;

pub type FieldId = usize;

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
    /// All fields, sorted by name: the order of the output.
    order: Vec<FieldId>,
    /// Old name to new name.
    renames: HashMap<Vec<u8>, Vec<u8>>,
    filters: Filters,
}

/// What journald does not take is said once for each name; the field is sent anyway.
fn check_name(name: &[u8]) {
    let shown = String::from_utf8_lossy(name);
    if name.len() > 64 {
        eprintln!(
            "WARNING: key '{shown}' has length {}, which is more than 64, the max systemd-journal allows",
            name.len()
        );
    }
    if !name
        .iter()
        .all(|&c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
    {
        eprintln!(
            "WARNING: key '{shown}' contains characters that are not allowed by systemd-journal."
        );
    }
    if name.first().is_some_and(u8::is_ascii_digit) {
        eprintln!(
            "WARNING: key '{shown}' starts with a digit and may not be accepted by systemd-journal."
        );
    }
    if name.first() == Some(&b'_') {
        eprintln!(
            "WARNING: key '{shown}' starts with an underscore, which makes it a systemd-journal trusted field. \
             Such fields are accepted by systemd-journal-remote, but not by systemd-journald."
        );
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
        });
        self.ids.insert(name.to_vec(), id);
        let fields = &self.fields;
        let at = self
            .order
            .partition_point(|&other| fields.get(other).is_some_and(|f| f.name.as_slice() < name));
        self.order.insert(at, id);
        id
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
        if let Some(field) = self.fields.get_mut(id) {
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
        if let Some(field) = self.fields.get_mut(id) {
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
        for &id in &self.order {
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

    /// Forgets the values of the line.
    pub fn clear(&mut self) {
        for field in &mut self.fields {
            field.value.clear();
            field.from_line = false;
            field.rewritten = false;
        }
    }
}
