// SPDX-License-Identifier: GPL-3.0-or-later
//! The tests of the crate drive [`Health`](crate::Health) with hosts of the model and a clock that they move. They stand here
//! because some of them look inside.

pub(crate) mod harness;

mod api;
mod clock;
mod cloud;
mod daemon;
mod database;
mod hosts;
mod log;
mod measure;
mod messages;
mod page;
mod random;
mod restart;
mod rules;
mod scenarios;
