// SPDX-License-Identifier: GPL-3.0-or-later
//! The `format` of data. C: `rrdr_format.c`, `google_data_format`.

use nd_http::ContentType;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Json,
    /// Rows of `[value, anomaly rate, annotations]`: what the dashboard and Cloud use.
    Json2,
    JsonP,
    /// The table of the Google charts.
    DataTable,
    /// The same in a call to a function (`callback`).
    DataSource,
    Html,
    Csv,
    Tsv,
    Markdown,
    CsvJsonArray,
    /// One value per row, separated by spaces.
    Ssv,
    SsvComma,
    Array,
}

impl Format {
    pub const ALL: [Self; 13] = [
        Self::DataTable,
        Self::DataSource,
        Self::Json,
        Self::Json2,
        Self::JsonP,
        Self::Ssv,
        Self::Csv,
        Self::Tsv,
        Self::Html,
        Self::Array,
        Self::SsvComma,
        Self::CsvJsonArray,
        Self::Markdown,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Json2 => "json2",
            Self::JsonP => "jsonp",
            Self::DataTable => "datatable",
            Self::DataSource => "datasource",
            Self::Html => "html",
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::Markdown => "markdown",
            Self::CsvJsonArray => "csvjsonarray",
            Self::Ssv => "ssv",
            Self::SsvComma => "ssvcomma",
            Self::Array => "array",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        if name == "tsv-excel" {
            return Some(Self::Tsv);
        }
        Self::ALL.into_iter().find(|f| f.name() == name)
    }

    /// The names of the Google visualization API (`out` of `tqx`).
    pub fn from_google(name: &str) -> Self {
        match name {
            "json" => Self::DataSource,
            "html" => Self::Html,
            "csv" => Self::Csv,
            "tsv-excel" => Self::Tsv,
            _ => Self::Json,
        }
    }

    pub fn content_type(self) -> ContentType {
        match self {
            Self::JsonP | Self::DataSource => ContentType::Javascript,
            Self::Html => ContentType::Html,
            Self::Csv | Self::Tsv | Self::Markdown | Self::Ssv | Self::SsvComma => {
                ContentType::TextPlain
            }
            Self::Json | Self::Json2 | Self::DataTable | Self::CsvJsonArray | Self::Array => {
                ContentType::Json
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for format in Format::ALL {
            assert_eq!(Format::from_name(format.name()), Some(format));
        }
        assert_eq!(Format::from_name("tsv-excel"), Some(Format::Tsv));
        assert_eq!(Format::from_name("x"), None);
        assert_eq!(Format::from_google("json"), Format::DataSource);
    }
}
