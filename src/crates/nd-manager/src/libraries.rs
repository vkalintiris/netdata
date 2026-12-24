// SPDX-License-Identifier: GPL-3.0-or-later

//! Plugins that need libraries of the system.
//!
//! Nearly all are static. If one of the others cannot start, the Agent goes on without it, and only its log has the words of
//! the loader. An administrator should hear it from the command that installs the component.

use crate::accounts::read;
use nd_release::Installed;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const PLUGINS: &str = "usr/libexec/netdata/plugins.d";
/// A directory with libraries can be on another system that does not answer.
const LIMIT: Duration = Duration::from_secs(10);

/// What to install for a library whose name does not tell.
const PACKAGES: &[(&str, &str)] = &[(
    "libodbc.so.2",
    "the package 'unixODBC' ('unixodbc' on Debian and Ubuntu)",
)];

/// One sentence or two for each plugin of a release that cannot start on this system.
pub fn problems(release: &Installed) -> Vec<String> {
    let mut problems = Vec::new();
    for (component, tree) in release.trees() {
        let Ok(entries) = fs::read_dir(tree.join(PLUGINS)) else {
            continue;
        };
        let mut plugins: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
        plugins.sort();
        for plugin in plugins {
            if let Some(problem) = loader(&plugin).and_then(|loader| ask(&loader, &plugin, LIMIT)) {
                let name = plugin.file_name().unwrap_or_default().to_string_lossy();
                problems.push(format!(
                    "'{component}' does not work on this system: {name} {problem}. The rest of Netdata works without it"
                ));
            }
        }
    }
    problems
}

/// The program that the kernel starts to load the libraries of this one. Static programs and scripts have none.
fn loader(program: &Path) -> Option<PathBuf> {
    const INTERPRETER: [u8; 4] = 3_u32.to_le_bytes();
    let file = File::open(program).ok()?;
    let mut header = [0; 64];
    file.read_exact_at(&mut header, 0).ok()?;
    // Of 64 bits, little-endian: no other program of a release has a loader.
    if !header.starts_with(b"\x7fELF\x02\x01") {
        return None;
    }
    let number = |bytes: &[u8]| u64::from_le_bytes(bytes.try_into().unwrap());
    let (start, count) = (
        number(&header[32..40]),
        u16::from_le_bytes([header[56], header[57]]),
    );
    (0..u64::from(count)).find_map(|n| {
        let mut segment = [0; 56];
        let at = start.checked_add(n * segment.len() as u64)?;
        file.read_exact_at(&mut segment, at).ok()?;
        if !segment.starts_with(&INTERPRETER) {
            return None;
        }
        let mut path = vec![0; usize::try_from(number(&segment[32..40])).ok()?.min(4096)];
        file.read_exact_at(&mut path, number(&segment[8..16]))
            .ok()?;
        let end = path.iter().position(|byte| *byte == 0)?;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(&path[..end])))
    })
}

/// None if the program can start. The loader looks for all libraries, and does not run the program.
fn ask(loader: &Path, program: &Path, limit: Duration) -> Option<String> {
    let child = Command::new(loader)
        .arg("--list")
        .arg(program)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return Some("needs glibc, and this system has another C library".into());
        }
        Err(e) => return Some(format!("needs {}, which fails: {e}", loader.display())),
    };
    let pipe = child.stderr.take().expect("it is a pipe");
    let errors = read(&mut child, pipe, limit);
    let _ = child.kill();
    let status = child.wait();
    match errors {
        // A version that is missing is an error only for a program that really starts.
        Ok(errors) if status.is_ok_and(|s| s.success()) && !is_missing(&errors) => None,
        Ok(errors) => Some(explain(&errors, program)),
        Err(e) => Some(format!("cannot start: {} gives {e}", loader.display())),
    }
}

/// Whether a library lacks a version that others need. That a library has no versions at all is only a warning.
fn is_missing(line: &str) -> bool {
    line.contains("' not found (required by ")
}

