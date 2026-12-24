// SPDX-License-Identifier: GPL-3.0-or-later

//! What may be started, by whom, and with which privileges.
//!
//! The policy comes from the signed release. Callers name a program; they never choose its path, user or capabilities.

use crate::caps::CapSet;
use crate::proto::MAX_EXTRA_FDS;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::path::{Component, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunAs {
    /// The unprivileged Netdata account.
    Netdata,
    /// Uid 0, limited to the capabilities of the entry.
    Root,
    /// Effective uid 0 with the Netdata account as the real uid, as a setuid file would run. For helpers that check
    /// what their caller may access. Runs without no_new_privs, with which older kernels take effective uid 0 away at
    /// exec. The bounding set still limits it, and everything it starts.
    Setuid,
}

/// What the system lets the manager give away.
#[derive(Clone, Copy, Debug)]
pub struct Available {
    pub capabilities: CapSet,
    /// See [`crate::caps::has_ambient_set`].
    pub ambient: bool,
}

impl Available {
    /// Uid 0 has what its bounding set leaves. Any other user keeps only ambient capabilities at exec.
    pub fn to(&self, user: RunAs) -> CapSet {
        if self.ambient || user != RunAs::Netdata {
            self.capabilities
        } else {
            CapSet::EMPTY
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Program {
    /// Relative to the release, because each release has a directory of its own.
    pub path: PathBuf,
    /// No release has this program, only installations from source. nd-release checks that. It means nothing here,
    /// because a program that is not there does not start.
    #[serde(default)]
    pub only_from_source: bool,
    pub user: RunAs,
    /// The program does not start without these.
    #[serde(default)]
    pub capabilities: CapSet,
    /// The program starts without those of these the system does not provide, as in a container.
    #[serde(default)]
    pub optional_capabilities: CapSet,
    /// Sets in order of preference, for systems that lack a narrow capability and have a wide one: old kernels and
    /// containers. The program gets the first one the system provides in full, and does not start without any. An empty
    /// set at the end lets it start.
    #[serde(default)]
    pub first_of: Vec<CapSet>,
    /// Off only for programs with children that need setuid files or file capabilities, such as sudo or a mail
    /// program. Off also leaves the bounding set alone, because it limits what those files can grant. For uid 0 the
    /// bounding set is the limit itself, so there it must stay on.
    #[serde(default = "yes")]
    pub no_new_privs: bool,
    /// Environment variables the caller may set. All others come from the manager.
    #[serde(default)]
    pub caller_env: BTreeSet<String>,
    /// The program also gets the environment the administrator gave to the service: for configuration that refers to
    /// variables, proxies and the like. It comes from the manager, so no caller can change it.
    #[serde(default)]
    pub service_env: bool,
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
    /// How long the program gets to exit before it is killed. The manager's default applies when absent. Not for the
    /// Agent, which the service manager limits.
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
    /// Variables every program accepts from its caller, besides those of its own entry.
    #[serde(default)]
    pub caller_env: BTreeSet<String>,
    pub programs: BTreeMap<String, Program>,
}

impl Program {
    pub fn has_privileges(&self) -> bool {
        self.user != RunAs::Netdata || !self.all_capabilities().is_empty()
    }

    /// Everything the program can get on any system.
    pub fn all_capabilities(&self) -> CapSet {
        let named = self.capabilities.union(self.optional_capabilities);
        self.first_of.iter().fold(named, |all, set| all.union(*set))
    }

    /// What the program gets where `available` is provided.
    pub fn granted(&self, available: CapSet) -> Result<CapSet, String> {
        let missing = self.capabilities.difference(available);
        if !missing.is_empty() {
            return Err(missing.to_string());
        }
        let first = self
            .first_of
            .iter()
            .find(|set| set.difference(available).is_empty());
        if first.is_none() && !self.first_of.is_empty() {
            let sets: Vec<_> = self.first_of.iter().map(CapSet::to_string).collect();
            return Err(sets.join(", or "));
        }
        Ok(self
            .capabilities
            .union(self.optional_capabilities.intersection(available))
            .union(first.copied().unwrap_or_default()))
    }

    fn check(&self, name: &str) -> Result<(), String> {
        let plain = |part| matches!(part, Component::Normal(_));
        if !self.path.components().all(plain) {
            return Err("the path is not a plain one below the release".into());
        }
        // Callers read the names from a list separated by spaces.
        if !name.bytes().all(|b| b.is_ascii_graphic())
            || self.path.file_name() != Some(OsStr::new(name))
        {
            return Err("is not the file name of the path".into());
        }
        let required = self.capabilities;
        if !required.intersection(self.optional_capabilities).is_empty() {
            return Err("a capability is required and optional".into());
        }
        let certain = required.union(self.optional_capabilities);
        let repeats = |set: &CapSet| !set.intersection(certain).is_empty();
        let last = self.first_of.len().saturating_sub(1);
        let empty = self.first_of.iter().position(|set| set.is_empty());
        if self.first_of.iter().any(repeats) || empty.is_some_and(|at| at == 0 || at != last) {
            return Err("a first_of set repeats a capability, or is empty and not the last".into());
        }
        if !self.no_new_privs && self.user != RunAs::Netdata {
            return Err("only 'netdata' may have no_new_privs off".into());
        }
        if self.service_env && self.user != RunAs::Netdata {
            return Err("only 'netdata' may have service_env".into());
        }
        if self.extra_fds > MAX_EXTRA_FDS {
            return Err(format!("more than {MAX_EXTRA_FDS} extra_fds"));
        }
        if self.extra_fds > 0 && !self.may_start.is_empty() {
            return Err("extra_fds and may_start both need fd 3".into());
        }
        for (field, value) in [
            ("max_running", self.max_running),
            ("max_children", self.max_children),
        ] {
            if !(1..=LIMIT).contains(&value) {
                return Err(format!("{field} is not between 1 and {LIMIT}"));
            }
        }
        let refused = |var: &&String| !safe_env_name(var) || self.has_privileges() && is_path(var);
        if let Some(var) = self.caller_env.iter().find(refused) {
            return Err(format!("callers may not set '{var}'"));
        }
        Ok(())
    }
}

impl Policy {
    pub fn from_json(text: &str) -> Result<Self, String> {
        let policy: Policy = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let refused = |var: &&String| !safe_env_name(var) || is_path(var);
        if let Some(var) = policy.caller_env.iter().find(refused) {
            return Err(format!("callers may not set '{var}'"));
        }
        for (name, program) in &policy.programs {
            program.check(name).map_err(|e| format!("{name}: {e}"))?;
            if let Some(missing) = program
                .may_start
                .iter()
                .find(|n| !policy.programs.contains_key(*n))
            {
                return Err(format!(
                    "{name}: may start '{missing}', which is not in the policy"
                ));
            }
        }
        Ok(policy)
    }
}

/// Whether a variable tells where files are. With it, a caller would choose what a program with more privileges reads.
fn is_path(name: &str) -> bool {
    ["_DIR", "_DIRS", "_PATH", "_PREFIX"]
        .iter()
        .any(|end| name.ends_with(end))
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
        assert!(parse(r#"{"path":"p","user":"root"}"#).is_ok());
        assert!(parse(r#"{"path":"p","user":"root","extra_fds":8,"max_running":200}"#).is_ok());
        for bad in [
            r#"{"path":"/p","user":"root"}"#,
            r#"{"path":"../p","user":"root"}"#,
            r#"{"path":"p","user":"root","may_start":["q"]}"#,
            r#"{"path":"p","user":"root","caller_env":["LD_PRELOAD"]}"#,
            r#"{"path":"p","user":"root","caller_env":["PATH"]}"#,
            r#"{"path":"p","user":"root","capabilities":["everything"]}"#,
            r#"{"path":"p","user":"root","setuid":true}"#,
            r#"{"path":"x","user":"root"}"#,
            r#"{"path":"p","user":"root","caller_env":["NETDATA_MANAGER_FD"]}"#,
            r#"{"path":"p","user":"root","no_new_privs":false}"#,
            r#"{"path":"p","user":"setuid","no_new_privs":false}"#,
            r#"{"path":"p","user":"root","extra_fds":9}"#,
            r#"{"path":"p","user":"root","extra_fds":1,"may_start":["p"]}"#,
            r#"{"path":"p","user":"root","max_running":0}"#,
            r#"{"path":"p","user":"root","max_children":201}"#,
            r#"{"path":"p","user":"root","capabilities":["bpf"],"optional_capabilities":["bpf"]}"#,
            r#"{"path":"p","user":"root","capabilities":["bpf"],"first_of":[["bpf"]]}"#,
            r#"{"path":"p","user":"root","first_of":[[]]}"#,
            r#"{"path":"p","user":"root","first_of":[["bpf"],[],["chown"]]}"#,
            r#"{"path":"p","user":"root","service_env":true}"#,
            r#"{"path":"p","user":"setuid","service_env":true}"#,
            r#"{"path":"p","user":"root","caller_env":["NETDATA_LIB_DIR"]}"#,
            r#"{"path":"p","user":"netdata","capabilities":["bpf"],"caller_env":["NETDATA_HOST_PREFIX"]}"#,
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        for (var, accepted) in [("NETDATA_LOG_LEVEL", true), ("NETDATA_LIB_DIR", false)] {
            let text = format!(r#"{{"caller_env":["{var}"],"programs":{{}}}}"#);
            assert_eq!(Policy::from_json(&text).is_ok(), accepted, "{var}");
        }
    }

    /// A variable that no program may get is dropped without a word, and the plugin then works as if it was not set.
    #[test]
    fn every_variable_of_the_agent_is_allowed_or_known() {
        let not_passed = [
            // Plugins get it as an argument.
            "NETDATA_UPDATE_EVERY",
            // The manager sets these itself, or refuses them because they are paths.
            "LC_ALL",
            "NETDATA_HOST_PREFIX",
            "NETDATA_USER_PLUGINS_DIRS",
            "PATH",
            "PYTHONPATH",
            // No program of the policy reads them.
            "NETDATA_LISTEN_PORT",
            "NETDATA_VERSION",
            "PYTHONUNBUFFERED",
        ];
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let policy = std::fs::read_to_string(root.join("policy.json")).unwrap();
        let policy = Policy::from_json(&policy).unwrap();
        let agent = std::fs::read_to_string(root.join("../../daemon/environment.c")).unwrap();
        let set: Vec<&str> = agent
            .split("setenv(\"")
            .skip(1)
            .filter_map(|rest| rest.split('"').next())
            .collect();
        assert!(set.contains(&"NETDATA_HOSTNAME"), "{set:?}");
        for name in set {
            let allowed = policy.caller_env.contains(name)
                || policy
                    .programs
                    .values()
                    .any(|p| p.caller_env.contains(name));
            assert!(
                allowed != not_passed.contains(&name),
                "the Agent sets {name}: add it to `caller_env` of the programs that read it, or to this list"
            );
        }
    }

    #[test]
    fn grants_follow_what_the_system_has() {
        let set = |names: &[&str]| CapSet::from_names(names).unwrap();
        let policy = parse(
            r#"{"path":"p","user":"netdata","capabilities":["chown"],"optional_capabilities":["net_raw"],
            "first_of":[["bpf","perfmon"],["sys_admin"]]}"#,
        );
        let program = &policy.unwrap().programs["p"];
        for (available, granted) in [
            (
                &["chown", "bpf", "perfmon", "sys_admin", "net_raw", "kill"][..],
                Ok(set(&["chown", "bpf", "perfmon", "net_raw"])),
            ),
            (
                &["chown", "bpf", "sys_admin"],
                Ok(set(&["chown", "sys_admin"])),
            ),
            (&["sys_admin"], Err("chown".to_string())),
            (
                &["chown", "perfmon"],
                Err("perfmon, bpf, or sys_admin".to_string()),
            ),
        ] {
            assert_eq!(program.granted(set(available)), granted, "{available:?}");
        }
    }

    #[test]
    fn only_uid_0_keeps_capabilities_without_ambient_ones() {
        let capabilities = CapSet::from_names(&["bpf"]).unwrap();
        for (ambient, user, expected) in [
            (true, RunAs::Netdata, capabilities),
            (false, RunAs::Netdata, CapSet::EMPTY),
            (false, RunAs::Root, capabilities),
            (false, RunAs::Setuid, capabilities),
        ] {
            let available = Available {
                capabilities,
                ambient,
            };
            assert_eq!(available.to(user), expected, "{ambient} {user:?}");
        }
    }

    #[test]
    fn unprivileged_programs_may_get_paths_from_callers() {
        assert!(parse(r#"{"path":"p","user":"netdata","caller_env":["NETDATA_LIB_DIR"]}"#).is_ok());
    }

    #[test]
    fn names_are_words() {
        assert!(Policy::from_json(r#"{"programs":{"a b":{"path":"a b","user":"root"}}}"#).is_err());
    }

    #[test]
    fn defaults_are_the_safe_ones() {
        let policy = parse(r#"{"path":"p","user":"root"}"#).unwrap();
        let program = &policy.programs["p"];
        assert!(program.no_new_privs);
        assert!(program.capabilities.is_empty() && program.optional_capabilities.is_empty());
        assert_eq!(program.extra_fds, 0);
        assert!(!program.only_from_source);
    }
}
