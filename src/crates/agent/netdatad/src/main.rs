// SPDX-License-Identifier: GPL-3.0-or-later

#![forbid(unsafe_code)]

// musl's allocator has one lock, and requests that are answered at the same time wait for it
#[cfg(target_env = "musl")]
#[global_allocator]
static ALLOCATOR: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() -> std::process::ExitCode {
    // With transparent huge pages the regions of mimalloc take several times the memory. It starts before this, so its
    // options are too late, and its build settings would depend on who builds. Plugins inherit this.
    #[cfg(target_env = "musl")]
    let _ = nix::sys::prctl::set_thp_disable(true);

    netdatad::start::main()
}

// the daemon goes on without a module that panics, and stores what it collected before a panic ends it
#[cfg(not(panic = "unwind"))]
compile_error!("netdatad needs panic = \"unwind\": do not build it with the profile release-min");
