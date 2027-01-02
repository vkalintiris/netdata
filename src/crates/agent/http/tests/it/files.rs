// SPDX-License-Identifier: GPL-3.0-or-later
//! The dashboard: its files, its redirects, and nothing from outside its directory.

use crate::client::{get, status};
use crate::site::start;

#[test]
fn a_directory_without_its_slash_is_redirected_to_this_server_only() {
    let server = start(|_| {});
    let cases: [(&str, u16, Option<&str>); 13] = [
        ("/v3", 301, Some("./v3/")),
        ("/v3?a=1", 301, Some("./v3/?a=1")),
        ("/docs", 301, Some("./docs/")),
        ("/docs?a=1&b=2", 301, Some("./docs/?a=1&b=2")),
        (
            "/v3%3F/https:evil.example",
            301,
            Some("./https:evil.example/"),
        ),
        (
            "/v3%3F/https:evil.example?a=1",
            301,
            Some("./https:evil.example/?a=1"),
        ),
        (
            "/docs%3F/http:evil.example",
            301,
            Some("./http:evil.example/"),
        ),
        ("/v3%3F", 301, Some("./v3%3F/")),
        ("/v3%3F/", 400, None),
        ("/v3%3F/?a=1", 400, None),
        ("/docs%3F/", 400, None),
        ("/v3%3F/https:evil.example/", 400, None),
        ("/docs/", 200, None),
    ];
    for (target, code, location) in cases {
        let (header, _) = get(server.tcp, target);
        assert_eq!(status(&header), code, "{target}");
        match location {
            Some(l) => assert!(
                header.contains(&format!("\r\nLocation: {l}\r\n")),
                "{target}"
            ),
            None => assert!(!header.contains("\r\nLocation:"), "{target}"),
        }
        if code == 400 {
            assert!(header.contains("\r\nContent-Type: text/plain"), "{target}");
        }
    }
}

#[test]
fn files_of_the_web_directory_are_served_to_each_dashboard() {
    let server = start(|_| {});
    let (header, body) = get(server.tcp, "/app.js");
    assert_eq!(body, "x()");
    assert!(header.contains("Content-Type: application/javascript; charset=utf-8\r\n"));
    assert!(header.contains("Cache-Control: public\r\n"));
    assert_eq!(get(server.tcp, "/").1, "<p></p>");
    assert_eq!(get(server.tcp, "/v1/app.js").1, "x()");
    assert_eq!(get(server.tcp, "/v3/nothing").1, "<p>v3</p>");
    assert_eq!(status(&get(server.tcp, "/nothing.js").0), 404);
    assert_eq!(status(&get(server.tcp, "/%2E%2E/key.pem").0), 400);
    assert_eq!(status(&get(server.tcp, "/a%20b").0), 400);
    assert_eq!(
        get(server.tcp, "/v1/v2/x").1,
        "Multiple dashboard versions given at the URL."
    );
}

#[test]
fn nothing_outside_the_web_directory_is_served() {
    let server = start(|_| {});
    // `key.pem` lies next to the web directory
    for target in [
        "/../key.pem",
        "/%2e%2e%2fkey.pem",
        "/v3/..%2F..%2Fkey.pem",
        "/..%5Ckey.pem",
        "/%5C..%5Ckey.pem",
        "/C:/Windows/win.ini",
        "/%5C%5Chost%5Cshare%5Cx",
        "//../key.pem",
        "/app.js::$DATA",
        "/app.js:stream",
        "/con",
        "/nul.js",
        "/v3/aux",
        "/app.js.",
        "/app.js%20",
        "/v3/../../key.pem",
        "/v3/.../.../key.pem",
        "/v3%2F..%5C..%5Ckey.pem",
        "/%252e%252e/key.pem",
        "/%c0%ae%c0%ae/key.pem",
        "/%EF%BC%8E%EF%BC%8E/key.pem",
        "/app.js%00/../../key.pem",
        "/v1/../key.pem",
        "/v9//../key.pem",
        // a short name of Windows, and its long forms for devices, shares and drives
        "/../KEY~1.PEM",
        "/V3~1/x.js",
        "/%5C%5C.%5CC:%5CWindows%5Cwin.ini",
        "/%5C%5C%3F%5CC:%5CWindows%5Cwin.ini",
        "//localhost/C$/Windows/win.ini",
        "/C:key.pem",
        "/COM1.js",
        "/CON/x.js",
        "/v3/::$INDEX_ALLOCATION/x.js",
    ] {
        let (header, body) = get(server.tcp, target);
        // a refusal, or an index of the dashboard for a name that no file has
        let code = status(&header);
        assert!(!body.contains("PRIVATE KEY"), "{target}");
        assert!(
            matches!(code, 400 | 404) || (code == 200 && body.starts_with("<p>")),
            "{target}: {code}"
        );
    }
    // names have no case on Windows, nor on most disks of macOS
    let (header, body) = get(server.tcp, "/APP.JS");
    if cfg!(windows) || cfg!(target_os = "macos") && status(&header) == 200 {
        assert_eq!(body, "x()");
    } else {
        assert_eq!(status(&header), 404);
    }
}
