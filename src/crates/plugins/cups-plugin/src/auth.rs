// SPDX-License-Identifier: GPL-3.0-or-later

//! Answers to `401 Unauthorized` that need no password. The default policy of CUPS asks for
//! none; where an administrator does, a CUPS client on the same host proves who it is, only over
//! the socket, as libcups since 2.4.21:
//!
//! - `PeerCred`: the server sees the user id of the other end.
//! - `Local`: the server writes a token to a file that only some users can read.
//!
//! A server that wants a password gets none: a plugin has nobody to ask.

use std::path::Path;

/// The value of the `Authorization` header, if `challenges` (the `WWW-Authenticate` headers)
/// offer a way that needs no password. For a connection over the domain socket only.
pub fn answer<'a>(
    challenges: impl Iterator<Item = &'a str>,
    user_matches_process: bool,
    user: &str,
    state_dir: &Path,
    read: impl Fn(&Path) -> Option<String>,
) -> Option<String> {
    let offered: Vec<&str> = challenges
        .flat_map(|c| c.split(','))
        .map(str::trim)
        .collect();
    let offers = |scheme: &str| {
        offered
            .iter()
            .find(|part| part.split_whitespace().next() == Some(scheme))
    };

    if user_matches_process && offers("PeerCred").is_some() {
        return Some(format!("PeerCred {user}"));
    }
    let local = offers("Local")?;
    let certificate = |name: String| {
        let text = read(&state_dir.join("certs").join(name))?;
        let token = text.lines().next()?.trim();
        (!token.is_empty()).then(|| format!("Local {token}"))
    };
    certificate(std::process::id().to_string()).or_else(|| {
        // "0" is the token of the administrators, offered only with `trc`
        local
            .contains("trc=")
            .then(|| certificate("0".to_string()))
            .flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(challenge: &str, user_matches_process: bool) -> Option<String> {
        answer(
            std::iter::once(challenge),
            user_matches_process,
            "netdata",
            Path::new("/run/cups"),
            |path| (path == Path::new("/run/cups/certs/0")).then(|| "abc\n".to_string()),
        )
    }

    #[test]
    fn prefers_peer_credentials() {
        let challenge = r#"Basic realm="CUPS", PeerCred, Local trc="y""#;
        assert_eq!(ask(challenge, true), Some("PeerCred netdata".to_string()));
        // another user name: the token of the administrators, where the file can be read
        assert_eq!(ask(challenge, false), Some("Local abc".to_string()));
        assert_eq!(ask(r#"Basic realm="CUPS", Local"#, false), None);
        assert_eq!(ask(r#"Basic realm="CUPS""#, true), None);
    }
}
