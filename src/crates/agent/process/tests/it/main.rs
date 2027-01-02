// SPDX-License-Identifier: GPL-3.0-or-later
//! Child processes, through the public interface and with real programs.

// what the daemon starts and stops
#[cfg(unix)]
mod children;
#[cfg(unix)]
mod clean_start;
#[cfg(unix)]
mod orphans;
#[cfg(unix)]
mod runs;
#[cfg(unix)]
mod scripts;
#[cfg(unix)]
mod stderr;
#[cfg(unix)]
mod supervisor;

// the same contract on Windows
#[cfg(windows)]
mod windows;

#[cfg(unix)]
mod support;
