// SPDX-License-Identifier: GPL-3.0-or-later

//! Users and groups. This program is static, so it can only read `/etc/passwd` and `/etc/group`. `getent` of the system
//! also knows the users of a directory service.

use crate::log;
use crate::sys::check;
use std::ffi::{CStr, CString};
use std::io::Read;
use std::os::fd::AsRawFd;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const GETENT: &str = "/usr/bin/getent";
/// A directory service can be on another system that does not answer.
const LIMIT: Duration = Duration::from_secs(10);
/// More than any answer needs.
const MAX_ANSWER: u64 = 1 << 20;
/// Of these sources, everything is in the files.
const LOCAL: [&str; 3] = ["files", "compat", "systemd"];

pub struct User {
    pub name: String,
    pub uid: libc::uid_t,
    pub gid: libc::gid_t,
    pub home: String,
}

/// An error means that nobody knows whether there is such a user.
pub fn user(name: &str) -> Result<Option<User>, String> {
    let Ok(c_name) = CString::new(name) else {
        return Ok(None);
    };
    // SAFETY: the name is a valid string. For the rest see of_record().
    let found = unsafe { of_record(libc::getpwnam(c_name.as_ptr())) };
    match found {
        // A number would be looked up as one.
        None if !name.is_empty() && !name.starts_with('-') && name.parse::<u32>().is_err() => {
            let answer = ask(&["passwd", name])?;
            Ok(answer.and_then(|line| parse(&line)))
        }
        found => Ok(found),
    }
}

/// The first user with this number.
pub fn user_with(uid: libc::uid_t) -> Result<Option<User>, String> {
    // SAFETY: see of_record().
    if let Some(found) = unsafe { of_record(libc::getpwuid(uid)) } {
        return Ok(Some(found));
    }
    Ok(ask(&["passwd", &uid.to_string()])?.and_then(|line| parse(&line)))
}

/// # Safety
/// The record is that of the last such call of the C library, and no other thread looks up accounts.
unsafe fn of_record(record: *const libc::passwd) -> Option<User> {
    // SAFETY: it is NULL or valid until the next such call.
    unsafe {
        let user = record.as_ref()?;
        let text = |text| CStr::from_ptr(text).to_string_lossy().into_owned();
        Some(User {
            name: text(user.pw_name),
            uid: user.pw_uid,
            gid: user.pw_gid,
            home: text(user.pw_dir),
        })
    }
}

fn parse(line: &str) -> Option<User> {
    let fields: Vec<_> = line.lines().next()?.split(':').collect();
    let [name, _, uid, gid, _, home, _] = fields[..] else {
        return None;
    };
    Some(User {
        name: name.into(),
        uid: uid.parse().ok()?,
        gid: gid.parse().ok()?,
        home: home.into(),
    })
}

/// The groups of a user that `/etc/group` does not have.
pub fn more_groups(name: &str) -> Vec<libc::gid_t> {
    let services = std::fs::read_to_string("/etc/nsswitch.conf").unwrap_or_default();
    if !has_other_groups(&services) {
        return Vec::new();
    }
    match ask(&["initgroups", name]) {
        Ok(line) => parse_groups(&line.unwrap_or_default()),
        // The Agent runs without them too.
        Err(e) => {
            log(&format!("cannot ask for all groups of '{name}': {e}"));
            Vec::new()
        }
    }
}

fn has_other_groups(services: &str) -> bool {
    let lines = services.lines().map(|line| line.split('#').next().unwrap());
    let sources = lines.filter_map(|line| {
        let (name, sources) = line.split_once(':')?;
        matches!(name.trim(), "group" | "initgroups").then_some(sources)
    });
    // What to do after an answer is in brackets, such as [NOTFOUND=return].
    sources.flat_map(str::split_whitespace).any(|source| {
        !LOCAL.contains(&source) && source.starts_with(|c: char| c.is_ascii_alphabetic())
    })
}

/// The name comes first.
fn parse_groups(line: &str) -> Vec<libc::gid_t> {
    let words = line.split_whitespace().skip(1);
    words.filter_map(|word| word.parse().ok()).collect()
}

