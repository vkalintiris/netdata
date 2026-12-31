// SPDX-License-Identifier: GPL-3.0-or-later
//! The daemon once it has threads: its own commands, and the signals that it waits for until it stops. What starts, and in
//! which order, is in [`crate::boot`].

use std::path::Path;
use std::sync::Arc;

use nd_log::{Logger, fatal};
use nd_status_file::ExitReason;
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::mpsc;

use crate::boot::{self, Agent};
use crate::commands::{Command, Commands, Socket};
use crate::frame::Parts;
use crate::protocol::Answer;
use crate::settings::Settings;
use crate::shutdown::{Step, Timeline};
use crate::start::{Ground, Leftovers};
use crate::{logind, sys, system};

fn listen(kind: SignalKind) -> Signal {
    match signal(kind) {
        Ok(signal) => signal,
        Err(e) => fatal!("Cannot wait for signals: {e}"),
    }
}

struct Signals {
    interrupt: Signal,
    quit: Signal,
    terminate: Signal,
    hangup: Signal,
    user2: Signal,
}

enum Event {
    Exit(ExitReason, &'static str),
    ReopenLogs,
    ReloadHealth,
}

impl Signals {
    fn new() -> Self {
        Self {
            interrupt: listen(SignalKind::interrupt()),
            quit: listen(SignalKind::quit()),
            terminate: listen(SignalKind::terminate()),
            hangup: listen(SignalKind::hangup()),
            user2: listen(SignalKind::user_defined2()),
        }
    }

    async fn next(&mut self) -> Event {
        tokio::select! {
            _ = self.interrupt.recv() => Event::Exit(ExitReason::SIGINT, "SIGINT"),
            _ = self.quit.recv() => Event::Exit(ExitReason::SIGQUIT, "SIGQUIT"),
            _ = self.terminate.recv() => Event::Exit(ExitReason::SIGTERM, "SIGTERM"),
            _ = self.hangup.recv() => Event::ReopenLogs,
            _ = self.user2.recv() => Event::ReloadHealth,
        }
    }
}

/// Clients get answers from now on: until the daemon is ready, that it is starting.
fn serve_commands(
    parts: &mut Parts,
    commands: &Arc<Commands>,
    socket: &Path,
    leftovers: &Leftovers,
) {
    match Socket::bind(socket) {
        Ok(listening) => {
            leftovers.add(socket);
            let commands = commands.clone();
            parts.task(Step::RefuseWork, "commands", |stopping| {
                listening.serve(commands, stopping)
            });
        }
        Err(e) => tracing::error!(
            "Cannot listen on the command socket '{}': {e}. netdatacli will not work.",
            socket.display()
        ),
    }
}

/// The commands of the daemon itself. Those of the parts are given by them.
fn own_commands(agent: &Agent, exit: mpsc::UnboundedSender<ExitReason>) {
    let commands = &agent.commands;
    commands.on(Command::ReopenLogs, {
        let logger = agent.logger.clone();
        move |_| {
            reopen(&logger);
            Answer::silent()
        }
    });
    commands.on(Command::ShutdownAgent, move |_| {
        tracing::info!("COMMAND: Cleaning up to exit.");
        // when nobody listens it is exiting already
        let _ = exit.send(ExitReason::CMD_EXIT);
        Answer::leaving()
    });
    commands.on(Command::FatalAgent, |_| {
        fatal!("COMMAND: netdata now exits.")
    });
    commands.on(Command::DumpConfig, {
        let settings = agent.settings.clone();
        move |_| Answer::ok(settings.generated())
    });
    let files = Files {
        settings: agent.settings.clone(),
        cloud: agent.cloud.line.clone(),
    };
    files.commands(commands);
}

/// The configurations that `read-config` and `write-config` can name.
#[derive(Clone)]
struct Files {
    settings: Arc<Settings>,
    cloud: nd_cloud::Cloud,
}

impl Files {
    fn get(&self, file: &str, section: &str, name: &str) -> Option<String> {
        if file != "cloud" {
            return self.settings.config.lookup(section, name);
        }
        let known = (section == "global").then(|| self.cloud.conf_value(name))?;
        known.or_else(|| {
            Some(match name {
                "url" => self.cloud.url(),
                "proxy" => "env".into(),
                "insecure" => "no".into(),
                "token" | "rooms" => String::new(),
                _ => return None,
            })
        })
    }

    fn set(&self, file: &str, section: &str, name: &str, value: &str) {
        if file != "cloud" {
            self.settings.config.set(section, name, value);
        } else if section == "global" {
            self.cloud.set_conf_value(name, value);
        }
    }

