// SPDX-License-Identifier: GPL-3.0-or-later

//! How a registry wants its clients to log in, and to whom credentials may be sent for that.
//!
//! A registry answers the first request with a challenge (RFC 9110, section 11). It asks for the login itself (`Basic`)
//! or for a token that a token service hands out (`Bearer`, in the distribution specification). The registry names that
//! service, so without a check it could send the credentials anywhere.

use crate::cause::Cause;
use crate::config::Registry;
use crate::http::{Http, Request, read_all, refusal};
use crate::names::{Host, Origin};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;
use ureq::http::header::{HeaderMap, WWW_AUTHENTICATE};
use ureq::http::{StatusCode, Uri};

const MAX_TOKEN_SIZE: u64 = 64 << 10;

/// Gets the value of an Authorization header that answers the challenge.
pub(crate) fn authorize(
    http: &Http,
    registry: &Registry,
    api: &Uri,
    headers: &HeaderMap,
) -> Result<String, Cause> {
    let values = headers.get_all(WWW_AUTHENTICATE).iter();
    let challenges: Vec<_> = values
        .filter_map(|v| v.to_str().ok())
        .flat_map(challenges)
        .collect();
    let find = |scheme: &str| {
        let mut all = challenges.iter();
        all.find(|c| c.scheme.eq_ignore_ascii_case(scheme))
    };
    let bearer = find("Bearer").filter(|c| c.parameter("realm").is_some());
    if let Some(challenge) = bearer {
        return token(http, registry, api, challenge).map(|token| format!("Bearer {token}"));
    }
    match (find("Basic"), &registry.login) {
        (Some(_), Some(login)) => Ok(login.basic()),
        (Some(_), None) => Err(Cause::Denied { credentials: false }),
        (None, _) => Err(Cause::Login),
    }
}

fn token(
    http: &Http,
    registry: &Registry,
    api: &Uri,
    challenge: &Challenge,
) -> Result<String, Cause> {
    let realm = challenge.parameter("realm").unwrap_or_default();
    let mut address = realm.to_owned();
    let mut add = |name: &str, value: &str| {
        address.push(if address.contains('?') { '&' } else { '?' });
        address += &format!("{name}={}", utf8_percent_encode(value, NON_ALPHANUMERIC));
    };
    if let Some(service) = challenge.parameter("service") {
        add("service", service);
    }
    add("scope", &scope(registry, challenge.parameter("scope")));
    let address: Uri = address.parse().map_err(|_| Cause::Protocol)?;
    let origin = Origin::of(&address).ok_or(Cause::Protocol)?;

    let login = registry.login.as_ref().map(|login| login.basic());
    if login.is_some() && !may_have_credentials(registry, api, &origin) {
        return Err(Cause::ForeignTokenService);
    }
    let request = Request {
        authorization: login.as_deref(),
        plain_http: registry.source.plain_http,
        ..Default::default()
    };
    let response = http.get(address, request)?;
    match response.status() {
        StatusCode::OK => read_token(&read_all(response, MAX_TOKEN_SIZE)?),
        _ => Err(refusal(&response, login.is_some())),
    }
}

fn may_have_credentials(registry: &Registry, api: &Uri, service: &Origin) -> bool {
    let named = match &registry.source.token_service {
        Some(host) => Some(host.clone()),
        None if registry.source.repository.host.is_docker_hub() => Some(Host::docker_hub_tokens()),
        None => None,
    };
    Origin::of(api).as_ref() == Some(service)
        || named.is_some_and(|host| Origin::https(&host).as_ref() == Some(service))
}

/// The registry may know the repository by another name than we do, for example behind a proxy that rewrites paths. But
/// it does not get to ask for more than reading one repository.
fn scope(registry: &Registry, asked: Option<&str>) -> String {
    let harmless = |scope: &&str| {
        scope
            .strip_prefix("repository:")
            .and_then(|rest| rest.strip_suffix(":pull"))
            .is_some_and(|name| !name.is_empty() && !name.contains([':', ' ', ',']))
    };
    match asked.filter(harmless) {
        Some(scope) => scope.to_owned(),
        None => format!("repository:{}:pull", registry.source.repository.path),
    }
}

