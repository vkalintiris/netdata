// SPDX-License-Identifier: GPL-3.0-or-later
//! What asks the daemon to stop: the service manager, or the console in which somebody runs it. Nothing here asks for new
//! log files or health configuration, as signals do on Unix: `netdatacli` does.

use std::io;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use nd_status_file::ExitReason;
use tokio::signal::windows::{
    CtrlBreak, CtrlC, CtrlClose, CtrlLogoff, CtrlShutdown, ctrl_break, ctrl_c, ctrl_close,
    ctrl_logoff, ctrl_shutdown,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use super::service;
use crate::daemon::Request;
use crate::shutdown::DEADLINE;

/// What Windows gives a program whose console closes, before it ends it.
const CLOSE: Duration = Duration::from_secs(5);
/// At most this much of the time that Windows gives is kept back, to be gone before Windows ends the process.
const MOST_KEPT: Duration = Duration::from_secs(5);

/// The reason, and the name of the request.
type Asked = (ExitReason, &'static str);

struct Asks {
    sender: UnboundedSender<Asked>,
    receiver: Mutex<Option<UnboundedReceiver<Asked>>>,
}

// requests arrive on threads of Windows, and can be there before the daemon listens
static ASKS: LazyLock<Asks> = LazyLock::new(|| {
    let (sender, receiver) = unbounded_channel();
    Asks {
        sender,
        receiver: Mutex::new(Some(receiver)),
    }
});
static CONSOLE: Mutex<Option<Console>> = Mutex::new(None);
/// When Windows ends the process, if it does.
static END: Mutex<Option<Instant>> = Mutex::new(None);

/// The service has to stop, in `time` if Windows does not wait longer.
pub(super) fn ask(reason: ExitReason, name: &'static str, time: Option<Duration>) {
    if let Some(time) = time {
        set_end(time);
    }
    let _ = ASKS.sender.send((reason, name));
}

fn set_end(time: Duration) {
    let end = Instant::now() + time.saturating_sub(MOST_KEPT.min(time / 5));
    nd_base::lock(&END).get_or_insert(end);
}

/// What is left of the time that Windows gives for the stop.
pub fn time_to_stop() -> Duration {
    let end = *nd_base::lock(&END);
    end.map_or(DEADLINE, |end| {
        DEADLINE.min(end.saturating_duration_since(Instant::now()))
    })
}

struct Console {
    c: CtrlC,
    pause: CtrlBreak,
    close: CtrlClose,
    logoff: CtrlLogoff,
    shutdown: CtrlShutdown,
}

impl Console {
    fn listen() -> io::Result<Self> {
        Ok(Self {
            c: ctrl_c()?,
            pause: ctrl_break()?,
            close: ctrl_close()?,
            logoff: ctrl_logoff()?,
            shutdown: ctrl_shutdown()?,
        })
    }

    async fn next(&mut self) -> Asked {
        let goes_down = ExitReason::SIGTERM | ExitReason::SYSTEM_SHUTDOWN;
        let asked = tokio::select! {
            _ = self.c.recv() => return (ExitReason::SIGINT, "Ctrl-C"),
            _ = self.pause.recv() => return (ExitReason::SIGINT, "Ctrl-Break"),
            _ = self.close.recv() => (ExitReason::SIGTERM, "the close of the console"),
            _ = self.logoff.recv() => (ExitReason::SIGTERM, "the logoff of the user"),
            _ = self.shutdown.recv() => (goes_down, "the shutdown of the system"),
        };
        set_end(CLOSE);
        asked
    }
}

/// Listens to the console from now on. The service has none.
pub(super) fn prepare() {
    if service::is_service() {
        return;
    }
    match Console::listen() {
        Ok(console) => *nd_base::lock(&CONSOLE) = Some(console),
        Err(e) => tracing::error!("Cannot wait for Ctrl-C: {e}"),
    }
}

pub struct Requests {
    service: Option<UnboundedReceiver<Asked>>,
    console: Option<Console>,
}

impl Requests {
    /// Also gives what arrived since the start of the process.
    pub fn listen(_: &UnboundedSender<ExitReason>) -> Self {
        Self {
            service: nd_base::lock(&ASKS.receiver).take(),
            console: nd_base::lock(&CONSOLE).take(),
        }
    }

    pub async fn next(&mut self) -> Request {
        let (service, console) = (&mut self.service, &mut self.console);
        let (reason, name) = tokio::select! {
            Some(asked) = async { service.as_mut()?.recv().await } => asked,
            Some(asked) = async { Some(console.as_mut()?.next().await) } => asked,
            else => std::future::pending().await,
        };
        Request::Exit(reason, name)
    }
}
