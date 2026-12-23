// SPDX-License-Identifier: GPL-3.0-or-later

//! What comes with the manager itself, so that only its package can change it.

use nd_release::{KeyError, KeyRing, Version};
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
}

/// How long the service and the commands wait for what.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// Between two starts of an Agent that failed.
    pub pause: Duration,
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
}

impl Default for Timing {
    fn default() -> Self {
        let minutes = |n: u64| Duration::from_secs(n * 60);
        Timing {
            pause: Duration::from_secs(10),
            ask: Duration::from_secs(2),
            answer: Duration::from_secs(10),
            silence: minutes(15),
            loading: minutes(120),
            trial: minutes(5),
            stop: minutes(10),
            look: minutes(1),
            lock: Duration::from_secs(10),
            patience: minutes(10),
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
