// SPDX-License-Identifier: GPL-3.0-or-later
//! A logger with files in a directory of the test, what stands in them, and another process that logs.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::thread::JoinHandle;

use nd_log::{Logger, Settings, invocation_id};
use nd_test::{Running, ThisTest};

/// How a line shows an error of the system: its key, and number 1 with its text.
#[cfg(unix)]
pub const ERROR: (&str, &str) = ("errno", "1, Operation not permitted");
#[cfg(windows)]
pub const ERROR: (&str, &str) = ("winerror", "1, Incorrect function.");

pub const INVOCATION: &str = "0123456789abcdef0123456789abcdef";

pub fn logger() -> Logger {
    Logger::new("netdata", invocation_id(Some(INVOCATION), None))
}

/// Every source to `<dir>/<source>.log`, with `options` before the '@'.
pub fn settings(dir: &Path, options: &str) -> Settings {
    let dir = dir.display().to_string();
    let mut s = Settings::defaults(&dir, false, None);
    for (setting, name) in [
        (&mut s.daemon, "daemon"),
        (&mut s.collector, "collector"),
        (&mut s.access, "access"),
        (&mut s.health, "health"),
        (&mut s.aclk, "aclk"),
    ] {
        *setting = format!("{options}@{dir}/{name}.log");
    }
    // the level of the section would hide the debug lines of these three
    s.level = "info".to_owned();
    s
}

/// The lines of a log file, without what changes from run to run.
pub fn lines(path: PathBuf) -> Vec<String> {
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    text.lines().map(without_volatile).collect()
}

/// The objects of a JSON log file, without what changes from run to run. Compared as values: the order of keys in
/// `serde_json` depends on the features that other crates turn on.
pub fn objects(path: PathBuf) -> Vec<serde_json::Value> {
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    text.lines()
        .map(|line| {
            let mut object: serde_json::Map<String, serde_json::Value> =
                serde_json::from_str(line).unwrap();
            for key in ["time", "tid", "thread"] {
                object.remove(key);
            }
            object.into()
        })
        .collect()
}

/// Drops `time`, `tid` and `thread` from a logfmt line.
pub fn without_volatile(line: &str) -> String {
    let mut line = line.to_owned();
    for key in ["time=", "tid=", "thread="] {
        if let Some(start) = line.find(key) {
            let end = line[start..]
                .find(' ')
                .map_or(line.len(), |n| start + n + 1);
            line.replace_range(start..end, "");
        }
    }
    line.trim_end().to_owned()
}

/// What a process that ended has left.
pub struct Ended {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
    pub dir: tempfile::TempDir,
}

impl Ended {
    /// A file in its directory.
    pub fn text(&self, name: &str) -> String {
        let path = self.dir.path().join(name);
        std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{name}: {error}"))
    }

    pub fn lines(&self, name: &str) -> Vec<String> {
        lines(self.dir.path().join(name))
    }
}

/// Runs `work` in another process, with a directory of its own, for what ends or changes a whole process. It is `test` once
/// more, which does not come back from here.
pub fn in_a_process(test: ThisTest, work: impl FnOnce(&Path)) -> Ended {
    if let Some(dir) = nd_test::part() {
        work(Path::new(&dir));
        std::process::exit(0);
    }
    let dir = tempfile::tempdir().unwrap();
    let mut child = Running::start(
        test.as_part(dir.path().to_str().unwrap())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    );
    let stdout = read_aside(child.stdout.take().unwrap());
    let stderr = read_aside(child.stderr.take().unwrap());
    Ended {
        status: child.end(),
        stdout: stdout.join().unwrap(),
        stderr: stderr.join().unwrap(),
        dir,
    }
}

fn read_aside(mut pipe: impl Read + Send + 'static) -> JoinHandle<String> {
    std::thread::spawn(move || {
        let mut said = Vec::new();
        pipe.read_to_end(&mut said).unwrap();
        String::from_utf8_lossy(&said).into_owned()
    })
}

/// A pipe as log file, with the end that reads from it.
#[cfg(unix)]
pub fn fifo(path: &Path) -> std::fs::File {
    use std::os::unix::fs::OpenOptionsExt as _;
    nix::unistd::mkfifo(path, nix::sys::stat::Mode::S_IRWXU).unwrap();
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .unwrap()
}
