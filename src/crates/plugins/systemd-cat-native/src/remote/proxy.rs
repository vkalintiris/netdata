// SPDX-License-Identifier: GPL-3.0-or-later
//! The proxy that the environment asks for, as `curl` and most programs read it.

/// The proxy for `host` reached with `scheme`, from the variables that `env` looks up.
pub(super) fn of(scheme: &str, host: &str, env: impl Fn(&str) -> Option<String>) -> Option<String> {
    let first = |names: &[&str]| {
        names
            .iter()
            .find_map(|name| env(name).filter(|v| !v.is_empty()))
    };
    let excluded = first(&["no_proxy", "NO_PROXY"]).is_some_and(|list| {
        list.split(',').map(str::trim).any(|entry| {
            let domain = entry.trim_start_matches('.');
            entry == "*"
                || host.eq_ignore_ascii_case(domain)
                || (!domain.is_empty()
                    && host
                        .to_ascii_lowercase()
                        .ends_with(&format!(".{}", domain.to_ascii_lowercase())))
        })
    });
    if excluded {
        return None;
    }
    // no upper case HTTP_PROXY: a web server sets it from a request header
    match scheme {
        "https" => first(&["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"]),
        _ => first(&["http_proxy", "all_proxy", "ALL_PROXY"]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_scheme_has_its_variable_and_no_proxy_excludes_domains() {
        let env = |name: &str| {
            let value = match name {
                "http_proxy" => "p1",
                "HTTPS_PROXY" => "p2",
                "NO_PROXY" => "localhost, .example.com",
                _ => return None,
            };
            Some(value.to_owned())
        };
        assert_eq!(of("http", "h", env).as_deref(), Some("p1"));
        assert_eq!(of("https", "h", env).as_deref(), Some("p2"));
        assert_eq!(of("http", "localhost", env), None);
        assert_eq!(of("https", "a.Example.com", env), None);
        assert_eq!(of("https", "badexample.com", env).as_deref(), Some("p2"));
        assert_eq!(of("http", "h", |_| None), None);
    }
}
