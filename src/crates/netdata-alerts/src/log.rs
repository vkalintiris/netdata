// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads the log of transitions for the API, with a connection of its own: a run of the rules goes on meanwhile.
use crate::{
    db::{Db, Mode, Value},
    definition::{Definition, text_of},
    entry,
    interface::{self as c, DbResult},
    store::is_readable,
    transition::Transition,
};
use std::ffi::c_void;
use uuid::Uuid;

/// The receiver of C, with its context.
pub(crate) struct To<V> {
    pub(crate) visit: V,
    pub(crate) context: *mut c_void,
}

const COLUMNS: &str = "SELECT record, sent_ms, exit_code FROM transition";

/// Every transition of the time, the newest first, but not the beginnings.
///
/// # Safety
/// `to` must be a receiver and its context.
pub(crate) unsafe fn between(after_ms: i64, before_ms: i64, to: To<c::LogVisitor>) {
    let ids = [after_ms, before_ms].map(|ms| Value::Number(ms.saturating_mul(1000)));
    let sql = format!("{COLUMNS} WHERE id BETWEEN ? AND ? ORDER BY id DESC");
    let show = |transition: &c::Logged, is_beginning: bool| {
        if !is_beginning {
            // SAFETY: the caller promises it.
            unsafe { (to.visit)(to.context, transition) }
        }
    };
    read(&sql, ids.into(), show);
}

/// # Safety
/// As above.
pub(crate) unsafe fn one(uuid: Uuid, to: To<c::LogVisitor>) {
    let sql = format!("{COLUMNS} WHERE uuid = ?");
    // SAFETY: the caller promises it.
    let show = |transition: &c::Logged, _| unsafe { (to.visit)(to.context, transition) };
    read(&sql, vec![Value::Text(uuid.to_string())], show);
}

/// None when there is no database yet, and so no alert.
fn open() -> Option<Db> {
    // C has logged what is wrong.
    is_readable().then(|| Db::open(Mode::Read).ok()).flatten()
}

fn read(sql: &str, values: Vec<Value>, mut show: impl FnMut(&c::Logged, bool)) {
    let _: Option<Result<(), DbResult>> = open().map(|db| {
        db.each(sql, values, |[record, sent_ms, exit_code]| {
            let (Value::Text(record), Value::Number(sent_ms), Value::Number(exit_code)) =
                (record, sent_ms, exit_code)
            else {
                return;
            };
            let Ok(transition) = serde_json::from_str::<Transition>(&record) else {
                return;
            };
            let logged = c::Logged {
                transition: entry::for_c(&transition),
                id: transition.id,
                definition: transition.origin.definition.into_bytes(),
                sent_ms,
                exit_code: exit_code.try_into().unwrap_or(i32::MAX),
            };
            show(&logged, transition.is_beginning());
        })
    });
}

/// # Safety
/// As above.
pub(crate) unsafe fn definition(uuid: Uuid, to: To<c::DefinitionVisitor>) {
    let show = |[record]: [Value; 1]| {
        let Value::Text(record) = record else {
            return;
        };
        let Ok(definition) = serde_json::from_str::<Definition>(&record) else {
            return;
        };
        let expression = no_tag(&definition.expr);
        let levels = definition
            .levels
            .each_ref()
            .map(|level| no_tag(level.as_deref().unwrap_or_default()));
        let (labels, annotations) = (&definition.labels, &definition.annotations);
        let shown = c::Definition {
            uuid: uuid.into_bytes(),
            name: c::Bytes::of(&definition.name),
            context: c::Bytes::of(&definition.context),
            expression: c::Bytes::of(&expression),
            unit: c::Bytes::of(&definition.unit),
            every_ms: definition.every_ms,
            warning: c::Bytes::of(&levels[0]),
            critical: c::Bytes::of(&levels[1]),
            recipient: c::Bytes::of(definition.notify.as_deref().unwrap_or_default()),
            summary: c::Bytes::of(text_of(annotations, "summary")),
            info: c::Bytes::of(text_of(annotations, "description")),
            class: c::Bytes::of(text_of(labels, "class")),
            component: c::Bytes::of(text_of(labels, "component")),
            r#type: c::Bytes::of(text_of(labels, "type")),
        };
        // SAFETY: the texts live until the call returns; the caller promises the rest.
        unsafe { (to.visit)(to.context, &shown) }
    };
    let values = vec![Value::Text(uuid.to_string())];
    let _: Option<Result<(), DbResult>> =
        open().map(|db| db.each("SELECT record FROM definition WHERE uuid = ?", values, show));
}

/// The dashboard shows an expression as HTML, where `a <b` begins a tag.
fn no_tag(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut before = ' ';
    for letter in text.chars() {
        if before == '<' && letter.is_ascii_alphabetic() {
            shown.push(' ');
        }
        shown.push(letter);
        before = letter;
    }
    shown
}
