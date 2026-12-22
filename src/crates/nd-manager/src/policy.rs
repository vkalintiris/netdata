// SPDX-License-Identifier: GPL-3.0-or-later

//! What may be started, by whom, and with which privileges.
//!
//! The policy comes from the signed release. Callers name a program; they never choose its path, user or capabilities.

use crate::caps::CapSet;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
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
    #[serde(default)]
    pub capabilities: CapSet,
    /// Environment variables the caller may set. All others come from the manager.
    #[serde(default)]
    pub caller_env: BTreeSet<String>,
    #[serde(default)]
    pub max_args: usize,
    /// Programs this one may start in turn, over its own channel.
    #[serde(default)]
    pub may_start: BTreeSet<String>,
}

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
        assert!(parse(r#"{"path":"/x","user":"root"}"#).is_ok());
        for bad in [
            r#"{"path":"x","user":"root"}"#,
            r#"{"path":"/x","user":"root","may_start":["q"]}"#,
            r#"{"path":"/x","user":"root","caller_env":["LD_PRELOAD"]}"#,
            r#"{"path":"/x","user":"root","caller_env":["PATH"]}"#,
            r#"{"path":"/x","user":"root","capabilities":["everything"]}"#,
            r#"{"path":"/x","user":"root","setuid":true}"#,
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
