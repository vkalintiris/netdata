// SPDX-License-Identifier: GPL-3.0-or-later
//! The tasks that run the plugins.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinSet;

use super::discovery::{self, Found};
use super::lines::{Lines, LinesEnd, read_timeout};
use super::policy::{End, GiveUp, History, Next, Report};
use super::{PLUGINS, PluginConfig};
use crate::child::{Child, Grace, Spawner};
use crate::spawn::{Command, Stderr, Stdout};
use crate::stdin::Stdin;

/// What a plugin is told before it is disconnected.
const QUIT: &[u8] = b"QUIT\n";
/// How long a handler has to return after the daemon asked to stop, and `QUIT` to be written.
const HANDLER_GRACE: Duration = Duration::from_secs(5);
const QUIT_GRACE: Duration = Duration::from_secs(1);
/// How long a part that panicked waits before it starts again, twice as long after each further panic, up to the last.
const PANIC_PAUSE: Duration = Duration::from_secs(5);
const PANIC_PAUSE_MAX: Duration = Duration::from_secs(600);

/// A plugin that is connected now.
#[derive(Clone, Debug)]
pub struct Plugin {
    /// The file name without its suffix, as in `[plugins]` and `[plugin:NAME]`.
    pub name: String,
    pub filename: String,
    pub(crate) path: PathBuf,
    pub update_every: u32,
    pub(crate) pid: u32,
}

/// The reader of what plugins print.
pub trait Handler: Send + Sync + 'static {
    /// Serves one run of a plugin: reads `lines` until it gives `None` or the plugin must be disconnected, and writes
    /// to `stdin` what the plugin has to be told. `stdin` may be cloned to write from elsewhere.
    /// At the stop of the daemon `lines` gives `None`. A handler that has not returned 5 seconds later is dropped.
    ///
    /// A panic is logged and ends the run; the plugin is started again after a pause, which grows with each.
    fn serve(
        &self,
        plugin: &Plugin,
        lines: &mut Lines,
        stdin: &Stdin,
    ) -> impl Future<Output = Report> + Send;
}

#[derive(Clone, Debug)]
pub struct Settings {
    /// `[directories] plugins`, the stock directory first.
    pub directories: Vec<PathBuf>,
    /// `[plugins] check for new plugins every`.
    pub scan_every: Duration,
    /// The update every of the host, the default of each plugin.
    pub update_every: u32,
    /// False in a container started with `NETDATA_LISTENER_PORT`, where the IPMI plugin is opt-in.
    pub ipmi_by_default: bool,
    /// The variables of every plugin, see [`crate::PluginEnv`].
    pub environment: Vec<(String, OsString)>,
}

struct Context<H> {
    spawner: Spawner,
    config: Arc<dyn PluginConfig>,
    settings: Settings,
    handler: Arc<H>,
    shutdown: watch::Receiver<bool>,
}

/// Runs the plugins until [`Supervisor::shutdown`]. Dropping it kills them.
pub struct Supervisor {
    shutdown: watch::Sender<bool>,
    scanner: tokio::task::JoinHandle<()>,
}

impl Supervisor {
    pub fn start<H: Handler>(
        spawner: Spawner,
        config: Arc<dyn PluginConfig>,
        settings: Settings,
        handler: Arc<H>,
    ) -> Self {
        let (shutdown, stopped) = watch::channel(false);
        let context = Arc::new(Context {
            spawner,
            config,
            settings,
            handler,
            shutdown: stopped,
        });
        Self {
            shutdown,
            scanner: tokio::spawn(restarted(
                "the search for plugins".to_owned(),
                context.shutdown.clone(),
                // a panic here drops the tasks of the plugins, which the next search starts again
                move || scan(context.clone()),
            )),
        }
    }

    /// Tells every plugin to quit, stops them as [`Child::stop`] does, and waits for them to be gone.
    pub async fn shutdown(mut self) {
        self.shutdown.send_replace(true);
        let _ = (&mut self.scanner).await;
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        // after shutdown() there is nothing left to abort
        if !*self.shutdown.borrow() {
            self.scanner.abort();
        }
    }
}

async fn stopped(shutdown: &mut watch::Receiver<bool>) {
    // an error means the supervisor is gone, which also stops
    let _ = shutdown.wait_for(|stop| *stop).await;
}

