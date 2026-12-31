// SPDX-License-Identifier: GPL-3.0-or-later
//! The alert engine in the Netdata Agent: it connects the crate `netdata-health-engine` with the files, the charts, the log and
//! the notifications of the Agent, which `src/health/health-rust.c` gives it.

// The Agent calls the functions of `interface`, so the modules are private and the compiler reports code that they do not
// reach. A development build fails on such code; a release build only warns, so a newer compiler that finds more cannot
// break a packaged build.
#![cfg_attr(
    debug_assertions,
    deny(
        dead_code,
        unused_imports,
        unused_macros,
        unfulfilled_lint_expectations
    )
)]
#![deny(
    clippy::missing_safety_doc,
    clippy::undocumented_unsafe_blocks,
    improper_ctypes,
    unsafe_op_in_unsafe_fn
)]

#[cfg(feature = "agent-tests")]
mod agent_tests;
mod answers;
pub mod cloud;
pub mod configuration;
mod definitions;
mod entry;
mod interface;
mod life;
mod log;
pub mod messages;
mod node;
pub mod nodes;
pub mod others;
pub mod page;
#[cfg(feature = "agent-tests")]
mod player;
mod round;
pub mod scripts;
pub mod settings;
mod shown;
pub mod silencers;
pub mod told;
#[cfg(feature = "agent-tests")]
pub mod trace;

pub use entry::{Pinned, clocks};
pub use interface::TextVisitor;
#[cfg(feature = "agent-tests")]
pub use player::before_change;
pub use round::each_node;
#[cfg(feature = "agent-tests")]
pub use round::has_real_time;
