// SPDX-License-Identifier: GPL-3.0-or-later
//! What an external program needs to be a plugin of the Netdata daemon.
//!
//! The daemon starts each plugin as a process, gives it an interval as its argument and variables `NETDATA_*`, and reads
//! charts and samples from its stdout. On its stdin come `QUIT` and the calls of Functions. This crate does all of that.
//! You write modules, which read something and fill charts.
//!
//! # A plugin in five minutes
//!
//! ```no_run
//! use nd_plugin::*;
//!
//! const ABOUT: About = About {
//!     name: "pools.plugin",
//!     summary: "Pools of the kernel",
//!     ..About::DEFAULT
//! };
//!
//! fn main() {
//!     // the first thing in main: see "What the start does"
//!     run(&ABOUT, |mut plugin| {
//!         plugin.arguments(|_, _| Ok(false))?;
//!         plugin.collect(&[MODULE], ())
//!     })
//! }
//!
//! const MODULE: ModuleDef = ModuleDef::new("pools.plugin", "pools", Start::Module(start));
//!
//! /// What is read at each tick.
//! struct Sample {
//!     used: u64,
//!     total: u64,
//! }
//!
//! static CHARTS: [ChartDef<Sample>; 1] = [ChartDef {
//!     type_id: "mem",
//!     id: "pools",
//!     context: "mem.pools",
//!     family: "pools",
//!     title: "Pools",
//!     units: "pools",
//!     priority: 3000,
//!     dims: &[
//!         dim("used").absolute(|s| s.used.into()),
//!         dim("free").absolute(|s| s.total.saturating_sub(s.used).into()),
//!     ],
//!     ..ChartDef::LINE
//! }];
//!
//! struct Pools {
//!     file: KeptFile,
//!     charts: Charts<Sample>,
//! }
//!
//! fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
//!     Ok(Box::new(Pools {
//!         file: KeptFile::open(env.host_path("/proc/pools"))?,
//!         charts: env.table(&CHARTS).charts(Instance::default()),
//!     }))
//! }
//!
//! impl Module for Pools {
//!     fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
//!         let text = self.file.read()?;
//!         if let Some([used, total]) = Separators::SPACE.first(text) {
//!             let sample = Sample { used: number(used), total: number(total) };
//!             self.charts.update(cx, &sample);
//!         }
//!         Ok(())
//!     }
//! }
//! ```
//!
//! The crate goes to `src/crates/plugins/pools-plugin`, and its path to `members` in `src/crates/Cargo.toml`:
//!
//! ```toml
//! [package]
//! name = "pools-plugin"
//! version.workspace = true
//! edition.workspace = true
//! rust-version.workspace = true
//! license = "GPL-3.0-or-later"
//!
//! [lints]
//! workspace = true
//!
//! [dependencies]
//! nd-plugin = { workspace = true }
//!
//! [dev-dependencies]
//! nd-plugin-test = { workspace = true }
//! tempfile = { workspace = true }
//! ```
//!
//! To install it, do in `packaging/cmake/Modules` what is there for `slabinfo-plugin`.
//!
//! Run it by hand to see the protocol: `cargo run -p pools-plugin -- 1`. End it with Ctrl-C.
//!
//! How modules, charts, devices and files work is in the head of [`nd_collect_framework`]. All of that crate is here too, so
//! `use nd_plugin::*` is enough. The smallest real plugin is `slabinfo-plugin`.
//!
//! # The parts
//!
//! | You need | Use |
//! |---|---|
//! | arguments of your own | the closure of [`Plugin::arguments`]; describe them in [`About::options`] |
//! | an ini file | [`Plugin::read_options`], then [`Env::options`] in the modules |
//! | another file | [`Environment::config_file`] finds that of the user or of Netdata |
//! | variables | [`Environment::get`]; those without `NETDATA_` must be in [`About::variables`] |
//! | a file of the host | [`Env::host_path`] in the modules, [`Plugin::host_path`] before them |
//! | dimensions that are known only at runtime | [`Env::dynamic`] and [`dyn_dim`], as below |
//! | something that modules share, or show in a Function | a type of your own in [`Plugin::collect`]: [`Env::shared`] |
//! | a Function | [`Plugin::collect_and_answer`], [`Function`], [`function_table`] for tables |
//! | to start again now and then, for libraries that leak | [`About::restart_after`] |
//! | a start of more than a minute before [`Plugin::collect`] | `plugin.output.send(b"PLUGIN_KEEPALIVE\n")` each minute, and look at [`Plugin::stop`] |
//! | to give up | [`End::Disable`]; a module that cannot work here returns [`Failure::Disable`] |
//! | to end the program, and maybe be started again | a module returns [`Failure::End`] with an [`Ending`]; before [`Plugin::collect`] it is an [`End`] |
//! | more than two minutes for one call | [`ModuleDef::patience`]; it does not watch helpers of [`Env::spawn`], so a module that needs one calls [`Env::end_program`] |
//! | a line of the protocol that is not here | [`Output::send`], with whole lines |
//!
//! Logs go through the macros of `tracing`, to where the daemon logs.
//!
//! # Dimensions that are known only at runtime
//!
//! ```no_run
//! # use nd_plugin::*;
//! /// It has no `dims`.
//! static QUEUES: ChartDef<()> = ChartDef {
//!     type_id: "pools",
//!     id: "queues",
//!     family: "queues",
//!     title: "Work of the queues",
//!     units: "items/s",
//!     priority: 3010,
//!     ..ChartDef::STACKED
//! };
//!
//! struct Queues {
//!     chart: DynChart,
//! }
//!
//! fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
//!     Ok(Box::new(Queues { chart: env.dynamic(&QUEUES).chart(Instance::default()) }))
//! }
//!
//! impl Module for Queues {
//!     fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
//!         let queues = [("fast", 10_u64), ("slow", 3)];
//!         // one that is not here the next time becomes obsolete
//!         self.chart.update(cx, queues.iter().map(|(name, items)| dyn_dim(name).incremental(*items)));
//!         Ok(())
//!     }
//! }
//! ```
//!
//! # A Function
//!
//! ```no_run
//! use std::sync::Arc;
//! use nd_plugin::*;
//!
//! /// What the module writes and the Function reads.
//! #[derive(Default)]
//! struct Known {
//!     pools: Number,
//! }
//!
//! const MODULE: ModuleDef<Known> = ModuleDef::new("pools.plugin", "pools", Start::Module(start));
//!
//! struct Pools {
//!     env: Env<Known>,
//! }
//!
//! fn start(env: &Env<Known>) -> Result<Box<dyn Module>, Failure> {
//!     Ok(Box::new(Pools { env: env.clone() }))
//! }
//!
//! impl Module for Pools {
//!     fn collect(&mut self, _: &Cx<'_>) -> Result<(), Failure> {
//!         self.env.shared().pools.set(7);
//!         Ok(())
//!     }
//! }
//!
//! fn answer(known: &Known, call: &Call) -> Answer {
//!     if call.arguments.iter().any(|word| word == "none") {
//!         return Answer::error(400, "ask for something");
//!     }
//!     Answer::json(format!("{{\"pools\":{}}}", known.pools.get()), 1)
//! }
//!
//! /// In place of `plugin.collect(&[MODULE], ())`.
//! fn work(plugin: Plugin) -> Result<(), End> {
//!     plugin.collect_and_answer(&[MODULE], Known::default(), |setup: &Arc<Setup<Known>>| {
//!         let setup = setup.clone();
//!         let answer = move |call: &Call| answer(&setup.shared, call);
//!         Functions::new(vec![Function::new("pools", "The pools of the kernel", answer)])
//!     })
//! }
//! ```
//!
//! To call it by hand, write a line to stdin and leave stdin open: an id, the seconds that the caller waits, the name with its
//! arguments, the rights and the name of the caller. The answer comes between `FUNCTION_RESULT_BEGIN` and
//! `FUNCTION_RESULT_END`, among the samples.
//!
//! ```text
//! (echo 'FUNCTION id1 10 "pools none" 0x13 "me"'; sleep 3) | cargo run -p pools-plugin -- 1
//! ```
//!
//! The function that answers is a plain one on a thread of its own, and may block. The caller gets an error at once when the
//! time is over or the call was cancelled; a function that works for long looks at [`Call::is_over`] and tells
//! [`Call::progress`].
//!
//! Most answers are tables. This one shows rows of names and numbers, as a table with a chart above it:
//!
//! ```
//! use nd_plugin::{*, fields::{FieldOptions, table_begin}, function_table::{bar_column, charts, columns, text_column}};
//!
//! fn answer(pools: &[(&str, u64)]) -> Answer {
//!     let mut json = JsonWriter::new(JsonOptions::MINIFY);
//!     // without a host name; the caller asks again each second
//!     table_begin(&mut json, None, 1, "The pools of the kernel");
//!     json.member_add_array("data");
//!     for (name, used) in pools {
//!         json.add_array_item_array();
//!         json.add_array_item_string(name);
//!         json.add_array_item_uint64(*used);
//!         json.array_close();
//!     }
//!     json.array_close();
//!     // in the order of the values in a row
//!     let key = FieldOptions { unique_key: true, visible: true, sticky: true, ..FieldOptions::default() };
//!     let most = pools.iter().map(|(_, used)| *used).max().unwrap_or(0);
//!     columns(&mut json, &[
//!         text_column("Pool", "Name of the pool", key),
//!         bar_column("Used", "Used items", "items", most as f64, true),
//!     ]);
//!     json.member_add_string("default_sort_column", "Used");
//!     charts(&mut json, &[("Use", &["Used"])], &[("Use", "Pool")]);
//!     Answer::table(json, 1)
//! }
//! # let body = String::from_utf8(answer(&[("small", 3)]).body).unwrap();
//! # assert!(body.contains("[\"small\",3]") && body.contains("\"expires\""), "{body}");
//! ```
//!
//! # What the start does
//!
//! On Unix, many plugins have rights of root, and whoever starts them chooses their environment. So [`run`] takes the variables it
//! knows, removes all of them, and closes what is open besides stdin, stdout and stderr, before anything else runs. Libraries
//! find no variable (`TZ`, `RUST_LOG`, proxies): give them what they need by their functions. Programs that a module starts
//! with [`Env::command`] get the variables of the daemon, `PATH` and `LC_ALL=C`. When [`Environment::is_privileged`], `PATH`
//! is a fixed one, and paths that the caller gives (host
//! prefix, directories of configuration, socket of the journal) are used only when nobody but root can change them.
//!
//! On Windows a caller has no rights that the program lacks. The environment stays, as the system and its libraries need
//! it, and programs that a module starts inherit it. [`run`] keeps stdin and stdout of the plugin from those programs.
//!
//! # The way of a sample
//!
//! ```text
//! module ──▶ Charts ──▶ PluginSink ──▶ Output ──▶ stdout
//!            (table)    (lines of     (whole blocks,
//!                        a chart)      one write for each tick)
//! Function ─▶ netdata-plugin-rt ─────────▲
//! ```
//!
//! # The end
//!
//! It comes by
//!
//! - `QUIT`, a signal (Unix), or a closed stdout;
//! - a closed stdin, in programs with Functions only: the others may be run by hand with nothing to read. On Windows, which
//!   has no signals, it ends them all when stdin is a pipe;
//! - [`About::restart_after`];
//! - [`Failure::End`] or [`Env::end_program`];
//! - no module that can work here, in programs without Functions: that disables the plugin, and the log names the reason of
//!   each module;
//! - modules that hang: all of them, for longer than two minutes in a call, or their [`ModuleDef::patience`]. The program
//!   ends as failed. One that hangs beside others that work is only logged;
//! - more than two calls of Functions that still hang a minute after their end, also as failed.
//!
//! Then the [`Stop`] is set, the callers of Functions that are under way get status 499, the threads have two seconds, and
//! the process ends, also when something hangs. Which line and status the daemon gets, and what it does then, is at [`End`].
//!
//! While the daemon does not read an answer that fills the pipe, a program with Functions does not hear `QUIT`: it ends by
//! what the daemon does three seconds later, a signal, or on Windows the end of its job.
//!
//! # Threads
//!
//! All modules share one thread and run one after the other. One that may wait for long gets its own by
//! [`ModuleDef::thread`], or asks in a helper of [`Env::spawn`]. A `start` that fails with `?` is tried again each minute;
//! only [`Failure::Disable`] is final.
//!
//! # Tests
//!
//! [`Rig`] runs a module over a directory that stands for the host, and records its charts:
//!
//! ```no_run
//! # use nd_plugin::*;
//! # const MODULE: ModuleDef = ModuleDef::new("pools.plugin", "pools", Start::Module(|_| Err(Failure::disable(""))));
//! // files at `host.path()`, as `proc/pools`; the last argument has options: `(section, name, value)`
//! let host = tempfile::tempdir().unwrap();
//! let mut rig = Rig::start(&MODULE, host.path(), []).unwrap();
//! rig.collect().unwrap();
//! // a second later
//! rig.after(1).unwrap();
//! assert_eq!(rig.recorder.chart("mem.pools").unwrap().value("used"), Some(3));
//! ```
//!
//! Give one test the reader of the daemon too: `rig.with_sink(PluginSink::to(TestDaemon::new()))`, from the crate
//! `nd-plugin-test`. What the daemon would refuse, and then disable the plugin for, panics there.
//!
//! [`Rig::start_with`] gives the module something made for the test in place of a device or a library. Charts that are to be
//! filled without their module have the `Bench` of `nd-plugin-test`.
//!
//! What a Function answers needs no program either: `answer(&known, &Call::of("pools", &["none"], None))`.
//!
//! # What not to do
//!
//! - No thread, and nothing that reads a variable, before [`run`].
//! - Do not write to stdout: it is stderr. Use the [`Output`].
//! - Do not handle SIGTERM, SIGINT or SIGHUP, and do not call `exit`: return from the body.

#![deny(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)
)]

mod arguments;
mod environment;
mod functions;
mod input;
mod output;
mod plugin;
mod sink;
#[cfg(unix)]
mod unix;
mod watch;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as system;
#[cfg(windows)]
use windows as system;

pub use arguments::Unknown;
pub use environment::Environment;
pub use functions::{Answer, Call, Function, Functions, HttpAccess};
pub use nd_collect_framework::*;
pub use nd_text::{JsonOptions, JsonWriter, fields};
pub use output::Output;
pub use plugin::{About, End, FOUR_HOURS, Plugin, run};
pub use sink::PluginSink;