fn explain(error: &str, program: &Path) -> String {
    let mut lines = error.lines();
    let missing = lines.clone().find(|line| is_missing(line));
    let line = missing.or(lines.next()).unwrap_or("the loader fails");
    let line = line
        .strip_prefix(&*program.to_string_lossy())
        .and_then(|line| line.strip_prefix(": "))
        .unwrap_or(line);
    // There is a line for each version that is missing.
    let versions = error.split("version `GLIBC_").skip(1).filter_map(|rest| {
        let (major, minor) = rest.split_once("' not found")?.0.split_once('.')?;
        Some((major.parse::<u32>().ok()?, minor.parse::<u32>().ok()?))
    });
    if let Some((major, minor)) = versions.max() {
        return format!("needs glibc {major}.{minor} or later, and this system has an older one");
    }
    if let Some(rest) = line.strip_prefix("error while loading shared libraries: ")
        && let Some((library, reason)) = rest.split_once(": ")
        && reason.ends_with("No such file or directory")
    {
        let package = PACKAGES.iter().find(|(name, _)| *name == library);
        let package = package.map_or("the package that has it", |(_, package)| package);
        return format!(
            "needs the library {library}. Install {package}, then restart the service 'netdata'"
        );
    }
    format!("cannot start: {line}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn only_dynamic_programs_have_a_loader() {
        let dir = std::env::temp_dir().join(format!("nd-libraries-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("file");
        // A header, and one segment that leads to the name.
        let mut program = b"\x7fELF\x02\x01".to_vec();
        program.resize(120, 0);
        program[32] = 64;
        program[56] = 1;
        program[64] = 3;
        program[72] = 120;
        program[96] = 8;
        program.extend(b"/lib/ld\0");
        let check = |content: &[u8], expected: Option<&str>| {
            fs::write(&file, content).unwrap();
            assert_eq!(loader(&file).as_deref(), expected.map(Path::new));
        };
        check(&program, Some("/lib/ld"));
        check(&program[..125], None);
        check(&program[..100], None);
        check(b"#!/bin/sh\n", None);
        program[64] = 1;
        check(&program, None);
        program[56] = 0;
        check(&program, None);

        let answers = |script: &str| {
            fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
            fs::set_permissions(&file, PermissionsExt::from_mode(0o755)).unwrap();
            // Another test may start a process while the file is open for writing here.
            loop {
                match ask(&file, Path::new("/x/p"), Duration::from_secs(1)) {
                    Some(busy) if busy.contains("Text file busy") => {}
                    answer => return answer,
                }
            }
        };
        assert_eq!(answers(r#"[ "$*" = "--list /x/p" ]"#), None);
        assert_eq!(
            answers("echo /x/p: no idea >&2; exit 1").unwrap(),
            "cannot start: no idea"
        );
        assert_eq!(answers("exit 1").unwrap(), "cannot start: the loader fails");
        assert!(
            answers("exec sleep 60")
                .unwrap()
                .ends_with("gives no answer after 1 s")
        );
        let warning =
            "echo \"/x/p: libodbc.so.2: no version information available (required by /x/p)\" >&2";
        assert_eq!(answers(warning), None);
        let old = answers(&format!(
            "{warning}; echo \"/x/p: libc.so.6: version \\`GLIBC_2.28' not found (required by /x/y)\" >&2"
        ));
        assert!(old.unwrap().starts_with("needs glibc 2.28 or later"));
        assert!(
            ask(&dir.join("none"), Path::new("/x/p"), LIMIT)
                .unwrap()
                .starts_with("needs glibc, ")
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn errors_are_explained() {
        let explain = |error: &str| explain(error, Path::new("/x/p"));
        let missing = |library: &str| {
            explain(&format!(
                "/x/p: error while loading shared libraries: {library}: cannot open shared object file: No such file or directory\n"
            ))
        };
        assert_eq!(
            missing("libodbc.so.2"),
            "needs the library libodbc.so.2. Install the package 'unixODBC' ('unixodbc' on Debian and Ubuntu), then restart the service 'netdata'"
        );
        assert!(missing("libx.so.1").contains("libx.so.1. Install the package that has it"));
        assert_eq!(
            explain(
                "/x/p: /lib/libc.so.6: version `GLIBC_2.9' not found (required by /x/libmqe_r.so)\n\
                 /x/p: /lib/libc.so.6: version `GLIBC_2.28' not found (required by /x/libmqe_r.so)\n\
                 /x/p: /lib/libc.so.6: version `GLIBC_2.14' not found (required by /x/p)\n"
            ),
            "needs glibc 2.28 or later, and this system has an older one"
        );
        // Such as of a file that is there and cannot be used.
        let other = "error while loading shared libraries: libx.so.1: invalid ELF header";
        assert_eq!(explain(other), format!("cannot start: {other}"));
    }
}
