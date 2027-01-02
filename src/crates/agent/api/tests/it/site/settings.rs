// SPDX-License-Identifier: GPL-3.0-or-later
//! `settings`: the file that the dashboard keeps.

use std::fs;

use serde_json::json;

use super::Fixture;

#[test]
fn settings_keep_the_version_and_stay_in_their_file() {
    let site = Fixture::new();
    let url = "/api/v3/settings";
    assert_eq!(site.json(url), (200, json!({"version": 1})));
    assert_eq!(site.put(url, r#"{"version":1,"a":[1]}"#).0, 200);
    assert_eq!(site.put(url, r#"{"version":1,"a":[2]}"#).0, 409);
    assert_eq!(site.json(url).1, json!({"version": 2, "a": [1]}));
    assert_eq!(site.get("/api/v3/settings?file=../x").0, 400);
    assert_eq!(site.get("/host/child/api/v3/settings").0, 400);

    // a link where the new file is made does not lead out of the directory
    let victim = site.dir.path().join("victim");
    fs::write(&victim, "precious").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&victim, site.dir.path().join("settings/default.new")).unwrap();
    assert_eq!(site.put(url, r#"{"version":2}"#).0, 200);
    assert_eq!(fs::read_to_string(&victim).unwrap(), "precious");
    assert_eq!(site.json(url).1, json!({"version": 3}));

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        let directory = fs::metadata(site.dir.path().join("settings")).unwrap();
        assert_eq!(directory.mode() & 0o022, 0);
    }
    // a C daemon would take a deeper file as damaged
    let nested = |n| format!(r#"{{"version":3,"x":{}{}}}"#, "[".repeat(n), "]".repeat(n));
    assert_eq!(site.put(url, &nested(40)).0, 400);
    assert_eq!(site.put(url, &nested(30)).0, 200);

    fs::write(site.dir.path().join("settings/default"), "broken").unwrap();
    assert_eq!(site.json(url).1, json!({"version": 1}));
}
