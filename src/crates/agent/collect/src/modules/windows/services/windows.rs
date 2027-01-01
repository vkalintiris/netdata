// SPDX-License-Identifier: GPL-3.0-or-later
//! The manager of the services of Windows.

use nd_sys::windows::{ServiceState, services};

use super::{Services, State};
use crate::modules::windows::{Collector, Env, ModuleDef, windows_module};
use crate::{Failure, Module};

pub(super) const MODULE: ModuleDef = ModuleDef {
    // the charts of C say it without the last letter
    module: "PerflibService",
    // the list is long and changes seldom
    thread: "P[services]",
    ..windows_module::<ServiceManager>("PerflibServices")
};

struct ServiceManager;

impl Collector for ServiceManager {
    const EVERY: u32 = 30;

    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        let list = || {
            let services = services()?.into_iter().map(|service| {
                let state = match service.state {
                    ServiceState::Stopped => State::Stopped,
                    ServiceState::StartPending => State::StartPending,
                    ServiceState::StopPending => State::StopPending,
                    ServiceState::Running => State::Running,
                    ServiceState::ContinuePending => State::ContinuePending,
                    ServiceState::PausePending => State::PausePending,
                    ServiceState::Paused => State::Paused,
                    ServiceState::Unknown => State::Unknown,
                };
                (service.name, state)
            });
            Ok(services.collect())
        };
        Ok(Box::new(Services::new(env, list)))
    }
}
