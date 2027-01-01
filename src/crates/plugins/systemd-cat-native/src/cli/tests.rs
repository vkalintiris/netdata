// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

fn parse_all(arguments: &[&str], netdata: Option<&str>) -> Result<Command, String> {
    parse(
        arguments.iter().map(OsString::from),
        netdata.map(OsString::from),
    )
}

fn target(arguments: &[&str], netdata: Option<&str>) -> Target {
    match parse_all(arguments, netdata) {
        Ok(Command::Run(options)) => options.target,
        other => panic!("{arguments:?}: {other:?}"),
    }
}

#[test]
fn the_journal_of_the_command_line_wins_over_that_of_netdata() {
    let cases: [(&[&str], Option<&str>, &str); 5] = [
        (&[], None, "/run/systemd/journal/socket"),
        (&[], Some("/x/socket"), "/x/socket"),
        (&["--namespace="], Some(""), "/run/systemd/journal/socket"),
        (
            &["--namespace=web"],
            Some("/x/socket"),
            "/run/systemd/journal.web/socket",
        ),
        (&["--namespace=web", "--socket=/y"], Some("/x/socket"), "/y"),
    ];
    for (arguments, netdata, path) in cases {
        assert_eq!(target(arguments, netdata), Target::Journal(path.into()));
    }
}

#[test]
fn a_url_is_not_disturbed_by_the_environment_of_netdata() {
    let target = target(&["--url=http://h:1", "--namespace=web"], Some("/x/socket"));
    let Target::Remote(remote) = target else {
        panic!("{target:?}");
    };
    assert_eq!(remote.namespace.as_deref(), Some(OsStr::new("web")));
    let trust = system::file_path(OsStr::new(DEFAULT_TRUST));
    assert_eq!(remote.trust, Trust::File(trust));
    assert!(!remote.key.required && !remote.cert.required);
}

#[test]
fn refused_command_lines() {
    for arguments in [
        &["--url=http://h", "--log-as-netdata"][..],
        &["--url=http://h", "--socket=/s"],
        &["-N", "--namespace=web"],
        &["--url="],
        &["--newline"],
        &["extra"],
    ] {
        assert!(parse_all(arguments, None).is_err(), "{arguments:?}");
    }
}

#[test]
fn netdata_mode_and_help() {
    assert_eq!(target(&["-N"], Some("/x")), Target::Netdata);
    assert_eq!(parse_all(&["-v", "--help"], None), Ok(Command::Help));
    assert!(help().contains("--trust=FILENAME|all"));
}

#[test]
fn the_help_names_the_version_of_the_build() {
    let version =
        option_env!("NETDATA_BUILD_VERSION").unwrap_or(concat!("v", env!("CARGO_PKG_VERSION")));
    assert!(help().contains(&format!("systemd-cat-native {version}\n")));
}
