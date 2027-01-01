// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

fn command() -> Command<'static> {
    Command {
        script: b"/usr/libexec/alarm-notify.sh",
        recipient: b"sysadmin",
        registry_hostname: b"parent",
        entry: 1,
        alert: 2,
        event: 3,
        when: 1_700_000_000,
        name: b"cpu",
        chart: b"system.cpu",
        status: b"WARNING",
        old_status: b"CLEAR",
        value: 80.5,
        old_value: 1.4,
        source: b"line=7,file=/etc/netdata/health.d/cpu.conf",
        duration: 4,
        raised_for: 5,
        units: b"%",
        info: b"how busy",
        value_text: b"80.5%",
        old_value_text: b"1.4%",
        expression: b"$this > 80",
        details: b"[ $this = 80.5 ]",
        warning_count: 6,
        critical_count: 7,
        warnings: b"a=1",
        criticals: b"b=2",
        class: b"Utilization",
        edit: b"sudo edit",
        machine_guid: b"guid",
        transition: b"transition",
        summary: b"CPU",
        context: b"system.cpu",
        component: b"CPU",
        kind: b"System",
    }
}

fn line(command: &Command) -> String {
    String::from_utf8(command.line().expect("short texts")).expect("UTF-8")
}

/// How the shell gets one text.
fn quoted(units: &[u8]) -> Option<Vec<u8>> {
    let line = Command { units, ..command() }.line()?;
    let start = position(&line, b" '5' ")? + b" '5' ".len();
    let end = position(&line, b" 'how busy'")?;
    Some(line[start..end].to_vec())
}

#[test]
fn the_arguments_and_their_order() {
    let expected = "exec '/usr/libexec/alarm-notify.sh' 'sysadmin' 'parent' '1' '2' '3' '1700000000' 'cpu' 'system.cpu' 'WARNING' \
        'CLEAR' '80' '1' 'line=7,file=/etc/netdata/health.d/cpu.conf' '4' '5' '%' 'how busy' '80.5%' '1.4%' '$this' '[ ]' '6' '7' \
        'a=1' 'b=2' 'Utilization' 'sudo edit' 'guid' 'transition' 'CPU' 'system.cpu' 'CPU' 'System' >/dev/null";
    let expected = expected
        .replace("'$this'", "'_this > 80'")
        .replace("'[ ]'", "'[ _this = 80.5 ]'");
    assert_eq!(line(&command()), expected);
    assert_eq!(
        script_of(expected.as_bytes()),
        "'/usr/libexec/alarm-notify.sh'"
    );
}