fn read_token(data: &[u8]) -> Result<String, Cause> {
    #[derive(Deserialize)]
    struct Answer {
        token: Option<String>,
        /// The name in OAuth 2, which some services use instead.
        access_token: Option<String>,
    }
    let answer: Answer = serde_json::from_slice(data).map_err(|_| Cause::Protocol)?;
    let token = answer.token.filter(|t| !t.is_empty());
    token
        .or(answer.access_token)
        // It becomes part of a header.
        .filter(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or(Cause::Protocol)
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Challenge {
    scheme: String,
    parameters: Vec<(String, String)>,
}

impl Challenge {
    fn parameter(&self, name: &str) -> Option<&str> {
        let mut all = self.parameters.iter();
        all.find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, value)| &value[..])
    }
}

/// Splits a header into its challenges. Commas separate both challenges and their parameters, so a word starts a new
/// challenge unless a `=` follows. Reading ends at the first thing that is not in the grammar.
fn challenges(header: &str) -> Vec<Challenge> {
    let mut found: Vec<Challenge> = Vec::new();
    let mut rest = header;
    loop {
        rest = rest.trim_start_matches([' ', '\t', ',']);
        let word = token_length(rest);
        if word == 0 {
            return found;
        }
        let (name, after) = rest.split_at(word);
        match after.trim_start_matches([' ', '\t']).strip_prefix('=') {
            Some(value) => {
                let Some((value, after)) = value_of(value.trim_start_matches([' ', '\t'])) else {
                    return found;
                };
                let Some(challenge) = found.last_mut() else {
                    return found;
                };
                challenge.parameters.push((name.to_owned(), value));
                rest = after;
            }
            None => {
                found.push(Challenge {
                    scheme: name.to_owned(),
                    ..Default::default()
                });
                rest = after;
            }
        }
    }
}

/// A word or a quoted string, and what follows it.
fn value_of(text: &str) -> Option<(String, &str)> {
    let Some(quoted) = text.strip_prefix('"') else {
        let (value, rest) = text.split_at(token_length(text));
        return (!value.is_empty()).then(|| (value.to_owned(), rest));
    };
    let mut value = String::new();
    let mut chars = quoted.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => return Some((value, &quoted[at + 1..])),
            '\\' => value.push(chars.next()?.1),
            c => value.push(c),
        }
    }
    None
}

