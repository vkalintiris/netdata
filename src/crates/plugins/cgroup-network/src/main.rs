// SPDX-License-Identifier: GPL-3.0-or-later
//! `cgroup-network`: prints the network interfaces of a container, as the host and the container name them.
//!
//! ```text
//! cgroup-network --cgroup <directory> | -p <pid> | --pid <pid>
//! ```
//!
//! Each line is `<interface on the host> <interface in the container>`. The exit code is 0 when there is a line, 1
//! when there is none or something is refused, and 2 for a pid that is not a positive number.
//!
//! # The way of the data
//!
//! 1. The pid is given, or is the first one of the cgroup ([`cgroup`]).
//! 2. `cgroup-network-helper.sh` finds tun/tap, libvirt and netnsid interfaces ([`helper`]). It is not run on
//!    Kubernetes.
//! 3. The interfaces of the host are read, the network namespace of the pid is entered, and its interfaces are read.
//!    The two ends of a virtual ethernet pair name each other's index ([`veth`]).
//! 4. What both found is merged and printed ([`pairs`]).
//!
//! # It is installed setuid root
//!
//! Its caller is not trusted: arguments, environment, open descriptors and every directory it names are hostile. What
//! protects it:
//!
//! - The few variables that are used are read first, then the environment is emptied ([`environment`]).
//! - It ends unless it can become root completely.
//! - Descriptors above 2 are closed for the programs it runs ([`descriptors`]).
//! - The helper is at a path fixed when this program was compiled. It gets a new environment of at most five
//!   variables with a fixed `PATH`, and no stdin.
//! - A cgroup path is resolved, must be on a cgroup or FUSE file system, and may hold only a few characters, since the
//!   helper is a shell script.
//! - `NETDATA_HOST_PREFIX` must hold a real procfs and sysfs. When the caller may have fewer rights than the program,
//!   only root may be able to change any directory of the path to it, and none may be a symbolic link ([`paths`]).
//! - A file under a directory of the caller is examined on an open handle before it is read: a regular file, not a
//!   symbolic link, on the expected file system, never more than a fixed size ([`files`]). A cgroup that has a link
//!   for its list of processes is not given to the helper.
//! - Only network namespaces are entered. The mount and pid namespaces and the root directory of the target are never
//!   used, so nothing that the target controls is loaded or run.
//! - The interfaces of a container come from the kernel over netlink; a reply that another process sent is dropped.
//! - It ends itself and the helper after five minutes ([`deadline`]).

mod args;
mod cgroup;
mod deadline;
mod descriptors;
mod environment;
mod files;
mod helper;
mod links;
mod logging;
mod pairs;
mod paths;
mod run;
mod veth;

#[cfg(test)]
mod test_support;

use std::{ffi::OsString, io::Write, process::ExitCode};

use nix::unistd::{Uid, setresuid};

use environment::Environment;

fn main() -> ExitCode {
    // before anything else, also before any line of log
    let environment = match Environment::take() {
        Ok(environment) => environment,
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "cgroup-network: {error}");
            return ExitCode::FAILURE;
        }
    };
    // the helper is a shell, which gives up the rights of root unless the real user is root too
    let root = Uid::from_raw(0);
    let became_root = setresuid(root, root, root);
    let closed = descriptors::close_inherited_on_exec();

    logging::install(&environment);
    if let Err(error) = became_root {
        tracing::error!(source = "collector", "cannot become root: {error}");
        return ExitCode::FAILURE;
    }
    if let Err(error) = closed.and_then(|()| deadline::start(deadline::LIMIT)) {
        tracing::error!(source = "collector", "cannot start: {error}");
        return ExitCode::FAILURE;
    }

    let arguments: Vec<OsString> = std::env::args_os().skip(1).collect();
    let code = run::run(
        &arguments,
        &environment,
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    );
    ExitCode::from(code)
}
