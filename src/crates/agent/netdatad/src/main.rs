// SPDX-License-Identifier: GPL-3.0-or-later

fn main() -> std::process::ExitCode {
    netdatad::start::main()
}

// the daemon goes on without a module that panics, and stores what it collected before a panic ends it
#[cfg(not(panic = "unwind"))]
compile_error!("netdatad needs panic = \"unwind\": do not build it with the profile release-min");
