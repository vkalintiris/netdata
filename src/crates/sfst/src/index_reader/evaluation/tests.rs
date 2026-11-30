//! A [`FileQuery`] over one [`DecodedChunks`] answers every question as
//! the reader's own methods do, when the questions share chunks: a filter
//! on a low, a mid and a high-card field plus a full-text query, then the
//! statistics and the page work over it.

use bumpalo::Bump;

use super::DecodedChunks;
use crate::{Filter, Grid, IndexReader, IndexWriter, RowIndex};

const NS_PER_S: i64 = 1_000_000_000;
const BASE_S: i64 = 1_700_000_000;

/// One row per timestamp; with `fields`, row `i` carries `level` (3
/// values, low tier), `host` (20 values, mid) and `id` (one per row, high
/// once there are 100 rows) at a cardinality threshold of 10.
fn file(timestamps: &[i64], fields: bool) -> Vec<u8> {
    let arena = Bump::new();
    let mut rows = RowIndex::new(&arena, 10);
    for (i, &ts) in timestamps.iter().enumerate() {
        let tokens = if fields {
            vec![
                rows.intern(None, &format!("level=l{}", i % 3)),
                rows.intern(None, &format!("host=h{:02}", i % 20)),
                rows.intern(None, &format!("id=r{i:04}")),
            ]
        } else {
            vec![rows.intern(None, "level=info")]
        };
        rows.row(ts, &tokens);
    }
    let (buf, _summary, _metadata) =
        IndexWriter::write_into(&rows, std::io::Cursor::new(Vec::new()), Vec::new()).unwrap();
    buf.into_inner()
}

#[test]
fn shared_chunks_answer_as_the_reader_does() {
    // 300 rows over 150 seconds, two per second.
    let timestamps: Vec<i64> = (0..300)
        .map(|i| BASE_S * NS_PER_S + i * NS_PER_S / 2)
        .collect();
    let bytes = file(&timestamps, true);
    let reader = IndexReader::open(&bytes).unwrap();

    let filter = Filter::new()
        .select("level", "l1")
        .select("host", "h04")
        .select("host", "h07")
        .select_pattern("id", "r0.*");
    let query = Some("h0");
    let facet_fields = ["level", "host"];
    let grids = [
        Grid::new((BASE_S + 10) * NS_PER_S, 10 * NS_PER_S, 12),
        Grid::new((BASE_S + 10) * NS_PER_S + 1, NS_PER_S * 3 / 2, 40),
    ];

    for grid in grids {
        let window = grid.range_ns();

        let expected_filter = reader.compile_filter(&filter, query).unwrap();
        let matched = reader
            .matched_count(&expected_filter, window.clone())
            .unwrap();
        let facets = reader
            .facets(&facet_fields, &expected_filter, window.clone())
            .unwrap();
        let timeline = reader.timeline("host", &expected_filter, grid).unwrap();
        let positions = reader
            .matched_positions(&expected_filter, window.clone())
            .unwrap();
        let rows = reader.materialize_rows(&positions).unwrap();
        assert!(matched > 0, "the fixture must match some rows");

        let stats_chunks = DecodedChunks::new();
        let stats = reader.with_chunks(&stats_chunks);
        let stats_filter = stats.compile_filter(&filter, query).unwrap();
        assert_eq!(
            stats.matched_count(&stats_filter, window.clone()).unwrap(),
            matched
        );
        assert_eq!(
            stats
                .facets(&facet_fields, &stats_filter, window.clone())
                .unwrap(),
            facets
        );
        assert_eq!(
            stats.timeline("host", &stats_filter, grid).unwrap(),
            timeline
        );

        let page_chunks = DecodedChunks::new();
        let page = reader.with_chunks(&page_chunks);
        let page_filter = page.compile_filter(&filter, query).unwrap();
        let page_positions = page
            .matched_positions(&page_filter, window.clone())
            .unwrap();
        assert_eq!(page_positions, positions);
        let page_timestamps = page.timestamps().unwrap();
        for &position in &positions {
            assert_eq!(
                page_timestamps.at(position),
                Some(timestamps[position as usize])
            );
        }
        assert_eq!(page.materialize_rows(&positions).unwrap(), rows);
    }
}