fn token_length(text: &str) -> usize {
    let is_part = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
    text.bytes().take_while(|b| is_part(*b)).count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Login, Source};
    use proptest::prelude::*;

    fn read(header: &str) -> Vec<(String, Vec<(String, String)>)> {
        let all = challenges(header).into_iter();
        all.map(|c| (c.scheme, c.parameters)).collect()
    }

    fn challenge(scheme: &str, parameters: &[(&str, &str)]) -> (String, Vec<(String, String)>) {
        let own = |(n, v): &(&str, &str)| (n.to_string(), v.to_string());
        (scheme.into(), parameters.iter().map(own).collect())
    }

    #[test]
    fn challenges_as_registries_send_them() {
        for (header, expected) in [
            (
                r#"Bearer realm="https://ghcr.io/token",service="ghcr.io",scope="repository:a/b:pull""#,
                vec![challenge(
                    "Bearer",
                    &[
                        ("realm", "https://ghcr.io/token"),
                        ("service", "ghcr.io"),
                        ("scope", "repository:a/b:pull"),
                    ],
                )],
            ),
            (
                r#"Basic realm="Artifactory Realm""#,
                vec![challenge("Basic", &[("realm", "Artifactory Realm")])],
            ),
            (
                r#"Negotiate, Basic realm=x , charset = "UTF-8", bearer Realm="a\"b\\, c""#,
                vec![
                    challenge("Negotiate", &[]),
                    challenge("Basic", &[("realm", "x"), ("charset", "UTF-8")]),
                    challenge("bearer", &[("Realm", r#"a"b\, c"#)]),
                ],
            ),
            (r#"Bearer realm="open"#, vec![challenge("Bearer", &[])]),
            (r#"realm="x", Basic"#, vec![]),
            ("", vec![]),
            ("é", vec![]),
        ] {
            assert_eq!(read(header), expected, "{header}");
        }
    }

    fn registry(host: &str, token_service: Option<&str>) -> Registry {
        Registry {
            source: Source {
                repository: format!("{host}/a/b").parse().unwrap(),
                plain_http: false,
                token_service: token_service.map(|t| t.parse().unwrap()),
            },
            login: Some(Login {
                username: "u".into(),
                password: "p".into(),
            }),
        }
    }

    #[test]
    fn who_may_have_credentials() {
        for (host, service, realm, expected) in [
            ("ghcr.io", None, "https://ghcr.io/token", true),
            ("ghcr.io", None, "https://GHCR.io:443/token", true),
            ("ghcr.io", None, "https://ghcr.io:444/token", false),
            ("ghcr.io", None, "http://ghcr.io/token", false),
            ("ghcr.io", None, "https://auth.docker.io/token", false),
            ("ghcr.io", None, "https://ghcr.io.evil.com/token", false),
            ("ghcr.io", None, "https://sub.ghcr.io/token", false),
            ("docker.io", None, "https://auth.docker.io/token", true),
            ("docker.io", None, "http://auth.docker.io/token", false),
            ("docker.io", None, "https://evil.com/token", false),
            ("reg:5000", Some("auth:5001"), "https://auth:5001/x", true),
            ("reg:5000", Some("auth:5001"), "https://auth/x", false),
            ("reg:5000", Some("auth:5001"), "http://auth:5001/x", false),
            ("reg:5000", Some("auth:5001"), "https://reg:5000/x", true),
        ] {
            let registry = registry(host, service);
            let api = format!("https://{}/v2/", registry.source.repository.host.api());
            let service = Origin::of(&realm.parse().unwrap()).unwrap();
            let allowed = may_have_credentials(&registry, &api.parse().unwrap(), &service);
            assert_eq!(allowed, expected, "{host} {realm}");
        }
    }

    #[test]
    fn a_token_is_only_for_reading() {
        let registry = registry("reg", None);
        for asked in [
            None,
            Some(""),
            Some("repository:a/b:pull,push"),
            Some("repository:a/b:*"),
            Some("repository:c:pull repository:d:pull"),
            Some("registry:catalog:*"),
            Some("repository::pull"),
        ] {
            assert_eq!(scope(&registry, asked), "repository:a/b:pull", "{asked:?}");
        }
        let other = "repository:remote/a/b:pull";
        assert_eq!(scope(&registry, Some(other)), other);
    }

    #[test]
    fn tokens() {
        for (answer, token) in [
            (r#"{"token": "a.b-c_d="}"#, Ok("a.b-c_d=")),
            (r#"{"access_token": "x", "expires_in": 300}"#, Ok("x")),
            (r#"{"token": "", "access_token": "x"}"#, Ok("x")),
            (r#"{"token": "a\r\nX: y"}"#, Err(Cause::Protocol)),
            (r#"{"token": "a b"}"#, Err(Cause::Protocol)),
            (r#"{"token": ""}"#, Err(Cause::Protocol)),
            (r#"{}"#, Err(Cause::Protocol)),
            ("<html>", Err(Cause::Protocol)),
        ] {
            assert_eq!(
                read_token(answer.as_bytes()),
                token.map(str::to_owned),
                "{answer}"
            );
        }
    }

    proptest! {
        #[test]
        fn any_header_can_be_read(text in "\\PC{0,80}|[a-c=\", \\\\\\t]{0,80}") {
            for challenge in challenges(&text) {
                prop_assert!(!challenge.scheme.is_empty());
            }
        }

        #[test]
        fn quoted_values_survive(value in "[ -~]{0,40}", other in "[ -~]{0,40}") {
            let quote = |v: &str| v.replace('\\', "\\\\").replace('"', "\\\"");
            let header = format!("Bearer realm=\"{}\",x=\"{}\", Basic a=b", quote(&value), quote(&other));
            prop_assert_eq!(read(&header), vec![
                challenge("Bearer", &[("realm", &value), ("x", &other)]),
                challenge("Basic", &[("a", "b")]),
            ]);
        }

        #[test]
        fn any_token_answer_can_be_read(data in proptest::collection::vec(any::<u8>(), 0..80)) {
            if let Ok(token) = read_token(&data) {
                prop_assert!(ureq::http::HeaderValue::from_str(&token).is_ok());
            }
        }
    }
}
