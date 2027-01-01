// SPDX-License-Identifier: GPL-3.0-or-later
//! The quotas through WMI, and the service that knows them.

use std::{io, sync::Arc};

use nd_sys::windows::{ServiceState, services};
use serde::Deserialize;
use wmi::WMIConnection;

use super::{Fsrm, Quota, Source};
use crate::modules::windows::{Collector, Env, ModuleDef, windows_module};
use crate::{Failure, Module};

pub(super) const MODULE: ModuleDef = ModuleDef {
    // off, as in C
    enabled: false,
    // it may wait for WMI
    thread: "P[fsrm]",
    ..windows_module::<WindowsFsrm>("GetFSRMQuota")
};

struct WindowsFsrm;

impl Collector for WindowsFsrm {
    const EVERY: u32 = 10;

    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        let host = env.setup.update_every;
        // as the module is paced, for the age of the rows of the Function
        let every = env
            .options()
            .interval("update every", Self::EVERY.max(host), host);
        Ok(Box::new(Fsrm::new(env, Arc::new(Wmi), every)))
    }
}

struct Wmi;

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Instance {
    path: Option<String>,
    template: Option<String>,
    description: Option<String>,
    usage: Option<u64>,
    size: Option<u64>,
    peak_usage: Option<u64>,
    disabled: Option<bool>,
    soft_limit: Option<bool>,
    matches_template: Option<bool>,
}

impl Source for Wmi {
    fn quotas(&self) -> io::Result<Vec<Quota>> {
        // one connection for each sample: it belongs to its thread, and this is every ten seconds
        let connection = WMIConnection::with_namespace_path(r"ROOT\Microsoft\Windows\FSRM")
            .map_err(|error| {
                io::Error::other(format!(
                    "cannot connect to the WMI provider of FSRM (is the role installed?): {error}"
                ))
            })?;
        let instances: Vec<Instance> = connection
            .raw_query(
                "SELECT Path, Template, Description, Usage, Size, PeakUsage, Disabled, SoftLimit, \
                 MatchesTemplate FROM MSFT_FSRMQuota",
            )
            .map_err(|error| {
                io::Error::other(format!("the query of the quotas failed: {error}"))
            })?;

        // with its service stopped the provider answers with an empty list and no error
        let runs = services()?
            .iter()
            .any(|s| s.name.eq_ignore_ascii_case("SrmSvc") && s.state == ServiceState::Running);
        if !runs {
            return Err(io::Error::other("the FSRM service (SrmSvc) is not running"));
        }

        let quota = |instance: Instance| {
            // the path is what a quota is: without it the list is not complete
            let path = instance.path.filter(|path| !path.is_empty());
            let path = path.ok_or_else(|| io::Error::other("a quota has no path"))?;
            Ok(Quota {
                path,
                template: instance.template.unwrap_or_default(),
                description: instance.description.unwrap_or_default(),
                usage: instance.usage,
                size: instance.size,
                peak: instance.peak_usage,
                disabled: instance.disabled,
                soft_limit: instance.soft_limit,
                matches_template: instance.matches_template,
            })
        };
        instances.into_iter().map(quota).collect()
    }
}
