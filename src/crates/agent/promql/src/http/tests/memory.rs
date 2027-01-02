// SPDX-License-Identifier: GPL-3.0-or-later
//! No memory for the answer. The allocator here is that of all unit tests, and fails only in the thread that asks for it.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
};

use super::*;

/// The memory of the tests. A thread can refuse its own large allocations.
struct Allocator;

unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() > LARGEST.get() {
            return std::ptr::null_mut();
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if size > LARGEST.get() {
            return std::ptr::null_mut();
        }
        unsafe { System.realloc(pointer, layout, size) }
    }
}

thread_local! {
    static LARGEST: Cell<usize> = const { Cell::new(usize::MAX) };
}

#[global_allocator]
static ALLOCATOR: Allocator = Allocator;

#[test]
fn an_answer_without_memory_is_an_error_of_its_request() {
    const LIMIT: usize = 20_000;
    // A point takes 16 bytes, and its text here about 34.
    for (what, steps) in [("text", 1_000), ("points", 10_000)] {
        let store = stored(1);
        let url = format!(
            "/api/v1/query_range?query=vector(1/3)&start=1700000000&end={}&step=1",
            1_700_000_000 + steps
        );
        let (code, body) = get(&store, &url);
        assert_eq!((code, body.len() > LIMIT), (200, true), "{what}");
        LARGEST.set(LIMIT);
        let (code, body) = get(&store, &url);
        LARGEST.set(usize::MAX);
        assert_eq!(
            (code, body),
            (500, error("internal", "not enough memory for the answer")),
            "{what}"
        );
    }
}

#[test]
fn the_end_of_an_answer_without_memory_is_an_error_too() {
    // The text of 300 samples fits, and doubling it for the long warning at the end does not.
    let url = format!(
        "/api/v1/query_range?query=vector(1/3)&start=1700000000&end=1700000300&step=1&stats={}",
        "x".repeat(25_000)
    );
    let store = stored(1);
    assert_eq!(get(&store, &url).0, 200);
    LARGEST.set(60_000);
    let (code, body) = get(&store, &url);
    LARGEST.set(usize::MAX);
    assert_eq!(
        (code, body),
        (500, error("internal", "not enough memory for the answer"))
    );
}

#[test]
fn a_long_item_without_memory_is_an_error() {
    let mut writer = json::Writer::default();
    LARGEST.set(20_000);
    let (short, long) = (writer.room(1_000), writer.room(10_000));
    LARGEST.set(usize::MAX);
    assert!(short.is_ok() && long.is_err());
    // Every byte becomes six.
    assert!(writer.room(10_000).is_ok());
    let room = writer.text.capacity();
    json::string(&mut writer.text, &[1; 10_000]);
    assert_eq!(writer.text.capacity(), room);
}
