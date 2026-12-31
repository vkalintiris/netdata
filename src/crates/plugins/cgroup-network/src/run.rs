// SPDX-License-Identifier: GPL-3.0-or-later
//! What the program does once its rights and its environment are in order.

use std::{ffi::OsString, io::Write, path::PathBuf};

use crate::{
    args::{self, Command, Target},
    cgroup,
    environment::Environment,
    helper::Helper,
    pairs::Pairs,
    paths::{self, Host},
    veth,
};

const VERSION: &str = match option_env!("NETDATA_BUILD_VERSION") {
    Some(version) => version,
    None => concat!("v", env!("CARGO_PKG_VERSION")),
};
const USAGE: &str = "cgroup-network [ -p PID | --pid PID | --cgroup /path/to/cgroup ]";

/// `arguments` are those after the name of the program. Returns the exit code.
pub fn run(
    arguments: &[OsString],
    environment: &Environment,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> u8 {
    let Some(host) = Host::new(environment.host_prefix.clone(), environment.privileged) else {
        tracing::error!(source = "collector", "NETDATA_HOST_PREFIX is refused");
        return 1;
    };
    let target = match args::parse(arguments) {
        Command::Find(target) => target,
        Command::Version => {
            let _ = writeln!(err, "cgroup-network {VERSION}");
            return 0;
        }
        Command::BadPid(text) => {
            tracing::error!(source = "collector", "invalid pid '{}'", text.display());
            return 2;
        }
        Command::Usage => {
            let _ = writeln!(err, "{USAGE}");
            return 1;
        }
    };
    let helper =
        (!environment.on_kubernetes).then(|| Helper::new(&host.prefix, &environment.logging));
    match find(target, helper.as_ref(), &host) {
        Some(pairs) if !pairs.is_empty() => {
            // the daemon may have stopped reading; nothing is left to do then
            let _ = pairs.write_to(out);
            0
        }
        _ => 1,
    }
}

/// None when the cgroup path is refused.
fn find(target: Target, helper: Option<&Helper>, host: &Host) -> Option<Pairs> {
    let mut pairs = Pairs::default();
    let pid = match target {
        Target::Pid(pid) => {
            if let Some(helper) = helper {
                helper.run("--pid".as_ref(), pid.to_string().as_ref(), &mut pairs);
            }
            Some(pid)
        }
        Target::Cgroup(given) => {
            let given = PathBuf::from(given);
            let Some(directory) = paths::directory(&given, paths::holds_cgroups) else {
                tracing::error!(
                    source = "collector",
                    "cgroup '{}' is refused",
                    given.display()
                );
                return None;
            };
            let search = cgroup::search(&directory, paths::holds_cgroups);
            // a real cgroup has no links here, so the helper must not read this directory
            if let Some(helper) = helper
                && !search.has_link
            {
                helper.run("--cgroup".as_ref(), directory.as_os_str(), &mut pairs);
            }
            if search.pid.is_none() && pairs.is_empty() {
                tracing::error!(
                    source = "collector",
                    "no pid in cgroup '{}'",
                    directory.display()
                );
            }
            search.pid
        }
    };
    // last: it leaves the process in another network namespace
    if let Some(pid) = pid {
        veth::find(host, pid, &mut pairs);
    }
    Some(pairs)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On Kubernetes, so that no installed helper is run. Returns the code, stdout and stderr.
    fn outcome(arguments: &[&str], host_prefix: &str) -> (u8, Vec<u8>, String) {
        let arguments: Vec<OsString> = arguments.iter().map(OsString::from).collect();
        let environment = Environment::from_variables(&|name| match name {
            "NETDATA_HOST_PREFIX" => Some(host_prefix.into()),
            "KUBERNETES_SERVICE_HOST" | "KUBERNETES_SERVICE_PORT" => Some("x".into()),
            _ => None,
        });
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(&arguments, &environment, &mut out, &mut err);
        (code, out, String::from_utf8(err).unwrap())
    }

    #[test]
    fn exit_codes_and_an_empty_stdout() {
        let cases: &[(&[&str], u8)] = &[
            (&[], 1),
            (&["--help"], 1),
            (&["--other", "1"], 1),
            (&["--pid", "0"], 2),
            (&["-p", "abc"], 2),
            (&["--cgroup", "relative"], 1),
            (&["--cgroup", "/nonexistent-cgroup"], 1),
            (&["--cgroup", "/tmp;id"], 1),
            (&["--cgroup", "/proc"], 1),
        ];
        for (arguments, code) in cases {
            let (got, out, _) = outcome(arguments, "");
            assert_eq!((got, out.len()), (*code, 0), "{arguments:?}");
        }
        let version = format!("cgroup-network {VERSION}\n");
        assert_eq!(outcome(&["-V"], ""), (0, Vec::new(), version));
        assert_eq!(outcome(&["-V"], "/nonexistent-prefix").0, 1);
    }
}