async fn scan<H: Handler>(context: Arc<Context<H>>) {
    let config = &*context.config;
    let settings = &context.settings;
    let run_new = config.boolean(PLUGINS, "enable running new plugins", true);
    // disabled unless somebody enables them
    config.boolean(PLUGINS, "slabinfo", false);
    config.boolean(PLUGINS, "otelcol", false);
    let ipmi = discovery::select_ipmi(
        config,
        &settings.directories,
        settings.ipmi_by_default && run_new,
    );

    // Dropping the set, when the supervisor is dropped, kills the plugins.
    let mut workers = JoinSet::new();
    // A plugin is known by its file name: the first directory wins, and one that was given up is not tried again.
    let mut known: HashSet<OsString> = HashSet::new();
    let mut broken = vec![None; settings.directories.len()];
    let mut obsolete_logged = false;
    let mut shutdown = context.shutdown.clone();

    while !*shutdown.borrow() {
        for (directory, broken) in settings.directories.iter().zip(&mut broken) {
            let found = match discovery::scan(directory) {
                Ok(found) => found,
                Err(e) => {
                    // once, not at every scan
                    if broken.replace(e.kind()) != Some(e.kind()) {
                        tracing::error!(
                            "cannot open plugins directory '{}': {e}",
                            directory.display()
                        );
                    }
                    continue;
                }
            };
            for plugin in found {
                if discovery::is_ipmi(&plugin.name) && ipmi.as_deref() != Some(&*plugin.path) {
                    continue;
                }
                if discovery::is_obsolete(&plugin.name) {
                    if !std::mem::replace(&mut obsolete_logged, true) {
                        tracing::info!(
                            "skipping obsolete plugin '{}'; the agent provides its function",
                            plugin.name
                        );
                    }
                    continue;
                }
                if !config.boolean(PLUGINS, &plugin.name, run_new)
                    || !known.insert(plugin.filename.clone())
                {
                    continue;
                }
                let context = context.clone();
                workers.spawn(restarted(
                    format!("the task of plugin '{}'", plugin.path.display()),
                    context.shutdown.clone(),
                    move || supervise(context.clone(), plugin.clone()),
                ));
            }
        }
        tokio::select! {
            () = stopped(&mut shutdown) => {}
            () = tokio::time::sleep(settings.scan_every.max(Duration::from_millis(10))) => {}
        }
    }
    while workers.join_next().await.is_some() {}
}

/// Runs `run` until it returns, again after a pause when it panics. What it held is dropped as it unwinds, which
/// ends the child it had.
async fn restarted<F: Future<Output = ()>>(
    what: String,
    mut shutdown: watch::Receiver<bool>,
    mut run: impl FnMut() -> F,
) {
    let mut pause = PANIC_PAUSE;
    while unless_panicked(run()).await.is_none() {
        tracing::error!("PLUGINSD: {what} panicked, starting it again in {pause:?}");
        tokio::select! {
            () = stopped(&mut shutdown) => return,
            () = tokio::time::sleep(pause) => {}
        }
        pause = (pause * 2).min(PANIC_PAUSE_MAX);
    }
}

/// `text` as one word of a shell line.
fn quote(text: &OsStr) -> OsString {
    let bytes = text.as_bytes();
    let plain = |c: &u8| c.is_ascii_alphanumeric() || b"/._-+:@%,=".contains(c);
    if !bytes.is_empty() && bytes.iter().all(plain) {
        return text.to_owned();
    }
    let mut out = vec![b'\''];
    for &c in bytes {
        if c == b'\'' {
            out.extend_from_slice(b"'\\''");
        } else {
            out.push(c);
        }
    }
    out.push(b'\'');
    OsString::from_vec(out)
}

/// The shell line of a plugin. The command options are shell text, as they are in C.
fn command_line(path: &Path, update_every: u32, options: &str) -> OsString {
    let mut line = OsString::from("exec ");
    line.push(quote(path.as_os_str()));
    line.push(format!(" {update_every} {options}"));
    line
}

async fn supervise<H: Handler>(context: Arc<Context<H>>, found: Found) {
    let section = format!("plugin:{}", found.name);
    let update_every =
        context
            .config
            .seconds(&section, "update every", context.settings.update_every);
    let options = context.config.text(&section, "command options", "");
    let filename = found.filename.to_string_lossy().into_owned();
    let mut command = Command::shell(command_line(&found.path, update_every, &options));
    command
        .envs(context.settings.environment.iter().map(|(k, v)| (k, v)))
        .stdin_pipe()
        .stdout(Stdout::Pipe)
        .stderr(Stderr::Log(filename.clone()));

    let mut shutdown = context.shutdown.clone();
    let mut history = History::default();
    let mut pause = PANIC_PAUSE;
    while !*shutdown.borrow() {
        let mut child = match context.spawner.spawn(&command) {
            Ok(child) => child,
            Err(e) => {
                tracing::error!("PLUGINSD: cannot start '{}': {e}", found.path.display());
                return;
            }
        };
        let plugin = Plugin {
            name: found.name.clone(),
            filename: filename.clone(),
            path: found.path.clone(),
            update_every,
            pid: child.id(),
        };
        let Some(run) = connect(&context, &plugin, &mut child).await else {
            return;
        };
        let ended = child.stop(Grace::default()).await;
        let collected = match run {
            Run::Served(report) => format!("{} successful data collections", report.collections),
            Run::Panicked => "a panic of its reader".to_owned(),
        };
        tracing::info!(
            source = "collector",
            "PLUGINSD: '{}' (pid {}) disconnected after {collected}: {ended}",
            plugin.path.display(),
            plugin.pid,
        );
        if *shutdown.borrow() {
            return;
        }
        let next = match run {
            Run::Served(report) => history.judge(report, &ended, update_every),
            // a defect of ours says nothing about the plugin, however the run ended
            Run::Panicked => {
                let wait = pause;
                pause = (pause * 2).min(PANIC_PAUSE_MAX);
                Next::Restart(wait)
            }
        };
        match next {
            Next::Restart(delay) => {
                tokio::select! {
                    () = stopped(&mut shutdown) => {}
                    () = tokio::time::sleep(delay) => {}
                }
            }
            Next::GiveUp(why) => {
                let reason = match why {
                    GiveUp::Disabled => "it disabled itself",
                    GiveUp::NeverCollected => "it failed and never collected anything",
                    GiveUp::TooManyFailures => "too many runs in a row collected nothing",
                    GiveUp::ExitedAbnormally => "it exited abnormally",
                };
                tracing::info!(
                    "PLUGINSD: '{}' will not be started again, {reason} ({ended})",
                    plugin.path.display()
                );
                return;
            }
        }
    }
}

