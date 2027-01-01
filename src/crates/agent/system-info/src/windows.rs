// SPDX-License-Identifier: GPL-3.0-or-later
//! What is done in its own way on Windows. What Windows is asked for itself is here and below; what follows from the
//! answers is in [`crate::windows_facts`].

pub(crate) mod guid;
mod machine;
mod registry;
pub(crate) mod timezone;

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::oneshot;

use crate::info::SystemInfo;
use crate::runtime::RuntimeDetection;
use crate::script::{SCRIPT_TIMEOUT, ScriptError, StartupAnswer};
use crate::windows_facts::Facts;

/// What C reports of every agent on Windows, whatever the file of the installer says.
pub(crate) const INSTALL_TYPE: Option<&str> = Some("netdata_installer.exe");

/// Somebody still waits for an answer of Windows.
static IS_ASKING: AtomicBool = AtomicBool::new(false);

/// Asks on a thread of its own: a dead disk must not hold up the daemon, nor its stop. There is one such thread at most,
/// however long a disk is dead.
async fn facts() -> Result<Facts, ScriptError> {
    if IS_ASKING.swap(true, Ordering::AcqRel) {
        return Err(ScriptError::Deadline);
    }
    let (sender, receiver) = oneshot::channel();
    std::thread::Builder::new()
        .name("system-info".to_owned())
        .spawn(move || {
            let facts = machine::facts();
            IS_ASKING.store(false, Ordering::Release);
            // nobody waits for it any more after the time limit
            let _ = sender.send(facts);
        })
        .map_err(|e| {
            IS_ASKING.store(false, Ordering::Release);
            ScriptError::Spawn(e)
        })?;
    tokio::time::timeout(SCRIPT_TIMEOUT, receiver)
        .await
        .map_err(|_| ScriptError::Deadline)?
        .map_err(|_| ScriptError::Io(io::ErrorKind::BrokenPipe.into()))
}

impl SystemInfo {
    /// What C asks Windows at startup, without the hardware, see [`SystemInfo::set_hardware`]. The script is that of the
    /// other systems and is not run.
    pub async fn detect(&mut self, _script: &Path) -> Result<StartupAnswer, ScriptError> {
        Ok(facts().await?.apply(self))
    }
}

impl RuntimeDetection {
    /// What is looked at again while the daemon runs.
    pub async fn of_this_machine() -> Result<Self, ScriptError> {
        Ok(facts().await?.runtime())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::info::SystemField as F;
    use crate::timezone::{Sources, detect};

    // `--nocapture` shows what is said of the machine, to compare with the C daemon
    #[tokio::test]
    async fn the_machine_answers_all_that_is_asked() {
        let mut info = SystemInfo::default();
        let answer = info.detect(Path::new("none")).await.unwrap();
        assert_eq!(answer.applied.len(), 4);
        info.to_labels(|name, value| println!("label {name}={value}"));
        for field in [
            F::KernelVersion,
            F::Architecture,
            F::HostCores,
            F::HostCpuModel,
            F::HostRamTotal,
            F::HostDiskSpace,
            F::HostOsIdLike,
            F::HostOsLabelEdition,
            F::HostOsLabelBuild,
        ] {
            let value = info.get(field);
            assert!(value.is_some_and(|value| value != "unknown"), "{field:?}");
        }
        assert!(!info.update(&RuntimeDetection::of_this_machine().await.unwrap()));

        let now = nd_base::now_us() / 1_000_000;
        let sources = Sources::system();
        let detected = detect(&sources, None, now as i64);
        let timezone = detected.resolve(&sources, None, now as i64);
        println!(
            "timezone {} {} {}",
            timezone.name, timezone.abbreviation, timezone.offset
        );
        assert!(detected.is_tzdb_name);
        let athens = detected.resolve(&sources, Some("Europe/Athens"), 0);
        assert_eq!((athens.abbreviation.as_str(), athens.offset), ("EET", 7200));
    }
}
