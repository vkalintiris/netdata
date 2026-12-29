// SPDX-License-Identifier: GPL-3.0-or-later
//! The sections of netdata.conf that the daemon core owns, as typed values.
//!
//! The daemon starts with [`crate::NetdataConf::load`], then calls [`logs::load`], [`profile::detect`] (once
//! stream.conf told the parent or child role), [`global::host`], [`global::malloc`], [`db::load`],
//! [`db::dbengine`], [`pulse`], [`web`] and [`cloud::query_threads`].

pub mod cloud;
pub mod db;
pub mod directories;
pub mod global;
pub mod logs;
pub mod profile;
pub mod pulse;
pub mod web;