    fn commands(self, commands: &Commands) {
        let files = self.clone();
        commands.on(Command::ReadConfig, move |arguments| {
            read_config(&files, arguments)
        });
        commands.on(Command::WriteConfig, move |arguments| {
            write_config(&self, arguments)
        });
    }
}

/// `file|section|name`
fn read_config(files: &Files, arguments: &str) -> Answer {
    let mut words = arguments.splitn(3, '|');
    let (Some(file), Some(section), Some(name)) = (words.next(), words.next(), words.next()) else {
        return Answer::refused();
    };
    match files.get(file, section, name) {
        Some(value) => Answer::ok(value),
        None => {
            tracing::error!(
                "Cannot execute read-config conf_file={file} section={section} / key={name} because no value set"
            );
            Answer::refused()
        }
    }
}

/// `file|section|name|value`. It changes what the daemon has in memory, not the file.
fn write_config(files: &Files, arguments: &str) -> Answer {
    let mut words = arguments.splitn(4, '|');
    let (Some(file), Some(section), Some(name), Some(value)) =
        (words.next(), words.next(), words.next(), words.next())
    else {
        return Answer::refused();
    };
    files.set(file, section, name, value);
    tracing::info!("write-config conf_file={file} section={section} key={name} value={value}");
    Answer::silent()
}

fn reopen(logger: &Logger) {
    logger.set_flood_protection_enabled(false);
    logger.reopen();
    logger.set_flood_protection_enabled(true);
}

/// The line that users look for in the journal.
fn log_exit(reasons: ExitReason) {
    let names = reasons.names().collect::<Vec<_>>().join(", ");
    let id = nd_log::msgid::EXIT;
    if reasons.is_normal() {
        tracing::info!(
            msg_id = %id,
            priority = "notice",
            "NETDATA SHUTDOWN: initializing shutdown with code due to: {names}"
        );
    } else {
        tracing::error!(
            msg_id = %id,
            priority = "critical",
            "NETDATA SHUTDOWN: initializing shutdown with code due to: {names}"
        );
    }
}

/// Runs the daemon to its end. `false` when a part had to be given up and may still run.
pub async fn run(mut ground: Ground) -> bool {
    // the signals that arrive during the start wait for its end
    let mut signals = Signals::new();
    sys::raise_held();
    let mut parts = Parts::default();

    ground.steps.next("commands liveness support");
    let commands = Arc::new(Commands::default());
    let (exit, mut exits) = mpsc::unbounded_channel();
    if nd_sys::HAS_SYSTEMD {
        tokio::spawn(logind::run(exit.clone()));
    }
    let leftovers = ground.leftovers.clone();
    serve_commands(&mut parts, &commands, &ground.socket, &leftovers);

    let (agent, unstarted) = boot::open(&mut parts, ground, commands).await;
    own_commands(&agent, exit);
    boot::start(&mut parts, &agent, unstarted).await;
    // after the status file: who sees it ready may end it at once, and that is no failed start
    agent.commands.set_ready();

    let reason = loop {
        let event = tokio::select! {
            event = signals.next() => event,
            Some(reason) = exits.recv() => break reason,
        };
        match event {
            Event::Exit(reason, name) => {
                tracing::info!("SIGNAL: Received {name}. Cleaning up to exit...");
                break reason;
            }
            Event::ReopenLogs => {
                tracing::info!("SIGNAL: Received SIGHUP. Reopening all log files...");
                // it waits for a line that is being written
                let logger = agent.logger.clone();
                tokio::task::spawn_blocking(move || reopen(&logger));
            }
            Event::ReloadHealth => {
                tracing::info!("SIGNAL: Received SIGUSR2. Reloading HEALTH configuration...");
                let commands = agent.commands.clone();
                tokio::task::spawn_blocking(move || commands.run(Command::ReloadHealth, ""));
            }
        }
    };

    let status = &agent.status;
    if nd_sys::HAS_SYSTEMD
        && reason == ExitReason::SIGTERM
        && system::is_stopping(&agent.scripts.spawner).await
    {
        status.exit.add(ExitReason::SYSTEM_SHUTDOWN);
    }
    // `set` also sees the marks of a system that stops, and a binary that was replaced
    status.exit.set(reason);
    agent.logger.set_flood_protection_enabled(false);
    log_exit(status.exit.get());
    parts.on_stop_blocking(Step::PidFile, "pid file", move || leftovers.remove());
    let timeline = Timeline::begin(status.clone());
    let complete = parts.stop(&timeline).await;
    timeline.end();
    complete
}
