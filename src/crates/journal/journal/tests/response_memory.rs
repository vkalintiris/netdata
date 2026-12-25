//! Bounds of the memory that a response of the Netdata function takes.

use journal::netdata::{NetdataFunctionRunOptions, NetdataJournalFunction};
use journal_core::file::{JournalFile, JournalFileOptions, JournalWriter, MmapMut};
use journal_core::repository::File as RepoFile;
use serde_json::{Value, json};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use tempfile::TempDir;

const START_USEC: u64 = 1_700_000_000_000_000;

thread_local! {
    static LIVE_BYTES: Cell<isize> = const { Cell::new(0) };
    static PEAK_BYTES: Cell<isize> = const { Cell::new(0) };
}

/// Counts the bytes that each thread has allocated.
struct CountingAllocator;

fn count_bytes(change: isize) {
    let _ = LIVE_BYTES.try_with(|live| {
        live.set(live.get() + change);
        let _ = PEAK_BYTES.try_with(|peak| peak.set(peak.get().max(live.get())));
    });
}

// SAFETY: every call goes to the system allocator with the arguments of the caller.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count_bytes(layout.size() as isize);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        count_bytes(-(layout.size() as isize));
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn write_journal(directory: &TempDir, entries: impl Iterator<Item = (u64, Vec<String>)>) {
    let id = |seed| uuid::Uuid::from_bytes([seed; 16]);
    let file = RepoFile::from_path(&directory.path().join("test.journal")).unwrap();
    let options = JournalFileOptions::new(id(1), id(2), id(3));
    let mut file = JournalFile::<MmapMut>::create(&file, options).unwrap();
    let mut writer = JournalWriter::new(&mut file, 1, id(4)).unwrap();
    for (offset_usec, payloads) in entries {
        let payloads: Vec<&[u8]> = payloads.iter().map(|payload| payload.as_bytes()).collect();
        let realtime = START_USEC + offset_usec;
        writer
            .add_entry(&mut file, &payloads, realtime, realtime)
            .unwrap();
    }
    file.sync().unwrap();
}

/// The text of the response, and the most memory that was in use until it was complete.
fn run(directory: &TempDir, request: &Value) -> (String, usize) {
    let before = LIVE_BYTES.get();
    PEAK_BYTES.set(before);
    let response = NetdataJournalFunction::systemd_journal_plugin_compatible()
        .run_directory_request_json_with_options(
            directory.path(),
            request,
            NetdataFunctionRunOptions::from_timeout_seconds(0),
        )
        .unwrap();
    let text = serde_json::to_string(&response).unwrap();
    (text, (PEAK_BYTES.get() - before) as usize)
}

#[test]
fn a_histogram_of_many_values_takes_about_a_number_per_value_and_bucket() {
    const VALUES: usize = 3_000;
    let directory = TempDir::new().unwrap();
    write_journal(
        &directory,
        (0..VALUES).map(|index| {
            let offset_usec = index as u64 * 600_000_000 / VALUES as u64;
            (offset_usec, vec![format!("UNIT=unit-{index:05}")])
        }),
    );
    let request = json!({
        "after": 1_700_000_000, "before": 1_700_000_600,
        "facets": ["PRIORITY"], "histogram": "UNIT",
    });
    let (text, peak) = run(&directory, &request);

    let response: Value = serde_json::from_str(&text).unwrap();
    let result = &response["histogram"]["chart"]["result"];
    assert_eq!(result["labels"].as_array().unwrap().len(), VALUES + 1);
    let buckets = result["data"].as_array().unwrap();
    assert!(buckets.len() >= 100);
    let events: u64 = buckets
        .iter()
        .flat_map(|bucket| &bucket.as_array().unwrap()[1..])
        .map(|cell| cell[0].as_u64().unwrap())
        .sum();
    assert_eq!(events, VALUES as u64);

    // A count takes 8 bytes, and its text takes 8 more in a buffer that doubles when it grows.
    let bytes_per_count = peak / (VALUES * buckets.len());
    assert!(bytes_per_count < 40, "{bytes_per_count} bytes per count");
}

#[test]
fn rows_with_a_large_value_keep_and_return_its_start_only() {
    const ROWS: usize = 20;
    let directory = TempDir::new().unwrap();
    let message = format!("MESSAGE={}", "m".repeat(1 << 20));
    write_journal(
        &directory,
        (0..ROWS).map(|index| {
            let payloads = vec![message.clone(), format!("PRIORITY={}", index % 8)];
            (index as u64 * 1_000_000, payloads)
        }),
    );
    for histogram in ["PRIORITY", "MESSAGE"] {
        let request = json!({
            "after": 1_700_000_000, "before": 1_700_000_600,
            "facets": ["PRIORITY", histogram], "histogram": histogram,
        });
        let (text, peak) = run(&directory, &request);
        assert!(text.len() < 1 << 20, "{} bytes of text", text.len());
        assert!(peak < 4 << 20, "{peak} bytes in use");
    }
}
