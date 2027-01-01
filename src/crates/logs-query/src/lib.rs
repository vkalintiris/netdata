// SPDX-License-Identifier: GPL-3.0-or-later
//! Tables of logs: the protocol of the Functions that show logs, in one place, and an engine for
//! logs that can only be read row by row.
//!
//! A request ([`Request`]) comes as JSON, or as words that become the same JSON ([`parse_words`]).
//! A [`LogsFunction`] has what differs between the Functions: names, defaults and sources. The
//! answer is made from the rows of the page, the facets and the histogram that a query found
//! ([`Found`]); a [`Presentation`] says how fields and values look.
//!
//! There are two ways to find them. The journal counts with the indexes of its files, and uses
//! only the parts above. Everything else is a [`LogSource`], which gives its rows with their time
//! and fields to [`run`]:
//!
//! ```text
//! JSON -> Request -> sources in the window -> LogSource::read -> Rows::add -> Found -> Answer
//! ```

mod answer;
mod chart;
mod function;
mod histogram;
mod page;
mod page_counter;
mod presentation;
mod request;
mod run;
mod scan;
mod search;
mod source;
mod sources;
#[cfg(test)]
mod testing;
mod text;
mod values;
mod words;

pub use answer::{
    Answer, AnswerDetails, Columns, Facets, Found, Items, Message, NoteStatus, TableRow,
    add_facet_count, has_values, info_answer,
};
pub use function::LogsFunction;
pub use histogram::{
    DifferentSlots, HISTOGRAM_SLOTS, Histogram, HistogramBucket, bucket_index_from_bounds,
};
pub use page::{Direction, Page, PageRow, RowClock, insert_page_row, page_accepts};
pub use page_counter::{PageCounter, PageCounts};
pub use presentation::{ColumnStyle, Fields, OptionOrder, Presentation, Scope, last_value};
pub use request::{Filter, Request};
pub use run::{Control, MAX_PAGE_ROWS, run};
pub use scan::Rows;
pub use search::{SearchPattern, SearchTerm, first_match, parse_search};
pub use source::{Field, FieldId, FieldRole, LogSource, ReadWindow, Source, SourceOption};
pub use sources::{ALL_SOURCES, SourceChoices, SourceFacts, SourceSelection, SourceSummary};
pub use text::{human_binary_size, human_duration_seconds};
pub use words::{Words, help_text, parse_words};

/// Stands for the value of a field that a row does not have.
pub const UNSET_VALUE: &[u8] = b"-";

/// Longer values are cut before they are searched, counted and shown.
pub const MAX_VALUE_LENGTH: usize = 8192;

/// How many matching rows the journal reads between two checks whether the page is full.
pub const FULL_PAGE_CHECK_ROWS: u64 = 128;

#[inline]
pub fn cut_value(value: &[u8], max_length: usize) -> &[u8] {
    value.get(..max_length).unwrap_or(value)
}
