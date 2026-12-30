// SPDX-License-Identifier: GPL-3.0-or-later
//! What PromQL queries read: the contexts, the storage engine and the charts in memory.
//!
//! [`Contexts`] is the catalogue of [`nd_promql`], and [`Samples`] its storage engine. Both only hold shared references, so
//! their clones are cheap: one pair goes into [`nd_promql::Api`], and another one serves [`nd_promql::Data`], the view of
//! the alert rules.
//!
//! What the daemon has to do:
//! - run [`nd_contexts::Catalogue::tick`] and [`work`](nd_contexts::Catalogue::work): a query waits for a host that was not
//!   surveyed, and finds only what a tick has added up;
//! - give [`Samples`] the engine whose tiers the hosts use. A host that keeps tier 0 in memory needs it too, for the
//!   merge of its ring with the tiers on disk. A daemon that keeps nothing on disk gives `None`.
//!
//! Nothing here takes the collection lock of a chart, and no lock is held between two steps of a walk. A walk reads each
//! list as it was when it came to it, so it can miss what was added after that.
//!
//! The C files that the modules name are not all in this tree. They are on the branch `sjr-health` at revision
//! `5e09cda807`.

#![forbid(unsafe_code)]

mod catalogue;
mod reader;
mod samples;

pub use catalogue::Contexts;
pub use samples::Samples;
