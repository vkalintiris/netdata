// SPDX-License-Identifier: GPL-3.0-or-later
//! What a log that is read row by row has to give.

use crate::presentation::Fields;
use crate::scan::Rows;
use crate::{Direction, SourceFacts};

/// The position of a field in [`LogSource::fields`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldId(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldRole {
    /// A column, which can also be a facet.
    Column,
    /// A column that costs too much to make for every row. [`LogSource::complete`] makes it for the
    /// rows of the page, so it cannot be filtered or counted, and it is searched only when
    /// [`LogSource::read`] gives its text.
    LateColumn,
    /// Text that is only searched.
    SearchOnly,
}

#[derive(Debug, Clone, Copy)]
pub struct Field {
    pub name: &'static str,
    pub role: FieldRole,
}

/// A part of the log that users can select, such as a channel or a file.
#[derive(Debug, Clone, Default)]
pub struct Source {
    pub name: String,
    /// Other names that select this source together with others. The selector lists each of them.
    pub collections: Vec<String>,
    /// The bits of its groups in [`crate::LogsFunction::source_groups`].
    pub groups: u64,
    pub facts: SourceFacts,
    /// True when the dashboard selects it before the user chooses.
    pub default_selected: bool,
    /// How far the time of a row may be from its place in the order of the source.
    pub disorder_usec: u64,
}

impl Source {
    pub(crate) fn names(&self) -> impl Iterator<Item = &str> {
        std::iter::once(&self.name)
            .chain(&self.collections)
            .map(String::as_str)
    }
}

/// The rows to read from a source. Rows outside these bounds do no harm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadWindow {
    pub after_usec: u64,
    pub before_usec: u64,
    pub direction: Direction,
    /// True when a full text search needs the fields that are only searched.
    pub has_search: bool,
}

/// A log that is read row by row.
pub trait LogSource {
    /// What finds a row again, for [`LogSource::complete`].
    type Handle;

    fn fields(&self) -> &[Field];

    fn sources(&self) -> Vec<Source>;

    /// Changes when the list of sources does.
    fn sources_version(&self) -> u64 {
        0
    }

    /// Gives the rows of a source to `rows` in the order of `window.direction`, until it breaks.
    /// The paging and the early end of a query lean on that order. The error tells why the source could
    /// not be read to its end; the rows before it count.
    fn read(
        &self,
        source: &Source,
        window: &ReadWindow,
        rows: &mut Rows<'_, '_, Self::Handle>,
    ) -> Result<(), String>;

    /// Adds the late columns to a row of the page.
    fn complete(&self, _handle: Self::Handle, _fields: &mut Fields) {}
}
