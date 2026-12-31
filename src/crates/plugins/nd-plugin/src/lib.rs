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
//! | something that modules share, or show in a Function | a type of your own in [`Plugin::collect`]: [`Env::setup`]`.shared` |
//! | a Function | [`Plugin::collect_and_answer`], [`Function`], [`function_table`] for tables |
//! | to start again now and then, for libraries that leak | [`About::restart_after`] |
//! | a long start | [`Output::keep_alive`] now and then, and look at [`Plugin::stop`] |
//! | to give up | [`End::Disable`]; a module that cannot work here returns [`Failure::Disable`] |
//! | to be started again after a failure | a module returns [`Failure::End`]; before [`Plugin::collect`] it is [`End::Failed`] |
//! | more than two minutes for one call | [`ModuleDef::patience`]; it does not watch helpers of [`Env::spawn`], so a module that needs one calls [`Env::end_program`] |
//! | a line of the protocol that is not here | [`Output::send`], with whole lines |
//!
//! Logs go through the macros of `tracing`, to where the daemon logs.
//!
//! # A Function
//!
//! ```no_run
//! # use nd_plugin::*;
//! # const MODULES: &[ModuleDef<Known>] = &[];
//! /// What the module writes and the Function reads.
//! #[derive(Default)]
//! struct Known {
//!     pools: Number,
//! }
//!
//! # fn body(plugin: Plugin) -> Result<(), End> {
//! plugin.collect_and_answer(MODULES, Known::default(), |setup| {
//!     let setup = setup.clone();
//!     let answer = move |call: &Call| {
//!         if call.arguments.iter().any(|word| word == "none") {
//!             return Answer::error(400, "ask for something");
//!         }
//!         Answer::json(format!("{{\"pools\":{}}}", setup.shared.pools.get()), 1)
//!     };
//!     Functions::new(vec![Function::new("pools", "The pools of the kernel", answer)])
//! })
//! # }
//! ```
//!
//! It is a plain function on a thread of its own, and may block. The caller gets an error at once when the time is over or the
//! call was cancelled; a function that works for long looks at [`Call::is_over`] and tells [`Call::progress`].
//!
//! # What the start does
//!
//! Many plugins have rights of root, and whoever starts them chooses their environment. So [`run`] takes the variables it
//! knows, removes all of them, and closes what is open besides stdin, stdout and stderr, before anything else runs. Libraries
//! find no variable (`TZ`, `RUST_LOG`, proxies): give them what they need by their functions. Programs that a module starts
//! with [`Env::command`] get the variables of the daemon, `PATH` and `LC_ALL=C`. When [`Environment::is_privileged`], `PATH`
//! is a fixed one, and paths that the caller gives (host
//! prefix, directories of configuration, socket of the journal) are used only when nobody but root can change them.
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
//! It comes by `QUIT`, a signal, a closed stdout, [`About::restart_after`], [`Failure::End`],
//! or when no module can work here, which disables the plugin. Then the [`Stop`]
//! is set, the threads have two seconds, and the process ends, also when something hangs. What the daemon does after it is at
//! [`End`].
//!
//! When all modules hang in a call for longer than two minutes, or their [`ModuleDef::patience`], the program ends as failed and
//! the daemon starts it again. One that hangs beside others that work is only logged.
//!
//! # Threads
//!
//! All modules share one thread and run one after the other. One that may wait for long gets its own by
//! [`ModuleDef::thread`], or asks in a helper of [`Env::spawn`]. A `start` that fails with `?` is tried again each minute;
//! only [`Failure::Disable`] is final.
//!
//! # Tests
//!
//! [`Rig`] runs a module over a directory that stands for the host, and records its charts. Give it the reader of the daemon
//! too: `rig.sink = PluginSink::to(TestDaemon::new())`, from the crate `nd-plugin-test`. What the daemon would refuse, and
//! then disable the plugin for, panics there.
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
mod process;
mod sink;

pub use arguments::Unknown;
pub use environment::Environment;
pub use functions::{Answer, Call, Function, Functions, HttpAccess};
pub use nd_collect_framework::*;
pub use output::Output;
pub use plugin::{About, End, FOUR_HOURS, Plugin, run};
pub use sink::PluginSink;
