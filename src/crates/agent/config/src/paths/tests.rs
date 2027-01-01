// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::PathBuf;

use super::*;

const ROOT: &str = r"C:\Program Files\Netdata";

fn check(translate: fn(&str, &str) -> String, cases: &[(&str, &str)]) {
    for &(written, expected) in cases {
        let path = translate(written, ROOT);
        assert_eq!(path, expected, "{written:?}");
        assert_eq!(translate(&path, ROOT), expected, "again {written:?}");
    }
}

#[test]
fn single_paths() {
    check(
        to_windows,
        &[
            ("/c/x", r"C:\x"),
            ("/d/data", r"D:\data"),
            ("/D/data/", r"D:\data"),
            ("/c", r"C:\"),
            ("/c/", r"C:\"),
            ("/", ROOT),
            ("/etc/netdata", r"C:\Program Files\Netdata\etc\netdata"),
            ("///etc/netdata", r"C:\Program Files\Netdata\etc\netdata"),
            ("/etc//netdata/", r"C:\Program Files\Netdata\etc\netdata"),
            ("/usr/bin", r"C:\Program Files\Netdata\usr\bin"),
            ("/bin", r"C:\Program Files\Netdata\usr\bin"),
            ("/bin/sh", r"C:\Program Files\Netdata\usr\bin\sh"),
            ("/binary", r"C:\Program Files\Netdata\binary"),
            // not a prefix of drives on MSYS
            ("/cygdrive/c/x", r"C:\Program Files\Netdata\cygdrive\c\x"),
            (r"C:\x", r"C:\x"),
            ("C:/x", r"C:\x"),
            ("c:/x/", r"C:\x"),
            (r"C:\", r"C:\"),
            ("C:", r"C:\"),
            ("c:x", r"C:\x"),
            (r"\\server\share", r"\\server\share"),
            ("//server/share/", r"\\server\share"),
            (r"\\?\C:\long", r"\\?\C:\long"),
            ("/dev/null", r"\\.\NUL"),
            ("/d/a:b?/c", "D:\\a\u{f03a}b\u{f03f}\\c"),
            (r"\on\this\drive", r"\on\this\drive"),
            (r"\", r"\"),
            ("relative/dir", r"relative\dir"),
            ("netdata.conf", "netdata.conf"),
            ("", ""),
        ],
    );
    assert_eq!(to_windows("/etc", r"D:\"), r"D:\etc");
    assert_eq!(to_windows("/", r"D:\"), r"D:\");
}

#[test]
fn lists() {
    check(
        list,
        &[
            (
                "/usr/bin:/d/tools",
                r"C:\Program Files\Netdata\usr\bin;D:\tools",
            ),
            (r"C:\a;D:/b", r"C:\a;D:\b"),
            (r"C:\a:D:\b", r"C:\a;D:\b"),
            (
                r"/c/a:c:/b; /bin ;;",
                r"C:\a;C:\b;C:\Program Files\Netdata\usr\bin",
            ),
            (r"C:\only", r"C:\only"),
            ("", ""),
        ],
    );
}

#[test]
fn quoted_lists() {
    check(
        quoted_list,
        &[
            (
                r#""/usr/libexec/netdata/plugins.d"  "/etc/netdata/custom-plugins.d""#,
                r#""C:\Program Files\Netdata\usr\libexec\netdata\plugins.d" "C:\Program Files\Netdata\etc\netdata\custom-plugins.d""#,
            ),
            // a final backslash does not take the quote with it
            (r#""C:\plugins\" "D:\more""#, r#""C:\plugins" "D:\more""#),
            (r#""D:\" /c/x,'/d/y z'"#, r#""D:\" "C:\x" "D:\y z""#),
            ("  ", "  "),
        ],
    );
}

#[test]
fn log_outputs() {
    check(
        log_output,
        &[
            (
                "/var/log/netdata/access.log",
                r"C:\Program Files\Netdata\var\log\netdata\access.log",
            ),
            ("json@/d/logs/a.log", r"json@D:\logs\a.log"),
            (
                "logfmt,level=info@C:/logs/a.log",
                r"logfmt,level=info@C:\logs\a.log",
            ),
            ("etw", "etw"),
            ("wel", "wel"),
            ("json@etw", "json@etw"),
            ("protection=off@stderr", "protection=off@stderr"),
            ("off", "off"),
            ("/dev/null", "/dev/null"),
            ("level=error@", "level=error@"),
            ("", ""),
        ],
    );
}

#[test]
fn the_install_directory_comes_from_the_program() {
    for (program, root) in [
        (r"C:\Program Files\Netdata\usr\bin\netdata.exe", ROOT),
        (r"D:\Usr\Bin\netdata.exe", r"D:\"),
        (r"D:\build\debug\netdata.exe", r"D:\build\debug"),
    ] {
        assert_eq!(install_prefix(program).as_deref(), Some(root));
    }
    assert_eq!(install_prefix("netdata.exe"), None);
}

#[test]
fn the_directories_of_the_build_are_those_of_c() {
    let unix = |path: &str| PathBuf::from(path);
    let build = crate::BuildPaths {
        config: unix("/etc/netdata"),
        stock_config: unix("/usr/lib/netdata/conf.d"),
        stock_data: unix("/usr/share/netdata"),
        log: unix("/var/log/netdata"),
        web: unix("/usr/share/netdata/web"),
        cache: unix("/var/cache/netdata"),
        varlib: unix("/var/lib/netdata"),
        plugins: unix("/usr/libexec/netdata/plugins.d"),
    };
    let paths = build_paths(&build, ROOT);
    let tree = |below: &str| PathBuf::from(format!(r"{ROOT}\{below}"));
    assert_eq!(paths.config, tree(r"etc\netdata"));
    assert_eq!(paths.stock_config, tree(r"usr\lib\netdata\conf.d"));
    assert_eq!(paths.stock_data, tree(r"usr\share\netdata"));
    assert_eq!(paths.log, tree(r"var\log\netdata"));
    assert_eq!(paths.web, tree(r"usr\share\netdata\web"));
    assert_eq!(paths.cache, tree(r"var\cache\netdata"));
    assert_eq!(paths.varlib, tree(r"var\lib\netdata"));
    assert_eq!(paths.plugins, tree(r"usr\libexec\netdata\plugins.d"));
}
