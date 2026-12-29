// SPDX-License-Identifier: GPL-3.0-or-later
use indexmap::IndexMap;
use parking_lot::RwLock;
use rustc_hash::FxBuildHasher;

use crate::Text;

/// Named numbers that collectors publish on a host or a chart for alerts, exporters and parents. In the order of
/// creation. They stay until their host is archived.
#[derive(Debug, Default)]
pub struct Variables(RwLock<IndexMap<Text, f64, FxBuildHasher>>);

impl Variables {
    fn fixed_name(name: &str) -> Text {
        let (name, _) = nd_text::sanitize::variable_name(name);
        Text::new(&String::from_utf8_lossy(&name))
    }
    /// Without a value yet: it reads as NaN.
    pub fn declare(&self, name: &str) {
        self.0
            .write()
            .entry(Self::fixed_name(name))
            .or_insert(f64::NAN);
    }
    /// True when the value changed, so parents must learn of it. NaN always counts as a change, as in C.
    pub(crate) fn set(&self, name: &str, value: f64) -> bool {
        let mut all = self.0.write();
        let known = all.entry(Self::fixed_name(name)).or_insert(f64::NAN);
        let changed = *known != value;
        *known = value;
        changed
    }
    pub(crate) fn clear(&self) {
        self.0.write().clear();
    }
    /// By the name after sanitizing.
    pub fn get(&self, name: &str) -> Option<f64> {
        self.0.read().get(name).copied()
    }
    pub fn all(&self) -> Vec<(Text, f64)> {
        self.0.read().iter().map(|(n, v)| (n.clone(), *v)).collect()
    }
}
