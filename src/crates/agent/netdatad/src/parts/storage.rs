// SPDX-License-Identifier: GPL-3.0-or-later
//! Storage of samples: `nd-dbengine` (runtime, `Engine::open`), or `nd-memdb` for `[db] db = ram, alloc, none`.
//!
//! - Needs: `[db]`, the cache directory, the limits of memory of the profile. Nothing of other parts.
//! - Gives: the tiers (`nd_storage::Tier`) for the settings of `nd_model::Hosts`; for [`metadata`](super::metadata) the
//!   answer "has this metric samples?", which replaces `AnyRetention` there; the rotation of a tier, which contexts have to
//!   hear (`Catalogue::rotated`).
//! - Runs: `Engine::open` blocks until all tiers are recovered, so it goes to `spawn_blocking`. Its writers, readers and
//!   maintenance are threads of its own.
//! - Start: before the model, which cannot make a chart without tiers. A tier that does not open is fatal, as in C.
//! - Stop: `Step::StorageCollectors` waits until no chart is open for collection; `Step::Storage` calls `Engine::shutdown`,
//!   which stores the open pages. That has no limit but the one of the whole shutdown: giving it up loses samples.
//! - To the status file: `Moment::metrics` and `Moment::oom_protection`; and `Moment::db_tiers` when fewer tiers opened.
