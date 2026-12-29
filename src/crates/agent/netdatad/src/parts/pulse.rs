// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of the daemon about itself (C: `src/daemon/pulse`).
//!
//! - Needs: counters of every other part: `nd_sqlite::Counters`, `Registry::statistics`, `Functions::running`, the engine,
//!   the web server, `nd_exporting::Report`, `Alerts::figures`; and the model for the charts.
//! - Gives: `Moment::metrics` of the status file.
//! - Runs: each second, with `Parts::every_blocking`. `[pulse] extended` adds what is expensive.
//! - Start: last. Stop: `Step::Workers`, late, so that it sees what the others do; it must not ask a part that is stopped.
