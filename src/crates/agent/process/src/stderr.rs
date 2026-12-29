// SPDX-License-Identifier: GPL-3.0-or-later
//! What children write to stderr, line by line into the log.

use std::sync::Arc;
use std::time::Duration;

use nix::unistd::Pid;
use tokio::io::AsyncReadExt as _;
use tokio::net::unix::pipe;
use tokio::sync::oneshot;
use tokio::time::Instant;

/// Limits of one child.
#[derive(Clone, Copy, Debug)]
pub struct StderrLimits {
    /// A longer line is logged in pieces of this many bytes.
    pub line_max: usize,
    /// How many lines a child may log in each period. The rest are counted and dropped.
    pub lines: u32,
    pub period: Duration,
}

impl Default for StderrLimits {
    /// The line length of the log forwarder of C, and the default flood protection of the daemon.
    fn default() -> Self {
        Self {
            line_max: 8 * 1024,
            lines: 1000,
            period: Duration::from_secs(60),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StderrKind {
    /// Free text.
    Plain,
    /// A line of the logger of a plugin, in logfmt or JSON, with its own fields.
    Structured,
    /// This many lines passed the limit and are lost; the text is empty.
    Dropped(u64),
}

#[derive(Clone, Copy, Debug)]
pub struct StderrLine<'a> {
    /// The name given with [`Stderr::Log`](crate::Stderr::Log).
    pub name: &'a str,
    pub pid: u32,
    /// Without its newline and without control characters other than tabs.
    pub text: &'a str,
    pub kind: StderrKind,
}

pub trait StderrLog: Send + Sync {
    fn line(&self, line: StderrLine<'_>);
}

type RawLog = Box<dyn Fn(&[u8]) + Send + Sync>;

/// Logs through `tracing`, to the collector log. Structured lines go unchanged to `structured`, so that their fields
/// stay fields: the daemon writes them to what its logger gives children as stderr.
pub struct TracingLog {
    structured: RawLog,
}

impl TracingLog {
    /// `structured` receives one whole line, newline included.
    pub fn new(structured: impl Fn(&[u8]) + Send + Sync + 'static) -> Self {
        Self {
            structured: Box::new(structured),
        }
    }
}

impl StderrLog for TracingLog {
    fn line(&self, line: StderrLine<'_>) {
        let module = format!("plugins.d[{}]", line.name);
        match line.kind {
            StderrKind::Structured => {
                (self.structured)(format!("{}\n", line.text).as_bytes());
            }
            StderrKind::Plain => tracing::warn!(
                source = "collector",
                module = module.as_str(),
                tid = line.pid,
                "STDERR: {}",
                line.text
            ),
            StderrKind::Dropped(count) => tracing::warn!(
                source = "collector",
                module = module.as_str(),
                tid = line.pid,
                "STDERR: {count} lines dropped, too many of them"
            ),
        }
    }
}

/// Whether a line comes from a logger that netdata plugins use: a JSON object, or logfmt that starts with the time
/// or the level and has a message.
fn is_structured(text: &str) -> bool {
    if text.starts_with('{') {
        return text.ends_with('}') && text.contains("\"msg\":");
    }
    ["time=", "comm=", "level="]
        .iter()
        .any(|key| text.starts_with(key))
        && text.contains(" msg=")
}

struct Lines {
    name: String,
    pid: u32,
    log: Arc<dyn StderrLog>,
    limits: StderrLimits,
    partial: Vec<u8>,
    window: Instant,
    logged: u32,
    dropped: u64,
}

impl Lines {
    fn send(&self, text: &str, kind: StderrKind) {
        self.log.line(StderrLine {
            name: &self.name,
            pid: self.pid,
            text,
            kind,
        });
    }

    fn report_dropped(&mut self) {
        if self.dropped != 0 {
            let dropped = std::mem::take(&mut self.dropped);
            self.send("", StderrKind::Dropped(dropped));
        }
    }

    /// Logs what `partial` holds as one line.
    fn flush(&mut self) {
        let mut line = std::mem::take(&mut self.partial);
        line.retain(|&c| c == b'\t' || !c.is_ascii_control());
        if !line.iter().all(u8::is_ascii_whitespace) {
            if self.window.elapsed() >= self.limits.period {
                self.report_dropped();
                self.window = Instant::now();
                self.logged = 0;
            }
            if self.logged < self.limits.lines {
                self.logged += 1;
                let text = String::from_utf8_lossy(&line);
                let kind = if is_structured(&text) {
                    StderrKind::Structured
                } else {
                    StderrKind::Plain
                };
                self.send(&text, kind);
            } else {
                self.dropped += 1;
            }
        }
        line.clear();
        self.partial = line;
    }

    fn feed(&mut self, mut data: &[u8]) {
        let max = self.limits.line_max.max(1);
        while !data.is_empty() {
            let room = max.saturating_sub(self.partial.len());
            let newline = data.iter().take(room + 1).position(|&c| c == b'\n');
            let taken = newline.unwrap_or(room.min(data.len()));
            let (line, rest) = data.split_at(taken);
            self.partial.extend_from_slice(line);
            data = rest;
            if newline.is_some() {
                data = data.get(1..).unwrap_or_default();
                self.flush();
            } else if self.partial.len() >= max && !data.starts_with(b"\n") {
                self.flush();
            }
        }
    }
}

/// How long and how much is still read after the child ended, when a process outside its group holds the pipe.
const DRAIN_TIME: Duration = Duration::from_millis(200);
const DRAIN_BYTES: usize = 64 * 1024;

pub(crate) struct Forward {
    child_ended: oneshot::Sender<()>,
    task: tokio::task::JoinHandle<()>,
}

impl Forward {
    /// Waits for what the ended child had written to be logged.
    pub async fn finish(self) {
        // the task may have seen the end of the pipe and left
        let _ = self.child_ended.send(());
        let _ = self.task.await;
    }
}

pub(crate) fn forward(
    mut pipe: pipe::Receiver,
    name: String,
    pid: Pid,
    log: Arc<dyn StderrLog>,
    limits: StderrLimits,
) -> Forward {
    let (child_ended, mut ended) = oneshot::channel();
    let mut lines = Lines {
        name,
        pid: pid.as_raw().unsigned_abs(),
        log,
        limits,
        partial: Vec::new(),
        window: Instant::now(),
        logged: 0,
        dropped: 0,
    };
    let task = tokio::spawn(async move {
        let mut buffer = vec![0; 4096];
        let mut deadline = None;
        let mut after = 0;
        loop {
            let read = tokio::select! {
                read = pipe.read(&mut buffer) => read,
                _ = &mut ended, if deadline.is_none() => {
                    deadline = Some(Instant::now() + DRAIN_TIME);
                    continue;
                }
                () = tokio::time::sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => break,
            };
            let Ok(length @ 1..) = read else {
                break;
            };
            lines.feed(buffer.get(..length).unwrap_or_default());
            if deadline.is_some() {
                after += length;
                if after >= DRAIN_BYTES {
                    break;
                }
            }
        }
        lines.flush();
        lines.report_dropped();
    });
    Forward { child_ended, task }
}

#[cfg(test)]
mod tests {
    use super::is_structured;

    #[test]
    fn structured_lines_of_plugin_loggers() {
        // the two formats that nd_log writes for plugins, and the logfmt of go.d
        assert!(is_structured(
            r#"time=2026-01-01T00:00:00.000+00:00 comm=apps.plugin source=collector level=info msg="x""#
        ));
        assert!(is_structured("level=warn plugin=go.d msg=oops"));
        assert!(is_structured(r#"{"time":1,"msg":"x"}"#));
        assert!(!is_structured("python.d ERROR: msg=not logfmt"));
        assert!(!is_structured("time=12s passed"));
        assert!(!is_structured("{ not json"));
    }
}