/// None if there is no such entry.
fn ask(question: &[&str]) -> Result<Option<String>, String> {
    let error = |e: String| format!("{GETENT} {}: {e}", question.join(" "));
    let child = Command::new(GETENT)
        .args(question)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        // Then nothing is there but the files.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        child => child.map_err(|e| error(e.to_string()))?,
    };
    let pipe = child.stdout.take().expect("it is a pipe");
    let answer = read(&mut child, pipe, LIMIT);
    let _ = child.kill();
    let status = child.wait().map_err(|e| error(e.to_string()))?;
    let answer = answer.map_err(&error)?;
    match status.code() {
        Some(0) => Ok(Some(answer)),
        Some(2) => Ok(None),
        // It had answered everything and was about to end.
        None if !answer.is_empty() => Ok(Some(answer)),
        _ => Err(error(status.to_string())),
    }
}

/// Reads what a child writes to its pipe until it ends. The caller has to stop the child.
pub fn read(
    child: &mut Child,
    mut pipe: impl Read + AsRawFd,
    limit: Duration,
) -> Result<String, String> {
    let give_up_at = Instant::now() + limit;
    let mut answer = Vec::new();
    let mut part = [0; 4096];
    loop {
        let left = give_up_at.saturating_duration_since(Instant::now());
        let mut poll = libc::pollfd {
            fd: pipe.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: the structure is valid during the call.
        match check(unsafe { libc::poll(&mut poll, 1, left.as_millis() as libc::c_int) }) {
            Ok(0) => return Err(format!("no answer after {} s", limit.as_secs())),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            ready => ready.map_err(|e| e.to_string())?,
        };
        let size = pipe.read(&mut part).map_err(|e| e.to_string())?;
        if size == 0 {
            // It closes the pipe when it ends. Then there is a status, which a signal would hide.
            while child.try_wait().is_ok_and(|status| status.is_none())
                && Instant::now() < give_up_at
            {
                std::thread::sleep(Duration::from_millis(1));
            }
            return String::from_utf8(answer).map_err(|e| e.to_string());
        }
        answer.extend_from_slice(&part[..size]);
        if answer.len() as u64 > MAX_ANSWER {
            return Err("the answer is too long".into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_read() {
        let user = parse("nd:x:1001:1002:A user:/home/nd:/bin/sh\nother:x:1:1:::\n").unwrap();
        assert_eq!(
            (user.name.as_str(), user.uid, user.gid, user.home.as_str()),
            ("nd", 1001, 1002, "/home/nd")
        );
        for line in [
            "",
            "nd",
            "nd:x:-1:1:::",
            "nd:x:1::::",
            "nd:x:4294967296:1:::",
        ] {
            assert!(parse(line).is_none(), "{line}");
        }
        assert_eq!(
            parse_groups("nd                  10 20 x 30\n"),
            [10, 20, 30]
        );
        assert!(parse_groups("").is_empty());
    }

    #[test]
    fn directory_services_have_groups_too() {
        for (services, expected) in [
            ("", false),
            ("passwd: files sss\ngroup: files systemd\n", false),
            ("group:\tfiles [NOTFOUND=continue] systemd # ldap\n", false),
            ("group: files sss\n", true),
            ("initgroups: files ldap\n", true),
            (" group : files [SUCCESS=merge] winbind\n", true),
            ("# group: ldap\n", false),
        ] {
            assert_eq!(has_other_groups(services), expected, "{services}");
        }
    }

    #[test]
    fn a_service_that_does_not_answer_is_not_waited_for() {
        let mut child = Command::new("sleep")
            .arg("60")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let start = Instant::now();
        let pipe = child.stdout.take().unwrap();
        let result = read(&mut child, pipe, Duration::from_millis(100));
        assert!(result.unwrap_err().contains("no answer"));
        assert!(start.elapsed() < Duration::from_secs(10));
        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn a_missing_user_is_no_error() {
        assert!(user("no-such-user-here").is_ok_and(|user| user.is_none()));
        assert!(user("root").is_ok_and(|user| user.is_some_and(|user| user.uid == 0)));
        assert!(user_with(0).is_ok_and(|user| user.is_some_and(|user| user.name == "root")));
        for name in ["", "--help", "0", "a\0b"] {
            assert!(user(name).is_ok_and(|user| user.is_none()), "{name}");
        }
    }
}
