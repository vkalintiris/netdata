// SPDX-License-Identifier: GPL-3.0-or-later

//! What may be started, by whom, and with which privileges.
//!
//! The policy comes from the signed release. Callers name a program; they never choose its path, user or capabilities.

use crate::caps::CapSet;
use crate::proto::MAX_EXTRA_FDS;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunAs {
    /// The unprivileged Netdata account.
    Netdata,
    /// Uid 0, limited to the capabilities of the entry.
    Root,
    /// Effective uid 0 with the Netdata account as the real uid, as a setuid file would run. For helpers that check
    /// what their caller may access.
    Setuid,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Program {
    pub path: PathBuf,
    pub user: RunAs,
    /// The program does not start without these.
    #[serde(default)]
    pub capabilities: CapSet,
    /// The program starts without those of these the system does not provide, as in a container.
    #[serde(default)]
    pub optional_capabilities: CapSet,
    /// Off only for programs with children that need setuid files or file capabilities, such as sudo or a mail
    /// program. Off also leaves the bounding set alone, because it limits what those files can grant. For uid 0 the
    /// bounding set is the limit itself, so there it must stay on.
    #[serde(default = "yes")]
    pub no_new_privs: bool,
    /// Environment variables the caller may set. All others come from the manager.
    #[serde(default)]
    pub caller_env: BTreeSet<String>,
    #[serde(default)]
    pub max_args: usize,
    /// Programs this one may start in turn, over its own channel.
    #[serde(default)]
    pub may_start: BTreeSet<String>,
    /// How many descriptors a caller may pass besides stdio. They become fd 3 and upwards.
    #[serde(default)]
    pub extra_fds: usize,
    /// How many of this program may run at once, for all callers together.
    #[serde(default = "default_max_running")]
    pub max_running: usize,
    /// How many programs this one may have running at once.
    #[serde(default = "default_max_children")]
    pub max_children: usize,
    /// How long the program gets to exit before it is killed. The manager's default applies when absent.
    pub stop_seconds: Option<u32>,
}

fn yes() -> bool {
    true
}

fn default_max_running() -> usize {
    4
}

fn default_max_children() -> usize {
    64
}

/// Keeps the descriptors held for one caller, a few per program, below the usual limit of 1024.
const LIMIT: usize = 200;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub programs: BTreeMap<String, Program>,
}

impl Policy {
    pub fn from_json(text: &str) -> Result<Self, String> {
        let policy: Policy = serde_json::from_str(text).map_err(|e| e.to_string())?;
        for (name, program) in &policy.programs {
            if !program.path.is_absolute() {
                return Err(format!("{name}: the path is not absolute"));
            }
            // Callers read the names from a list separated by spaces.
            if !name.bytes().all(|b| b.is_ascii_graphic())
                || program.path.file_name() != Some(OsStr::new(name))
            {
                return Err(format!("{name}: is not the file name of the path"));
            }
            if !program
                .capabilities
                .intersection(program.optional_capabilities)
                .is_empty()
            {
                return Err(format!("{name}: a capability is required and optional"));
            }
            if !program.no_new_privs && program.user != RunAs::Netdata {
                return Err(format!("{name}: only 'netdata' may have no_new_privs off"));
            }
            if program.extra_fds > MAX_EXTRA_FDS {
                return Err(format!("{name}: more than {MAX_EXTRA_FDS} extra_fds"));
            }
            if program.extra_fds > 0 && !program.may_start.is_empty() {
                return Err(format!("{name}: extra_fds and may_start both need fd 3"));
            }
            for (field, value) in [
                ("max_running", program.max_running),
                ("max_children", program.max_children),
            ] {
                if !(1..=LIMIT).contains(&value) {
                    return Err(format!("{name}: {field} is not between 1 and {LIMIT}"));
                }
            }
            if let Some(missing) = program
                .may_start
                .iter()
                .find(|n| !policy.programs.contains_key(*n))
            {
                return Err(format!(
                    "{name}: may start '{missing}', which is not in the policy"
                ));
            }
            if let Some(var) = program.caller_env.iter().find(|v| !safe_env_name(v)) {
                return Err(format!("{name}: callers may not set '{var}'"));
            }
        }
        Ok(policy)
    }
}

/// Without setuid or file capabilities the dynamic loader does not scrub its variables, so the policy must not
/// let a caller set anything that loads or runs code.
fn safe_env_name(name: &str) -> bool {
    name.starts_with("NETDATA_")
        && !name.starts_with("NETDATA_MANAGER_")
        && name
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(program: &str) -> Result<Policy, String> {
        Policy::from_json(&format!(r#"{{"programs":{{"p":{program}}}}}"#))
    }

    #[test]
    fn unsafe_entries_are_refused() {
        assert!(parse(r#"{"path":"/p","user":"root"}"#).is_ok());
        assert!(parse(r#"{"path":"/p","user":"root","extra_fds":8,"max_running":200}"#).is_ok());
        for bad in [
            r#"{"path":"p","user":"root"}"#,
            r#"{"path":"/p","user":"root","may_start":["q"]}"#,
            r#"{"path":"/p","user":"root","caller_env":["LD_PRELOAD"]}"#,
            r#"{"path":"/p","user":"root","caller_env":["PATH"]}"#,
            r#"{"path":"/p","user":"root","capabilities":["everything"]}"#,
            r#"{"path":"/p","user":"root","setuid":true}"#,
            r#"{"path":"/x","user":"root"}"#,
            r#"{"path":"/p","user":"root","caller_env":["NETDATA_MANAGER_FD"]}"#,
            r#"{"path":"/p","user":"root","no_new_privs":false}"#,
            r#"{"path":"/p","user":"setuid","no_new_privs":false}"#,
            r#"{"path":"/p","user":"root","extra_fds":9}"#,
            r#"{"path":"/p","user":"root","extra_fds":1,"may_start":["p"]}"#,
            r#"{"path":"/p","user":"root","max_running":0}"#,
            r#"{"path":"/p","user":"root","max_children":201}"#,
            r#"{"path":"/p","user":"root","capabilities":["bpf"],"optional_capabilities":["bpf"]}"#,
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn names_are_words() {
        assert!(
            Policy::from_json(r#"{"programs":{"a b":{"path":"/a b","user":"root"}}}"#).is_err()
        );
    }

    #[test]
    fn defaults_are_the_safe_ones() {
        let policy = parse(r#"{"path":"/p","user":"root"}"#).unwrap();
        let program = &policy.programs["p"];
        assert!(program.no_new_privs);
        assert!(program.capabilities.is_empty() && program.optional_capabilities.is_empty());
        assert_eq!(program.extra_fds, 0);
    }
}