#[test]
fn a_text_cannot_leave_its_quotes() {
    let cases: [(&[u8], &[u8]); 7] = [
        (b"it's `id` $(id)", br"'it'\''s '\''id'\'' _(id)'"),
        (b"a\nb\tc\x7f", b"'a_b_c_'"),
        (b"--help", b"'help'"),
        (b"a-b", b"'a-b'"),
        (b"---", b"''"),
        (br#""\"#, br#"'"\'"#),
        (b"\xff\xc3\xa9", b"'\xff\xc3\xa9'"),
    ];
    for (text, expected) in cases {
        assert_eq!(quoted(text).as_deref(), Some(expected));
    }
}

#[test]
fn a_text_that_is_too_long_makes_no_command() {
    assert!(quoted(&vec![b'a'; ARGUMENT_SIZE - 1]).is_some());
    assert!(quoted(&vec![b'a'; ARGUMENT_SIZE]).is_none());
    // a quote takes four bytes
    let mut text = vec![b'a'; ARGUMENT_SIZE - 5];
    text.push(b'\'');
    assert!(quoted(&text).is_some());
    text.push(b'a');
    assert!(quoted(&text).is_none());
}

#[test]
fn a_text_that_only_explains_is_cut() {
    let long = "é".repeat(ARGUMENT_SIZE).into_bytes();
    let command = Command {
        info: &long,
        summary: &long,
        expression: &long,
        details: &long,
        ..command()
    };
    let line = String::from_utf8(command.line().expect("a command")).expect("whole letters");
    let cut = format!("'{}'", "é".repeat((ARGUMENT_SIZE - 1) / 2));
    assert_eq!(line.matches(&cut).count(), 4);
}

#[test]
fn a_negative_value_keeps_its_sign() {
    let cases = [
        ("-10 units", "-10 units"),
        ("-inf", "-inf"),
        ("--help", "help"),
        ("-", ""),
        ("-help", "help"),
    ];
    for (text, expected) in cases {
        let line = line(&Command {
            value_text: text.as_bytes(),
            old_value_text: text.as_bytes(),
            ..command()
        });
        let expected = format!("'how busy' '{expected}' '{expected}' ");
        assert!(line.contains(&expected), "{line}");
    }
}

#[test]
fn numbers_are_as_c_prints_them() {
    let cases = [
        (0.5, "0"),
        (1.5, "2"),
        (-0.4, "-0"),
        (f64::NAN, "nan"),
        (-f64::NAN, "-nan"),
        (f64::NEG_INFINITY, "-inf"),
        (1e21, "1000000000000000000000"),
    ];
    for (value, expected) in cases {
        let line = line(&Command { value, ..command() });
        assert!(
            line.contains(&format!("'CLEAR' '{expected}' '1' ")),
            "{line}"
        );
    }
}

#[test]
fn the_command_to_edit_an_alert() {
    let edit = |source: &str| {
        String::from_utf8(edit_command(
            source.as_bytes(),
            b"sudo /etc/netdata/edit-config",
            b"parent",
        ))
        .expect("UTF-8")
    };
    let of = |file: &str, line: &str| format!("sudo /etc/netdata/edit-config {file}={line}=parent");
    assert_eq!(
        edit("line=7,file=/etc/netdata/health.d/cpu.conf"),
        of("health.d/cpu.conf", "7")
    );
    assert_eq!(
        edit("7@/etc/netdata/health.d/cpu.conf"),
        of("health.d/cpu.conf", "7")
    );
    assert_eq!(
        edit("line=7,file=/etc/netdata/alerts.d/web/cpu.yaml"),
        of("alerts.d/web/cpu.yaml", "7")
    );
    assert_eq!(
        edit("line=7,file=/etc/netdata/health.d/below/cpu.conf"),
        of("health.d/below/cpu.conf", "7")
    );
    assert_eq!(
        edit("line=7,file=/etc/netdata/health.d/me@home.conf"),
        of("health.d/me@home.conf", "7")
    );
    assert_eq!(
        edit("line=7,file=/elsewhere/cpu.conf"),
        of("health.d/cpu.conf", "7")
    );
    assert_eq!(edit("type=internal,user=me"), "");
    assert_eq!(edit(""), "");
}

#[test]
fn a_long_command_to_edit_is_cut() {
    let source = format!("line=7,file=/{}", "a".repeat(5000));
    assert_eq!(
        edit_command(source.as_bytes(), b"sudo /etc/edit-config", b"parent").len(),
        EDIT_SIZE - 1
    );
}

#[test]
fn a_text_is_cut_so_that_it_fits() {
    assert_eq!(fitted(br#"a "b" \c 'd' `e`"#), b"a 'b' /c 'd' `e`");
    assert_eq!(fitted(b"ends\0here"), b"ends");
    for text in ["a", "'", "\"", "`", "é", "a€", "'é"] {
        for more in 0..8 {
            let long = "x".repeat(more) + &text.repeat(ARGUMENT_SIZE);
            let shown = long.replace('"', "'");
            let cut = fitted(long.as_bytes());
            let cut = std::str::from_utf8(&cut).expect("whole letters");
            assert!(shown.starts_with(cut));
            let command = Command {
                units: cut.as_bytes(),
                ..command()
            };
            assert!(command.line().is_some(), "{text} {more}");
            // one letter more would not fit
            let next = shown[cut.len()..].chars().next().expect("a letter");
            let more = format!("{cut}{next}");
            let command = Command {
                units: more.as_bytes(),
                ..command
            };
            assert!(command.line().is_none(), "{text} {more}");
        }
    }
}

#[test]
fn an_alert_of_a_file_of_windows_can_be_edited() {
    let source = b"line=7,file=C:/Program Files/Netdata/etc/netdata/health.d/sub/cpu.conf";
    let command = edit_command(source, b"sudo /etc/netdata/edit-config", b"parent");
    assert_eq!(
        String::from_utf8_lossy(&command),
        "sudo /etc/netdata/edit-config health.d/sub/cpu.conf=7=parent"
    );
}
