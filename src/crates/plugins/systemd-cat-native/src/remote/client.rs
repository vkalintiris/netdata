// SPDX-License-Identifier: GPL-3.0-or-later
//! The HTTP client of the upload, as `systemd-journal-upload` does it: `POST <url>/upload`.

use std::sync::Arc;
use std::time::Duration;

use ureq::Agent;
use ureq::http::Uri;
use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::{ConnectProxyConnector, Connector as _, TcpConnector};

use super::{connector, proxy, tls};
use crate::cli::Remote;

/// How long a server may take nothing and say nothing before an upload is given up.
const SILENCE: Duration = Duration::from_secs(60);

pub(super) struct Client {
    agent: Agent,
    url: String,
}

impl Client {
    pub(super) fn new(remote: &Remote) -> Result<Self, String> {
        Self::with_silence(remote, SILENCE)
    }

    fn with_silence(remote: &Remote, silence: Duration) -> Result<Self, String> {
        let base = remote.url.trim_end_matches('/');
        // a bare host:port is plain HTTP
        let url = if base.contains("://") {
            format!("{base}/upload")
        } else {
            format!("http://{base}/upload")
        };
        let uri: Uri = url
            .parse()
            .map_err(|e| format!("Invalid URL '{}': {e}", remote.url))?;
        let (Some(scheme @ ("http" | "https")), Some(host)) = (uri.scheme_str(), uri.host()) else {
            return Err(format!("Invalid URL '{}'", remote.url));
        };

        let proxy = proxy::of(scheme, host, |name| std::env::var(name).ok())
            .map(|proxy| {
                // ureq would connect directly, past a proxy that may be required
                if proxy.starts_with("socks") {
                    return Err("SOCKS proxies are not supported".to_owned());
                }
                ureq::Proxy::new(&proxy).map_err(|e| format!("Invalid proxy: {e}"))
            })
            .transpose()?;

        let config = Agent::config_builder()
            .proxy(proxy)
            .user_agent("systemd-cat-native")
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(60)))
            .build();
        // the files of TLS are read now, so that a bad one is told before any input is taken
        let tls = (scheme == "https")
            .then(|| tls::config(remote))
            .transpose()?;
        let connector =
            ().chain(ConnectProxyConnector::default())
                .chain(TcpConnector::default())
                .chain(connector::Tls::new(tls.map(Arc::new)))
                .chain(connector::Watch(silence));
        Ok(Self {
            agent: Agent::with_parts(config, connector, DefaultResolver::default()),
            url,
        })
    }

    /// Sends entries of the export format. The connection is kept for the next ones.
    pub(super) fn upload(&self, entries: &[u8]) -> Result<(), String> {
        let post = || {
            self.agent
                .post(&self.url)
                .header("Content-Type", "application/vnd.fdo.journal")
                .send(entries)
        };
        let mut result = post();
        // a server closes an idle connection when it likes, also just as it is used again. It may have read the
        // entries already: having them twice is better than not at all
        if matches!(&result, Err(ureq::Error::Other(e)) if e.is::<connector::Stale>()) {
            result = post();
        }
        let mut response = result.map_err(|e| e.to_string())?;
        // the body is read so that the connection can be used again
        let body = response.body_mut().read_to_string().unwrap_or_default();
        if !response.status().is_success() {
            return Err(format!(
                "it replied with HTTP code {}: {}",
                response.status().as_u16(),
                body.trim()
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
