// SPDX-License-Identifier: GPL-3.0-or-later
//! The message above a table, which says what the table does not have.

use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum NoteStatus {
    #[default]
    Info,
    Notice,
    Warning,
}

#[derive(Debug, Clone, Default)]
pub struct Message {
    status: NoteStatus,
    title: String,
    description: String,
}

impl Message {
    /// Adds to the texts as they are. The message has the most serious status of its notes.
    pub fn note(&mut self, status: NoteStatus, title: &str, description: &str) {
        self.status = self.status.max(status);
        self.title.push_str(title);
        self.description.push_str(description);
    }

    pub fn timed_out(&mut self) {
        self.note(
            NoteStatus::Warning,
            "Query timed-out, incomplete data. ",
            "QUERY TIMEOUT: The query timed out and may not include all the data of the selected window. ",
        );
    }

    pub(super) fn json(&self) -> Value {
        json!({
            "title": self.title,
            "status": match self.status {
                NoteStatus::Info => "info",
                NoteStatus::Notice => "notice",
                NoteStatus::Warning => "warning",
            },
            "description": self.description,
        })
    }
}