/// The output of `future`, or `None` when it panicked.
async fn unless_panicked<F: Future>(future: F) -> Option<F::Output> {
    let mut future = pin!(future);
    std::future::poll_fn(|context| {
        // the future is not polled again after a panic
        match catch_unwind(AssertUnwindSafe(|| future.as_mut().poll(context))) {
            Ok(poll) => poll.map(Some),
            Err(_) => Poll::Ready(None),
        }
    })
    .await
}

/// How one connection to a plugin went.
#[derive(Clone, Copy)]
enum Run {
    Served(Report),
    /// The reader panicked.
    Panicked,
}

/// One run: the handler reads the lines. `None` when the child has no pipes, which its command asked for.
async fn connect<H: Handler>(
    context: &Context<H>,
    plugin: &Plugin,
    child: &mut Child,
) -> Option<Run> {
    let stdin = child.stdin.clone()?;
    let mut lines = Lines::new(
        child.stdout.take()?,
        read_timeout(plugin.update_every),
        context.shutdown.clone(),
    );
    let mut shutdown = context.shutdown.clone();
    let mut run = {
        let serve =
            unless_panicked(async { context.handler.serve(plugin, &mut lines, &stdin).await });
        let overdue = async {
            stopped(&mut shutdown).await;
            tokio::time::sleep(HANDLER_GRACE).await;
        };
        // what a handler that did not return had collected is not known
        let unknown = Report {
            collections: 0,
            end: End::Closed,
        };
        tokio::select! {
            report = serve => report.map_or_else(
                || {
                    tracing::error!(
                        "PLUGINSD: the reader of '{}' (pid {}) panicked, disconnecting it",
                        plugin.path.display(),
                        plugin.pid
                    );
                    Run::Panicked
                },
                Run::Served,
            ),
            () = overdue => Run::Served(unknown),
        }
    };
    if lines.end() == Some(LinesEnd::TooLong)
        && let Run::Served(report) = &mut run
    {
        report.end = End::ProtocolError;
    }
    if lines.end() != Some(LinesEnd::Eof) {
        // a plugin that does not read must not hold up its own disconnect
        let _ = tokio::time::timeout(QUIT_GRACE, stdin.write_all(QUIT)).await;
    }
    child.stdout = Some(lines.into_pipe());
    Some(run)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::stderr::{StderrLimits, TracingLog};

    fn exists(pid: u32) -> bool {
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid.cast_signed()), None).is_ok()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_task_that_panics_loses_its_child_and_runs_again() {
        let _turn = crate::SPAWNING.lock().await;
        let spawner =
            Spawner::new(Arc::new(TracingLog::new(|_| {})), StderrLimits::default()).unwrap();
        let pids = Arc::new(Mutex::new(Vec::new()));
        let (_stop, shutdown) = watch::channel(false);
        let run = {
            let pids = pids.clone();
            move || {
                let (spawner, pids) = (spawner.clone(), pids.clone());
                async move {
                    if !pids.lock().unwrap().is_empty() {
                        return;
                    }
                    let child = spawner.spawn(&Command::shell("exec sleep 60")).unwrap();
                    pids.lock().unwrap().push(child.id());
                    panic!("a panic of the task, on purpose");
                }
            }
        };
        let mut runs = 0;
        restarted("a test".to_owned(), shutdown, || {
            runs += 1;
            run()
        })
        .await;
        assert_eq!(runs, 2);
        let pid = pids.lock().unwrap()[0];
        for _ in 0..500 {
            if !exists(pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the child of the task that panicked still runs");
    }

    #[test]
    fn the_command_line_of_a_plugin() {
        // C: "exec %s %d %s"
        assert_eq!(
            command_line(Path::new("/usr/libexec/go.d.plugin"), 1, "debug -m x"),
            "exec /usr/libexec/go.d.plugin 1 debug -m x"
        );
        assert_eq!(
            command_line(Path::new("/a b/it's.plugin"), 5, ""),
            r#"exec '/a b/it'\''s.plugin' 5 "#
        );
    }
}
