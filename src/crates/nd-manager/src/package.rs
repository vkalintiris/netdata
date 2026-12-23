// SPDX-License-Identifier: GPL-3.0-or-later

//! What comes with the manager itself, so that only its package can change it.

use nd_release::{KeyError, KeyRing, Version};
use std::path::PathBuf;
use std::time::Duration;

/// The version of the package. Its build sets it.
const VERSION: Option<&str> = option_env!("NETDATA_VERSION");

/// The fingerprint is in the documentation of the packages, which the same key signs.
const KEYS: [(&str, &str); 1] = [(
    "6E155DC153906B73765A74A99DD4A74CECFA8F4F",
    include_str!("../keys/netdatabot.asc"),
)];

pub struct Package {
    pub version: Version,
    /// Those that may sign releases.
    pub keys: KeyRing,
    pub timing: Timing,
    /// Runs the commands of this manager, for the service.
    pub manager: Program,
    /// Calls [`nd_fetch::child::main`].
    pub downloader: Program,
}

/// How to start a program.
#[derive(Clone, Debug)]
pub struct Program {
    pub path: PathBuf,
    pub args: Vec<String>,
}

/// The argument that makes this program the downloader.
pub const DOWNLOADER: &str = "--downloader";

impl Program {
    /// This program, also if a later one has taken its place on the disk: the two sides of a download must be of the same
    /// version.
    fn this(args: &[&str]) -> Self {
        Program {
            path: "/proc/self/exe".into(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
        }
    }
}

/// How long the service and the commands wait for what.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// Between two starts of an Agent that failed.
    pub pause: Duration,
    /// The same if only an update can help: `RestartSec` of the unit.
    pub restart: Duration,
    /// Between two questions to an Agent that starts. Later there are ten times fewer.
    pub ask: Duration,
    /// How long one answer may take.
    pub answer: Duration,
    /// Without any answer for this long, the Agent hangs.
    pub silence: Duration,
    /// How long an Agent may say that it is still starting. Reading a large database takes time, and an Agent may take
    /// three times as long as the one before.
    pub loading: Duration,
    /// How long an Agent has to run after its first answer until its release has passed the trial.
    pub trial: Duration,
    /// How long the old Agent may take to stop when another release replaces it. No service manager ends that wait. The
    /// Agent itself gives up earlier.
    pub stop: Duration,
    /// Between two looks at the store without a signal, for a command that died before it sent one.
    pub look: Duration,
    /// How long to wait for another process that changes the installation.
    pub lock: Duration,
    /// How long a command waits for the Agent to answer.
    pub patience: Duration,
    /// Between two looks for a new release, on average, and the longest pause after errors.
    pub period: Duration,
    /// The pause after the first error. It doubles with each.
    pub retry: Duration,
    /// The same while no release is installed, and the longest of these pauses.
    pub first_retry: Duration,
    pub longest_first_retry: Duration,
    /// The most that an update waits after its window has opened.
    pub spread: Duration,
    /// How long a release that failed is held back the first time. Then it is 7 and 30 times as long.
    pub held: Duration,
    /// How long nobody may have changed a file that is copied while the Agent runs.
    pub rest: Duration,
    /// How often the service saves how much time has passed. After a crash, the time since then counts again.
    pub save: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        let minutes = |n: u64| Duration::from_secs(n * 60);
        Timing {
            pause: Duration::from_secs(10),
            restart: Duration::from_secs(30),
            ask: Duration::from_secs(2),
            answer: Duration::from_secs(10),
            silence: minutes(15),
            loading: minutes(120),
            trial: minutes(5),
            stop: minutes(10),
            look: minutes(1),
            lock: Duration::from_secs(10),
            patience: minutes(10),
            period: minutes(24 * 60),
            retry: minutes(30),
            first_retry: Duration::from_secs(30),
            longest_first_retry: minutes(60),
            spread: minutes(60),
            held: minutes(24 * 60),
            rest: minutes(60),
            save: minutes(60),
        }
    }
}

impl Package {
    pub fn this() -> Result<Self, String> {
        Ok(Package {
            version: VERSION
                .ok_or("this nd-manager was built without the version of its package")?
                .parse()
                .map_err(|e| format!("this nd-manager was built with a wrong version: {e}"))?,
            keys: KeyRing::new(&KEYS).map_err(|e: KeyError| e.to_string())?,
            timing: Timing::default(),
            manager: Program::this(&[]),
            downloader: Program::this(&[DOWNLOADER]),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_keys_can_be_used() {
        KeyRing::new(&KEYS).unwrap();
    }
}
