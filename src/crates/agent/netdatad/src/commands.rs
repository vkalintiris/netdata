// SPDX-License-Identifier: GPL-3.0-or-later
//! The commands of `netdatacli`, and the socket they arrive on. A part gives the commands it knows with
//! [`Commands::on`], as endpoints are given to the router of the API.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::built;
use crate::protocol::{Answer, MAX_COMMAND};

macro_rules! commands {
    ($($command:ident = $name:literal, $parameters:literal, $help:literal;)*) => {
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        pub enum Command {
            $($command,)*
        }

        /// In the order of the search and of the help.
        const TABLE: &[(Command, &str, &str, &str)] =
            &[$((Command::$command, $name, $parameters, $help),)*];
    };
}

commands! {
    Help = "help", "", "Show this help menu.";
    ReloadHealth = "reload-health", "", "Reload health configuration.";
    ReopenLogs = "reopen-logs", "", "Close and reopen log files.";
    ShutdownAgent = "shutdown-agent", "", "Cleanup and exit the netdata agent.";
    FatalAgent = "fatal-agent", "", "Log the state and halt the netdata agent.";
    ReloadClaimingState = "reload-claiming-state", "", "Reload agent claiming state from disk.";
    ReloadLabels = "reload-labels", "", "Reload all localhost labels.";
    ReadConfig = "read-config", "", "";
    WriteConfig = "write-config", "", "";
    Ping = "ping", "",
        "Return with 'pong'; exit 0 when ready, 1 while initializing, 255 if the agent cannot be contacted.";
    AclkState = "aclk-state", "[json]",
        "Returns current state of ACLK and Netdata Cloud connection. (optionally in json).";
    Version = "version", "", "Returns the netdata version.";
    DumpConfig = "dumpconfig", "", "Returns the current netdata.conf on stdout.";
    DyncfgTree = "dyncfg-tree", "",
        "Returns the dynamic configuration tree of this agent as JSON (all configurations and their status).";
    MarkStaleNodesEphemeral = "mark-stale-nodes-ephemeral", "<node_id | machine_guid | hostname | ALL_NODES>",
        "Marks one or all disconnected nodes as ephemeral, while keeping their retention
      available for queries on both this Netdata Agent dashboard and Netdata Cloud";
    RemoveStaleNode = "remove-stale-node", "<node_id | machine_guid | hostname | ALL_NODES>",
        "Marks one or all disconnected nodes as ephemeral, and removes them
      so that they are no longer available for queries, from both this
      Netdata Agent dashboard and Netdata Cloud.";
    UpdateNodeInfo = "update-node-info", "",
        "Schedules an node update message for localhost to Netdata Cloud.";
    ReloadAlerts = "reload-alerts", "",
        "Reload the alert rules of alerts.d, and print what is wrong with them. Exit 1 when something is.";
}

fn help() -> String {
    let mut text = "The commands are:\n\n".to_owned();
    // those without a text are for scripts of ours
    for (_, name, parameters, help) in TABLE.iter().filter(|(.., help)| !help.is_empty()) {
        text.push_str("  ");
        text.push_str(name);
        if !parameters.is_empty() {
            text.push(' ');
            text.push_str(parameters);
        }
        text.push_str("\n      ");
        text.push_str(help);
        text.push_str("\n\n");
    }
    text
}

/// The command a line starts with, and its arguments. As in C anything may follow the name without a space.
fn parse(line: &str) -> Option<(Command, &str)> {
    let line = line.trim();
    TABLE.iter().find_map(|(command, name, ..)| {
        let arguments = line.strip_prefix(name)?;
        Some((*command, arguments.trim()))
    })
}

/// One call at a time: nothing gains from two reloads at once.
type Run = Arc<Mutex<dyn FnMut(&str) -> Answer + Send>>;

#[derive(Default)]
pub struct Commands {
    known: RwLock<HashMap<Command, Run>>,
    ready: AtomicBool,
}

impl Commands {
    /// `run` gets the arguments, on a thread that may block.
    pub fn on(&self, command: Command, run: impl FnMut(&str) -> Answer + Send + 'static) {
        self.known
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(command, Arc::new(Mutex::new(run)));
    }

    /// The daemon is up: from now on every command is accepted.
    pub fn set_ready(&self) {
        self.ready.store(true, Ordering::Release);
    }

    fn execute(&self, line: &str) -> Answer {
        let Some((command, arguments)) = parse(line) else {
            return Answer::failed("Illegal command. Please type \"help\" for instructions.");
        };
        let ready = self.ready.load(Ordering::Acquire);
        match command {
            Command::Help => return Answer::ok(help()),
            Command::Version => return Answer::ok(format!("netdata {}", built::VERSION)),
            Command::Ping => {
                return Answer {
                    code: u8::from(!ready),
                    ..Answer::ok("pong")
                };
            }
            // its readers parse stdout, and must see from the code that this is not it
            Command::DyncfgTree if !ready => return Answer::failed("Agent is initializing"),
            _ if !ready => return Answer::ok("Agent is initializing"),
            _ => {}
        }
        self.run(command, arguments)
    }

