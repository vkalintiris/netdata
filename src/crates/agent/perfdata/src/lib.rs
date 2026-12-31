// SPDX-License-Identifier: GPL-3.0-or-later

//! The performance counters of Windows, read from the bytes that the registry gives. This crate calls nothing of
//! Windows, so it runs and is tested on any system.
//!
//! # Where the bytes come from
//!
//! Two reads, both done by the caller:
//!
//! - `RegQueryValueExW(HKEY_PERFORMANCE_DATA, "<object numbers>")` gives a *data block*: a snapshot of the counters
//!   of some objects. [`Block::parse`] reads it.
//! - The block holds no names of objects and counters, only numbers. The table of numbers and English names is the
//!   registry value `Counter` under `...\Perflib\009` (a `REG_MULTI_SZ`). [`Names::parse`] reads it.
//!
//! # The words
//!
//! An *object* is a set of counters about one kind of thing ("PhysicalDisk"). It has either *instances* (one for each
//! disk, plus `_Total`) or exactly one row of values ("Memory"). A *counter definition* says what one column is: its
//! name number, its *counter type* and where its value sits in a row. A row of values is a *counter block*.
//!
//! # The layout
//!
//! All numbers are little-endian; names are UTF-16. Every part begins with its own length, so a reader steps from
//! part to part and never needs a part that it does not know.
//!
//! ```text
//! PERF_DATA_BLOCK            88 bytes: "PERF", total length, header length, number of objects, three clocks,
//! |                          name of the computer
//! +- PERF_OBJECT_TYPE        64 bytes: total length, length up to the end of the definitions, name number,
//! |  |                       number of counters, number of instances (-1: none), two clocks of its own
//! |  +- PERF_COUNTER_DEFINITION   40 bytes each: own length, name number, counter type, offset in the counter block
//! |  |
//! |  |  then, in an object without instances:
//! |  +- PERF_COUNTER_BLOCK   4 bytes of length, then the values
//! |  |
//! |  |  or, in an object with instances, for each instance:
//! |  +- PERF_INSTANCE_DEFINITION  24 bytes: own length, parent, unique number, offset and length of the name;
//! |  |                            the name follows inside this length
//! |  +- PERF_COUNTER_BLOCK
//! +- PERF_OBJECT_TYPE ...
//! ```
//!
//! An instance may name a *parent*: the instance at a position in another object (a thread names its process).
//!
//! For some newer sets of counters ("SMB Server Shares") Windows itself puts values under the wrong counters here.
//! Nothing in the block shows it; such sets have to be read through PDH, the other interface of Windows.
//!
//! # From raw values to values
//!
//! A counter block holds raw numbers; the counter type says what to do with them. Some need only one reading (a
//! size), most need two (a rate is the increase over the time between them), and some need a *base*: the counter
//! whose definition follows, for example the number of operations behind an average. The time comes from one of three
//! clocks: the block's tick counter, the block's clock in units of 100 ns, or the object's own. [`Counter`] picks the
//! right one, [`Row::sample`] returns it all as a [`Sample`], and [`Sample::value`] does the arithmetic.
//!
//! When a value cannot be computed, [`Sample::value`] returns `None`, and the caller draws a gap:
//!
//! - no earlier sample, or one of another counter type;
//! - the clock did not advance;
//! - a value went back: the counter started again. A 32-bit counter also wraps, so for it a step forward of less
//!   than half its range is an increase, and anything else is a restart;
//! - the type is none of those in [`CounterType::formula`];
//! - the base is missing, went back, or is zero where it divides. One exception: an average whose base and value both
//!   stayed is 0, as no operation completed. A value that moved while its base stayed is inconsistent: `None`.
//!
//! The earlier sample must be of the same thing. Forget the sample of an instance that a snapshot lacks: one that
//! comes back under its name starts again, and may by then have passed the old number.
//!
//! # Damaged input
//!
//! Nothing here panics on bad input. [`Block::parse`] fails on a bad header. A damaged or truncated part later gives
//! an `Err` from the iterator that met it, so a caller can tell a partial snapshot from a thing that is gone.
//!
//! # Use
//!
//! ```
//! # fn collect(bytes: &[u8], names: &nd_perfdata::Names) -> Result<(), nd_perfdata::Error> {
//! let block = nd_perfdata::Block::parse(bytes)?;
//! let Some(disks) = block.object(names, "PhysicalDisk")? else {
//!     return Ok(());
//! };
//! let [reads, idle] = disks.columns(names, ["Disk Reads/sec", "% Idle Time"]);
//! for disk in disks.instances() {
//!     let disk = disk?;
//!     let now = reads.and_then(|c| disk.row.sample(&c));
//!     // keep `now` for the next time, under `disk.name.to_string()`
//! #   let _ = (now, idle);
//! }
//! # Ok(())
//! # }
//! ```

#![forbid(unsafe_code)]

mod block;
mod bytes;
mod counter_type;
mod name;
mod names;
mod sample;

pub use block::{
    Block, Clocks, Counter, Counters, Error, Instance, Instances, Object, Objects, Parent, Row,
};
pub use counter_type::{CounterType, Formula};
pub use name::Name;
pub use names::Names;
pub use sample::Sample;
