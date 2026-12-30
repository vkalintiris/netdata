// SPDX-License-Identifier: GPL-3.0-or-later
//! Posts the report of how the last run ended. What it holds and when it is sent decides `nd-status-file`.
//!
//! `[global] crash reports` turns it off (`off`), or limits it to crashes (`crashes`). Its default is off when telemetry
//! is: with the file `.opt-out-from-anonymous-statistics` in the user configuration directory, or with
//! `DISABLE_TELEMETRY` in the environment.

use nix::sys::wait::{WaitStatus, waitpid};
use nix::unistd::ForkResult;

use crate::sys;

/// Names another receiver than the one of Netdata, for a test or a fleet that collects its own reports.
pub const URL_VARIABLE: &str = "NETDATA_CRASH_REPORTS_URL";

pub fn url(variable: Option<String>) -> String {
    variable
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| nd_status_file::POST_URL.to_owned())
}

/// The variables of the systems that build and test software. Their first runs are not worth a report.
const CI_VARIABLES: [&str; 26] = [
    "CI",
    "CONTINUOUS_INTEGRATION",
    "BUILD_NUMBER",
    "RUN_ID",
    "TRAVIS",
    "GITHUB_ACTIONS",
    "GITHUB_TOKEN",
    "GITLAB_CI",
    "CIRCLECI",
    "APPVEYOR",
    "BITBUCKET_BUILD_NUMBER",
    "SYSTEM_TEAMFOUNDATIONCOLLECTIONURI",
    "TF_BUILD",
    "BAMBOO_BUILDKEY",
    "GO_PIPELINE_NAME",
    "HUDSON_URL",
    "TEAMCITY_VERSION",
    "CI_NAME",
    "CI_WORKER",
    "CI_SERVER",
    "HEROKU_TEST_RUN_ID",
    "BUILDKITE",
    "DRONE",
    "SEMAPHORE",
    "NETLIFY",
    "NOW_BUILDER",
];

pub fn under_ci(is_set: impl Fn(&str) -> bool) -> bool {
    CI_VARIABLES.into_iter().any(is_set)
}

/// Sends a report, and waits for that: a start that fails every time would never get to it later.
///
/// A child process does it. It needs threads, for the network and for the names of hosts, and the daemon must have
/// none until it went to the background.
pub fn send(url: &str, body: &[u8]) -> bool {
    match sys::fork() {
        Some(Ok(ForkResult::Child)) => sys::exit_now(i32::from(!post(url, body.to_vec()))),
        Some(Ok(ForkResult::Parent { child })) => {
            matches!(waitpid(child, None), Ok(WaitStatus::Exited(_, 0)))
        }
        Some(Err(e)) => {
            tracing::warn!("Cannot start the process that posts the last status: {e}");
            false
        }
        None => false,
    }
}

fn post(url: &str, body: Vec<u8>) -> bool {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return false;
    };
    let request = async {
        let mut client = reqwest::Client::builder();
        // as every other TLS client: a static build trusts the directory of its OpenSSL too (decision 27)
        let certificates = nd_cloud::system_certificates();
        if !certificates.is_empty() {
            client = client.tls_certs_only(certificates);
        }
        let response = client
            .build()?
            .post(url)
            .header("Content-Type", "application/json")
            .body(body)
            .send()
            .await?;
        // C counts any answer as delivered; the body is of no use
        Ok::<_, reqwest::Error>(response.status())
    };
    let sent = runtime.block_on(async {
        // not the timeout of the client, which does not count the resolver of the system
        tokio::time::timeout(nd_status_file::POST_TIMEOUT, request).await
    });
    match sent {
        Ok(Ok(_)) => true,
        Ok(Err(e)) => {
            tracing::info!("Cannot post the last status: {e}");
            false
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_receiver_can_be_replaced() {
        assert_eq!(url(None), nd_status_file::POST_URL);
        assert_eq!(url(Some(String::new())), nd_status_file::POST_URL);
        assert_eq!(
            url(Some("http://127.0.0.1:1/".into())),
            "http://127.0.0.1:1/"
        );
    }

    #[test]
    fn a_ci_system_is_recognized() {
        assert!(!under_ci(|_| false));
        assert!(under_ci(|name| name == "BUILDKITE"));
    }
}
