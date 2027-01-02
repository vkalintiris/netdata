// SPDX-License-Identifier: GPL-3.0-or-later
//! The tests of `nd-metadata`, on real database files. `tests/fixtures/c-parent` holds databases that the C daemon
//! (v2.13.0-2773-g5e09cda807) made as a parent with one child, both with a plugin of two invented charts. System details and
//! labels that described the machine were then replaced or removed with `sqlite3`; names and GUIDs are invented. The C daemon
//! wrote no contexts, as it does that only when it talks to Cloud.

mod damage;
mod load;
mod maintenance;
mod support;
mod write;
mod writer;
