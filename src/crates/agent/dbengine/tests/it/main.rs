// SPDX-License-Identifier: GPL-3.0-or-later
//! The engine as the daemon uses it, and the files on disk as the C daemon writes them.

/// Files that the C daemon wrote: each value is the one that it served.
mod c_files;
/// Samples go in, and come out of memory, of the disk and after a restart.
mod collecting;
/// Files and directories for the tests of recovery, and the fixtures.
mod fixtures;
/// Extents, journals and indexes: what is written is read back, and damage is refused.
mod format;
/// A daemon that is killed, and a machine that loses its power.
mod killed;
/// Much at the same time, and much more than fits into the cache.
mod load;
/// Which directories an engine takes, and what it does without one.
mod opening;
/// The encodings of pages.
mod pages;
/// What a start makes of the files that it finds.
mod recovery;
/// A system that refuses something: cases that only Unix lets a test set up.
#[cfg(unix)]
mod refused;
/// Files that are deleted because of their size or age, and who is told.
mod rotation;
/// An engine, and samples for it.
mod support;
