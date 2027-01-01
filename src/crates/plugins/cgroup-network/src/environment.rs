// SPDX-License-Identifier: GPL-3.0-or-later
//! What is taken from the environment of the caller. Nothing else of it stays: libraries read variables on their own,
//! and the one that formats times opens whatever file `TZ` names.

use std::{ffi::OsString, io};

use crate::logging::Choice;

pub struct Environment {
    /// `NETDATA_HOST_PREFIX`, not yet examined.
    pub host_prefix: OsString,
    pub logging: Choice,
    /// `NETDATA_INVOCATION_ID`
    pub invocation_id: Option<String>,
    pub on_kubernetes: bool,
    /// The program has rights that its caller may not have.
    pub privileged: bool,
}

impl Environment {
    /// Reads what is needed and empties the environment. To be called first, while there is one thread.
    pub fn take() -> io::Result<Self> {
        let mut environment = Self::from_variables(&|name| std::env::var_os(name));
        environment.privileged = nd_sys::unix::has_rights_of_its_file();
        nd_sys::unix::clear_environment()?;
        Ok(environment)
    }

    pub fn from_variables(variable: &dyn Fn(&str) -> Option<OsString>) -> Self {
        let text = |name: &str| variable(name).and_then(|value| value.into_string().ok());
        Self {
            host_prefix: variable("NETDATA_HOST_PREFIX").unwrap_or_default(),
            logging: Choice::new(
                text("NETDATA_LOG_METHOD").as_deref(),
                text("NETDATA_LOG_FORMAT").as_deref(),
                text("NETDATA_LOG_LEVEL").as_deref(),
            ),
            invocation_id: text("NETDATA_INVOCATION_ID"),
            on_kubernetes: variable("KUBERNETES_SERVICE_HOST").is_some()
                && variable("KUBERNETES_SERVICE_PORT").is_some(),
            privileged: false,
        }
    }
}