    /// Runs a command, whether the daemon is ready or not.
    pub fn run(&self, command: Command, arguments: &str) -> Answer {
        let run = self
            .known
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&command)
            .cloned();
        match run {
            Some(run) => {
                let mut run = run.lock().unwrap_or_else(PoisonError::into_inner);
                run(arguments)
            }
            None => Answer::failed("This agent runs without the part that executes this command."),
        }
    }
}

/// The open socket. It is removed when this is dropped.
pub struct Socket {
    listener: UnixListener,
    path: PathBuf,
}

impl Socket {
    /// The umask gives it to the user and the group of the daemon.
    pub fn bind(path: &Path) -> io::Result<Self> {
        remove(path);
        Ok(Self {
            listener: UnixListener::bind(path)?,
            path: path.to_path_buf(),
        })
    }

    /// Answers clients until `stopping`, and then those that wait for an answer.
    pub async fn serve(self, commands: Arc<Commands>, stopping: CancellationToken) {
        let mut clients = JoinSet::new();
        loop {
            tokio::select! {
                () = stopping.cancelled() => break,
                accepted = self.listener.accept() => match accepted {
                    Ok((client, _)) => {
                        clients.spawn(serve_client(client, commands.clone(), stopping.clone()));
                    }
                    Err(e) => {
                        tracing::error!("Cannot accept a client of the command socket: {e}");
                        // out of files: do not turn in circles
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    }
                },
                Some(_) = clients.join_next() => {}
            }
        }
        clients.join_all().await;
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        remove(&self.path);
    }
}

/// Removes a file that may be gone already.
pub fn remove(path: &Path) {
    if let Err(e) = fs::remove_file(path)
        && e.kind() != io::ErrorKind::NotFound
    {
        tracing::error!("Cannot remove '{}': {e}", path.display());
    }
}

async fn serve_client(
    mut client: UnixStream,
    commands: Arc<Commands>,
    stopping: CancellationToken,
) {
    let mut line = Vec::new();
    let read = async {
        // what is too long is read and forgotten, so that the client can finish
        (&mut client)
            .take(MAX_COMMAND as u64)
            .read_to_end(&mut line)
            .await?;
        tokio::io::copy(&mut client, &mut tokio::io::sink()).await
    };
    let read = tokio::select! {
        read = read => read,
        () = stopping.cancelled() => return,
    };
    if let Err(e) = read {
        tracing::error!("Cannot read from a client of the command socket: {e}");
        return;
    }
    let line = String::from_utf8_lossy(&line).into_owned();
    let Ok(answer) = tokio::task::spawn_blocking(move || commands.execute(&line)).await else {
        return;
    };
    // a client that went away needs no answer
    let _ = client.write_all(&answer.encode()).await;
    let _ = client.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_prefixes_of_the_line() {
        assert_eq!(parse(" ping \n"), Some((Command::Ping, "")));
        assert_eq!(parse("pingfoo"), Some((Command::Ping, "foo")));
        assert_eq!(
            parse("aclk-state  json "),
            Some((Command::AclkState, "json"))
        );
        assert_eq!(parse(""), None);
        assert_eq!(parse("pin"), None);
    }

    #[test]
    fn a_daemon_that_starts_answers_only_a_few() {
        let commands = Commands::default();
        commands.on(Command::ReopenLogs, |_| Answer::silent());
        assert_eq!(commands.execute("ping").code, 1);
        assert_eq!(commands.execute("ping").text.unwrap(), "pong");
        assert_eq!(
            commands.execute("reopen-logs"),
            Answer::ok("Agent is initializing")
        );
        assert_eq!(commands.execute("dyncfg-tree").code, 1);
        assert_eq!(commands.execute("version").code, 0);

        commands.set_ready();
        assert_eq!(commands.execute("ping"), Answer::ok("pong"));
        assert_eq!(commands.execute("reopen-logs"), Answer::silent());
        assert_eq!(commands.execute("reload-health").code, 1);
        assert_eq!(commands.execute("nothing").code, 1);
    }

    #[tokio::test]
    async fn the_socket_answers_and_goes_away() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("socket");
        // left by a run that crashed
        fs::write(&path, "").unwrap();
        let commands = Arc::new(Commands::default());
        commands.set_ready();
        commands.on(Command::AclkState, |arguments| Answer::ok(arguments));
        let stopping = CancellationToken::new();
        let socket = Socket::bind(&path).unwrap();
        let serving = tokio::spawn(socket.serve(commands, stopping.clone()));

        for (sent, expected) in [
            ("aclk-state json".to_owned(), "X0\0Ojson".to_owned()),
            (format!("aclk-state {}", "x".repeat(20_000)), {
                format!("X0\0O{}", "x".repeat(MAX_COMMAND - "aclk-state ".len()))
            }),
        ] {
            let mut client = UnixStream::connect(&path).await.unwrap();
            client.write_all(sent.as_bytes()).await.unwrap();
            client.shutdown().await.unwrap();
            let mut answer = String::new();
            client.read_to_string(&mut answer).await.unwrap();
            assert_eq!(answer, expected);
        }
        // one that says nothing does not hold up the end
        let _silent = UnixStream::connect(&path).await.unwrap();
        stopping.cancel();
        serving.await.unwrap();
        assert!(!path.exists());
    }
}
