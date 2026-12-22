// SPDX-License-Identifier: GPL-3.0-or-later

//! The downloader's own process. Only `nd_fetch::Downloader` can start it.

fn main() -> std::process::ExitCode {
    nd_fetch::child::main()
}
