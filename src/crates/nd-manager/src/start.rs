// SPDX-License-Identifier: GPL-3.0-or-later

//! Turns a request into a running program, as the policy says.

use crate::channel;
use crate::policy::{Program, RunAs};
use crate::proto::{CHANNEL_ENV, CHANNEL_FD, PROGRAMS_ENV, Request};
use crate::registry::{ChannelSlot, Child, Id, Inbox, Shared, Stop};
use crate::spawn::{Command, Spawned, spawn};
use crate::sys::socketpair;
use std::collections::BTreeMap;
use std::ffi::{CString, OsString};
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// As many as the kernel follows.
const MAX_LINKS: usize = 40;

pub struct Caller<'a> {
    pub id: Id,
    pub program: &'a str,
    pub inbox: &'a Arc<Inbox>,
}

/// Starts a program for `caller`, or for the manager itself. `fds` are its descriptors from 0 upwards.
pub fn start(
    shared: &Arc<Shared>,
    request: &Request,
    fds: &[OwnedFd],
    caller: Option<&Caller>,
) -> Result<(Id, Spawned), String> {
    let name = &request.program;
    let programs = &shared.config.policy.programs;
    let caller_policy = match caller {
        None => None,
        Some(caller) => match programs.get(caller.program) {
            Some(policy) if policy.may_start.contains(name) => Some((caller.id, policy)),
            _ => return Err(format!("'{}' may not start '{name}'", caller.program)),
        },
    };
    let program = programs
        .get(name)
        .ok_or_else(|| format!("unknown program '{name}'"))?;
    if request.args.len() > program.max_args {
        return Err(format!(
            "'{name}' takes at most {} arguments",
            program.max_args
        ));
    }
    if fds.len() > 3 + program.extra_fds {
        return Err(format!(
            "'{name}' takes at most {} extra descriptors",
            program.extra_fds
        ));
    }
    let own_user = shared.config.own_user.is_some();
    if own_user && program.user == RunAs::Setuid {
        return Err(format!("'{name}' needs root, which this manager is not"));
    }
    let available = shared.available.to(program.user);
    let capabilities = program.granted(available).map_err(|missing| {
        let why = if available == shared.available.capabilities {
            "the manager does not have"
        } else {
            "this kernel gives only to root"
        };
        format!("'{name}' needs capabilities {why}: {missing}")
    })?;
    // The resolved path: links in the original one may be replaced between the check and exec.
    let path = trusted_path(&shared.config.release.join(&program.path))?;
    let path = CString::new(path.as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    let mut argv = vec![path.clone()];
    for arg in &request.args {
        argv.push(CString::new(arg.as_str()).map_err(|_| "an argument contains a NUL byte")?);
    }

    let (ours, theirs) = if program.may_start.is_empty() {
        (None, None)
    } else {
        let (a, b) = socketpair(libc::SOCK_SEQPACKET).map_err(|e| e.to_string())?;
        (Some(a), Some(b))
    };
    let account = &shared.config.netdata;
    let (real_uid, uid, gid) = match program.user {
        _ if own_user => (account.uid, account.uid, account.gid),
        RunAs::Netdata => (account.uid, account.uid, account.gid),
        RunAs::Root => (0, 0, 0),
        RunAs::Setuid => (account.uid, 0, account.gid),
    };
    let command = Command {
        path,
        argv,
        envp: environment(shared, program, request, caller.is_none())?,
        real_uid,
        uid,
        gid,
        groups: match program.user {
            _ if own_user => None,
            RunAs::Root => Some(&[]),
            _ => Some(&account.groups),
        },
        capabilities,
        // Older kernels take effective uid 0 away at exec when no_new_privs is on and the real uid is another.
        no_new_privs: program.no_new_privs && program.user != RunAs::Setuid,
        // A setuid entry keeps effective uid 0 and so runs without no_new_privs. Mark it instead, so its helper code
        // can tell our privileged start from an unprivileged exec of a setuid file and trust the environment we give.
        lock_securebits: program.user == RunAs::Setuid,
        // Takes CAP_SETPCAP. no_new_privs does the same for a user that is not root.
        limit_children: program.no_new_privs && !own_user,
        directory: CString::new(shared.config.directory.as_os_str().as_bytes())
            .map_err(|e| e.to_string())?,
        fds: fds.iter().chain(&theirs).map(|fd| fd.as_fd()).collect(),
    };
    let inbox = ours.as_ref().map(|_| Arc::new(Inbox::default()));
    let child = |pid| Child {
        pid,
        program: name.clone(),
        caller: caller.map(|c| (c.id, c.inbox.clone())),
        channel: inbox.clone(),
        // The Agent may have much to save. How long that may take is for the service manager to say, where the
        // administrator can change it.
        grace: caller.map(|_| {
            let own = program.stop_seconds.map(|s| Duration::from_secs(s.into()));
            own.unwrap_or(shared.config.stop_grace)
        }),
        stop: Stop::No,
    };

    let (id, spawned) = {
        // Locked from the check to the insertion, so limits hold and the child cannot be reaped before it is known.
        let mut registry = shared.registry();
        registry.admit(name, program, caller_policy)?;
        let spawned = spawn(&command).map_err(|e| format!("cannot start '{name}': {e}"))?;
        (registry.insert(child(spawned.pid)), spawned)
    };
    if let (Some(ours), Some(inbox)) = (ours, inbox) {
        let slot = ChannelSlot::new(shared, name);
        if let Err(e) = channel::serve(shared, id, name, inbox, ours, slot) {
            shared.registry().kill(id);
            return Err(format!("cannot serve '{name}': {e}"));
        }
    }
    Ok((id, spawned))
}

fn environment(
    shared: &Shared,
    program: &Program,
    request: &Request,
    is_agent: bool,
) -> Result<Vec<CString>, String> {
    let mut env = BTreeMap::new();
    if program.service_env {
        let service = shared.config.service_env.iter();
        let kept =
            service.filter(|(name, _)| !is_for_manager(name) && (is_agent || !changes_code(name)));
        env.extend(kept.map(|(name, value)| (name.clone(), value.clone())));
    }
    env.extend(shared.config.env.clone());
    // Callers cannot know the list, so they send what they have and the rest is dropped.
    let allowed = request.env.iter();
    let common = &shared.config.policy.caller_env;
    for (name, value) in
        allowed.filter(|(name, _)| program.caller_env.contains(*name) || common.contains(*name))
    {
        env.insert(name.clone(), value.clone());
    }
    env.remove(CHANNEL_ENV);
    env.remove(PROGRAMS_ENV);
    if !program.may_start.is_empty() {
        let names: Vec<&str> = program.may_start.iter().map(String::as_str).collect();
        env.insert(CHANNEL_ENV.into(), CHANNEL_FD.to_string());
        env.insert(PROGRAMS_ENV.into(), names.join(" "));
    }
    env.iter()
        .map(|(k, v)| {
            CString::new(format!("{k}={v}")).map_err(|_| format!("'{k}' contains a NUL byte"))
        })
        .collect()
}

/// What the service manager tells the manager alone. With these, a program could speak for it.
fn is_for_manager(name: &str) -> bool {
    ["NOTIFY_SOCKET", "MAINPID"].contains(&name)
        || name.starts_with("WATCHDOG_")
        || name.starts_with("LISTEN_")
}

/// What makes the C library or a shell load code or change how it works. Meant for the Agent, if the administrator set
/// it: the kernel had the loader ignore it for programs with setuid or file capabilities.
fn changes_code(name: &str) -> bool {
    ["GLIBC_TUNABLES", "GCONV_PATH", "BASH_ENV", "ENV"].contains(&name)
        || name.starts_with("LD_")
        || name.starts_with("MALLOC_")
}

/// Resolves a path and refuses it if someone other than root can change what it leads to. Every part of the result is
/// then under root's control, so it still leads to the same file when it is run.
pub fn trusted_path(path: &Path) -> Result<PathBuf, String> {
    let error = |path: &Path, e: io::Error| format!("{}: {e}", path.display());
    let parts = |path: &Path| -> Vec<OsString> { path.iter().rev().map(Into::into).collect() };
    let mut real = PathBuf::new();
    let mut links = 0;
    let mut left = parts(path);
    // One part at a time, because a link must be in a directory of root's as much as what it leads to.
    while let Some(part) = left.pop() {
        if part == ".." {
            real.pop();
            continue;
        }
        let next = real.join(part);
        let meta = next.symlink_metadata().map_err(|e| error(&next, e))?;
        // Others can create files in a sticky directory, but not replace those of root. The mode of a link means
        // nothing. An access list that lets others write shows in the bits of the group.
        let sticky_dir = meta.is_dir() && meta.mode() & 0o1000 != 0;
        let open = meta.mode() & 0o022 != 0 && !sticky_dir && !meta.is_symlink();
        if meta.uid() != 0 || open {
            return Err(format!(
                "{} can be changed by users other than root",
                next.display()
            ));
        }
        if meta.is_symlink() {
            links += 1;
            if links > MAX_LINKS {
                return Err(error(path, io::Error::from_raw_os_error(libc::ELOOP)));
            }
            left.extend(parts(&next.read_link().map_err(|e| error(&next, e))?));
        } else {
            real = next;
        }
    }
    Ok(real)
}
