// SPDX-License-Identifier: GPL-3.0-or-later
//! Expected documents are those of the same calls made to the C build.

use super::*;
use crate::json::JsonOptions;

#[test]
fn a_table_and_its_column_are_written_as_c_does() {
    let mut wb = JsonWriter::new(JsonOptions::MINIFY);
    table_begin(&mut wb, Some("h"), 1, "help");
    wb.member_add_object("columns");
    let field = Field {
        key: "k",
        name: "n",
        max: Some(f64::NAN),
        sort: FieldSort {
            descending: true,
            fixed: true,
        },
        ..Field::default()
    };
    add_field(&mut wb, 0, &field);
    wb.object_close();
    assert_eq!(
        String::from_utf8(finalize_with_expiry(wb, 5)).unwrap(),
        "{\"hostname\":\"h\",\"status\":200,\"type\":\"table\",\"update_every\":1,\"has_history\":false,\
         \"help\":\"help\",\"columns\":{\"k\":{\"index\":0,\"unique_key\":false,\"name\":\"n\",\"visible\":false,\
         \"type\":\"none\",\"visualization\":\"value\",\"value_options\":{\"transform\":\"none\",\
         \"decimal_points\":0,\"default_value\":null},\"sort\":\"ascending\",\"sortable\":false,\"sticky\":false,\
         \"summary\":\"uniqueCount\",\"filter\":\"none\",\"full_width\":false,\"wrap\":false,\
         \"default_expanded_filter\":false}},\"expires\":5}"
    );
}
