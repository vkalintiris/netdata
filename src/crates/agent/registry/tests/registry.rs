//! The registry against what the C agent answers and writes.
//!
//! `fixtures/` holds the two files a C daemon wrote (`[registry] registry save db every new entries = 4`)
//! after a browser visited two machines under a few URLs, deleted one and renamed another; the person GUID was
//! replaced by an invented one. The expected answers are those of a C daemon that loaded these files. The
//! `Set-Cookie` lines are those of `registry_set_cookie()`.

use std::fs;
use std::path::Path;

use nd_registry::{Config, ContentType, Hello, Node, Registry, Request, Response, Statistics};
use serde_json::{Value, json};
use tempfile::TempDir;

const P: &str = "cccccccc-0000-4000-8000-0000000000c1";
const A: &str = "aaaaaaaa-1111-4222-8333-000000000001";
const B: &str = "bbbbbbbb-1111-4222-8333-000000000002";
const DUMMY: &str = "11111111-2222-3333-4444-555555555555";
const AGENT: &str = "dddddddd-1111-4222-8333-000000000004";
const NOW: i64 = 1_798_570_000;

fn config(dir: &Path) -> Config {
    let mut config = Config::new(dir);
    config.enabled = true;
    config.announce = "http://registry.example:19999".into();
    config
}

/// A directory with the files of the C daemon.
fn from_c() -> TempDir {
    let dir = TempDir::new().unwrap();
    let files: [(&str, &[u8]); 2] = [
        ("registry.db", include_bytes!("fixtures/registry.db")),
        (
            "registry-log.db",
            include_bytes!("fixtures/registry-log.db"),
        ),
    ];
    for (name, content) in files {
        fs::write(dir.path().join(name), content).unwrap();
    }
    dir
}

fn node() -> Node {
    Node {
        machine_guid: AGENT.into(),
        node_id: None,
        hostname: "registry-host".into(),
    }
}

fn request<'a>(query: &'a str, cookie: &'a str) -> Request<'a> {
    Request {
        query,
        cookie,
        can_access_dashboard: true,
        can_access_registry: true,
        now: NOW,
        ..Request::default()
    }
}

fn send(registry: &Registry, request: Request<'_>) -> Response {
    registry.handle(&request, &node(), || Hello {
        agent_machine_guid: AGENT.into(),
        cloud_status: "available",
        cloud_base_url: "https://app.netdata.cloud".into(),
        nodes: vec![node()],
        ..Hello::default()
    })
}

fn get(registry: &Registry, query: &str, cookie: &str) -> Response {
    send(registry, request(query, cookie))
}

fn body(response: &Response) -> Value {
    assert_eq!(response.content_type, ContentType::Json);
    serde_json::from_slice(&response.body).unwrap()
}

fn access(machine: &str, url: &str, name: &str) -> String {
    format!("action=access&machine={machine}&url={url}&name={name}")
}

/// The URL entries in any order, without the time.
fn urls(answer: &Value) -> Vec<String> {
    let mut urls: Vec<String> = answer["urls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| format!("{} {} {} {}", u[0], u[1], u[3], u[4]))
        .collect();
    urls.sort();
    urls
}

fn row(machine: &str, url: &str, usages: u32, name: &str) -> String {
    format!("\"{machine}\" \"{url}\" {usages} \"{name}\"")
}

/// The lines of a file, sorted: the order of the URLs is free.
fn lines(path: &Path) -> Vec<String> {
    let text = fs::read_to_string(path).unwrap();
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    lines.sort();
    lines
}

#[test]
fn reads_what_c_wrote() {
    let dir = from_c();
    let registry = Registry::open(config(dir.path()));

    let search = body(&get(&registry, &format!("action=search&for={A}"), P));
    let mut expected = vec![
        row(A, "http://one.example:19999/", 2, "renamed"),
        row(A, "http://two.example/", 1, "renamed"),
        row(A, "http://three.example/", 1, "renamed"),
    ];
    expected.sort();
    assert_eq!(urls(&search), expected);
    assert_eq!(search["urls"][0][2], json!(1_798_569_903_000_u64));

    let search = body(&get(&registry, &format!("action=search&for={B}"), P));
    let mut expected = vec![
        row(B, "http://two.example/", 1, "moved"),
        row(B, "https://b.example/x?y=1", 1, "moved"),
    ];
    expected.sort();
    assert_eq!(urls(&search), expected);

    let answer = get(
        &registry,
        &access(A, "http://one.example:19999/", "node-one"),
        P,
    );
    assert_eq!(answer.status, 200);
    let answer = body(&answer);
    assert_eq!(answer["person_guid"], P);
    let mut expected = vec![
        row(A, "http://one.example:19999/", 3, "node-one"),
        row(B, "http://two.example/", 2, "moved"),
        row(B, "https://b.example/x?y=1", 1, "bee"),
    ];
    expected.sort();
    assert_eq!(urls(&answer), expected);
}

/// Saving what was read from C gives C's lines back, with the log applied.
#[test]
fn writes_what_c_reads() {
    let dir = from_c();
    let db = dir.path().join("registry.db");
    let before = fs::read_to_string(&db).unwrap();
    let mut config = config(dir.path());
    // the two entries of the log are more than this: saved while opening
    config.save_every_entries = 1;
    let registry = Registry::open(config);

    // as C saves it, but for a flag it never reads and its totals, which count deleted URLs and one
    // session too many
    let mut expected = [
        "M\t6b33ffaf\t6b33ffaf\t00000004\taaaaaaaa-1111-4222-8333-000000000001",
        "M\t6b33ffaf\t6b33ffaf\t00000002\tbbbbbbbb-1111-4222-8333-000000000002",
        "P\t6b33ffaf\t6b33ffaf\t00000006\tcccccccc-0000-4000-8000-0000000000c1",
        "T\t0000000000000001\t0000000000000002\t0000000000000007\t0000000000000000\t0000000000000003\t0000000000000005",
        "U\t6b33ffaf\t6b33ffaf\t00000001\t00\tbbbbbbbb-1111-4222-8333-000000000002\tbee\thttps://b.example/x?y=1",
        "U\t6b33ffaf\t6b33ffaf\t00000002\t00\taaaaaaaa-1111-4222-8333-000000000001\trenamed\thttp://one.example:19999/",
        "U\t6b33ffaf\t6b33ffaf\t00000002\t00\tbbbbbbbb-1111-4222-8333-000000000002\tmoved\thttp://two.example/",
        "V\t6b33ffaf\t6b33ffaf\t00000001\t00\thttp://three.example/",
        "V\t6b33ffaf\t6b33ffaf\t00000001\t00\thttp://two.example/",
        "V\t6b33ffaf\t6b33ffaf\t00000001\t00\thttp://two.example/",
        "V\t6b33ffaf\t6b33ffaf\t00000001\t00\thttps://b.example/x?y=1",
        "V\t6b33ffaf\t6b33ffaf\t00000002\t00\thttp://one.example:19999/",
    ];
    expected.sort();
    assert_eq!(lines(&db), expected);
    assert_eq!(
        fs::read_to_string(dir.path().join("registry.db.old")).unwrap(),
        before
    );
    assert_eq!(fs::read(dir.path().join("registry-log.db")).unwrap(), b"");
    assert!(!dir.path().join("registry.db.tmp").exists());
    assert!(!dir.path().join("registry.db.old.tmp").exists());

    // and reading it again changes nothing
    let statistics = registry.statistics();
    drop(registry);
    let registry = Registry::open(self::config(dir.path()));
    assert_eq!(registry.statistics(), statistics);
}

#[test]
fn logs_every_change_and_replays_it() {
    let dir = from_c();
    let log = dir.path().join("registry-log.db");
    fs::write(&log, "").unwrap();
    let registry = Registry::open(config(dir.path()));

    get(&registry, &access(B, "http://new.example/", "new"), P);
    let delete =
        format!("action=delete&machine={B}&url=http://new.example/&delete_url=http://two.example/");
    assert_eq!(body(&get(&registry, &delete, P))["status"], "ok");

    let time = format!("{NOW:08x}");
    assert_eq!(
        fs::read_to_string(&log).unwrap(),
        format!(
            "A\t{time}\t{P}\t{B}\tnew\thttp://new.example/\n\
             D\t{time}\t{P}\t{B}\thttp://two.example/\thttp://new.example/\n"
        )
    );

    let search = format!("action=search&for={B}");
    let before = body(&get(&registry, &search, P));
    let statistics = registry.statistics();
    drop(registry);
    let registry = Registry::open(config(dir.path()));
    assert_eq!(body(&get(&registry, &search, P)), before);
    assert_eq!(registry.statistics(), statistics);
}

#[test]
fn checks_cookie_support_first() {
    let dir = TempDir::new().unwrap();
    let registry = Registry::open(config(dir.path()));
    let query = access(A, "http://one.example/", "one");

    let response = get(&registry, &query, "");
    assert_eq!(response.status, 200);
    assert!(response.has_cookies && response.tracking_required);
    let answer = body(&response);
    assert_eq!(
        answer,
        json!({"action": "access", "status": "redirect", "hostname": "registry-host",
               "machine_guid": AGENT, "person_guid": DUMMY, "registry": "http://registry.example:19999"})
    );
    // C: rfc7231 date, a year from now
    let expires = "Wed, 29 Dec 2027 18:46:40 GMT";
    assert_eq!(
        response.headers,
        format!(
            "Set-Cookie: netdata_registry_id={DUMMY}; Expires={expires}\r\n\
             Set-Cookie: netdata_registry_id={DUMMY}; SameSite=Strict; Expires={expires}\r\n\
             Set-Cookie: netdata_registry_id={DUMMY}; Expires={expires}; SameSite=None; Secure\r\n"
        )
    );

    // the browser brings the cookie back: it gets its own GUID, and only that visit is listed
    let answer = body(&get(&registry, &query, DUMMY));
    let person = answer["person_guid"].as_str().unwrap().to_string();
    assert_ne!(person, DUMMY);
    assert_eq!(urls(&answer), [row(A, "http://one.example/", 1, "one")]);

    let statistics = registry.statistics().unwrap();
    assert_eq!(
        (statistics.persons, statistics.machines, statistics.sessions),
        (2, 1, 2)
    );
    assert_eq!((statistics.persons_urls, statistics.machines_urls), (1, 1));
}

#[test]
fn cookie_options() {
    let dir = TempDir::new().unwrap();
    let mut config = config(dir.path());
    config.domain = "example.org".into();
    config.secure_cookies = false;
    let registry = Registry::open(config);
    let response = get(&registry, &access(A, "http://one.example/", "one"), "");
    let expires = "Wed, 29 Dec 2027 18:46:40 GMT";
    let cookie = format!("Set-Cookie: netdata_registry_id={DUMMY}; ");
    assert_eq!(
        response.headers,
        format!(
            "{cookie}Expires={expires}\r\n\
             {cookie}SameSite=Strict; Expires={expires}\r\n\
             {cookie}Expires={expires}; Domain=example.org\r\n\
             {cookie}Expires={expires}; Domain=example.org; SameSite=Strict\r\n"
        )
    );
}

#[test]
fn switches_identity() {
    let dir = from_c();
    let mut config = config(dir.path());
    config.verify_cookies = false;
    let registry = Registry::open(config);
    let other = body(&get(
        &registry,
        &access(A, "http://other.example/", "o"),
        "",
    ));
    let other = other["person_guid"].as_str().unwrap().to_string();
    let unknown = "eeeeeeee-1111-4222-8333-000000000005";

    let switch = |machine: &str, to: &str, cookie: &str| {
        let query = format!("action=switch&machine={machine}&url=http://x&to={to}");
        get(&registry, &query, cookie)
    };
    for (status, machine, to, cookie) in [
        (430, A, other.as_str(), unknown),
        (431, A, unknown, P),
        (432, unknown, other.as_str(), P),
        (433, B, P, other.as_str()),
        (434, B, other.as_str(), P),
    ] {
        let response = switch(machine, to, cookie);
        assert_eq!(response.status, status);
        assert_eq!(body(&response)["status"], "failed");
        assert!(!response.has_cookies);
    }
    let response = switch(A, &other, P);
    assert_eq!(response.status, 200);
    assert_eq!(body(&response)["person_guid"], other.as_str());
    assert!(response.headers.contains(&other));
}

#[test]
fn refusals() {
    let dir = from_c();
    let registry = Registry::open(config(dir.path()));
    let text = |query: &str, cookie: &str, status: u16, message: &str| {
        let response = get(&registry, query, cookie);
        assert_eq!(
            (
                response.status,
                response.content_type,
                response.body.as_slice()
            ),
            (status, ContentType::Text, message.as_bytes()),
            "{query}"
        );
    };
    let no_action =
        "Invalid registry request - you need to set an action: hello, access, delete, search";
    text("", "", 400, no_action);
    text("action=zzz", "", 400, no_action);
    text(
        &access("", "http://x", "n"),
        "",
        400,
        "Invalid registry Access request.",
    );
    text(
        "action=delete&machine=m&url=http://x",
        "",
        400,
        "Invalid registry Delete request.",
    );
    text("action=search", "", 400, "Invalid registry Search request.");
    text(
        "action=switch&machine=m&url=http://x",
        "",
        400,
        "Invalid registry Switch request.",
    );
    text(
        &access(A, "ftp://x", "n"),
        P,
        400,
        "Invalid URL given in the request",
    );
    text(
        &format!("action=switch&machine={A}&url=http://x&to={P}"),
        "",
        400,
        "Who are you? Person GUID is missing",
    );

    let failed = |query: &str, cookie: &str, status: u16| {
        let response = get(&registry, query, cookie);
        assert_eq!(response.status, status, "{query}");
        assert_eq!(body(&response)["status"], "failed");
    };
    failed(&access("nope", "http://x", "n"), P, 500);
    failed(&format!("action=search&for={A}"), "", 400);
    failed(&format!("action=search&for={A}"), "junk", 404);
    failed(
        &format!("action=delete&machine={A}&url=http://x&delete_url=*"),
        P,
        400,
    );
    failed(
        &format!("action=delete&machine={A}&url=http://one.example:19999/&delete_url=http://x"),
        "",
        400,
    );

    let query = access(A, "http://x", "n");
    let mut denied = request(&query, P);
    denied.can_access_registry = false;
    assert_eq!(send(&registry, denied).status, 451);
    let mut tracked = request(&query, P);
    tracked.do_not_track = true;
    let response = send(&registry, tracked);
    assert_eq!(response.status, 400);
    assert!(!response.tracking_required && !response.has_cookies);
}

#[test]
fn hello_and_disabled() {
    let dir = TempDir::new().unwrap();
    let mut config = config(&dir.path().join("sub"));
    config.enabled = false;
    let registry = Registry::open(config);
    assert_eq!(registry.statistics(), None::<Statistics>);

    let response = get(&registry, "action=hello", "");
    assert!(response.dashboard_hit);
    assert_eq!(
        body(&response),
        json!({"action": "hello", "status": "ok", "hostname": "registry-host", "machine_guid": AGENT,
               "agent": {"machine_guid": AGENT, "bearer_protection": false},
               "cloud_status": "available", "cloud_base_url": "https://app.netdata.cloud",
               "registry": "http://registry.example:19999", "anonymous_statistics": false,
               "X-Netdata-Auth": true,
               "nodes": [{"machine_guid": AGENT, "hostname": "registry-host"}]})
    );
    let response = get(&registry, &format!("action=search&for={A}"), "");
    assert_eq!(
        (response.status, body(&response)["status"].clone()),
        (200, json!("disabled"))
    );
    assert!(!dir.path().join("sub").exists());
}

#[test]
fn cleans_names_and_urls() {
    let dir = TempDir::new().unwrap();
    let mut config = config(dir.path());
    config.verify_cookies = false;
    config.max_url_length = 0;
    config.max_name_length = 0;
    let registry = Registry::open(config);
    // both limits are at least 10 bytes; a character is not cut in two
    let query = access(A, "http://é.example/", " \tmy\nnode name\u{e9}");
    let answer = body(&get(&registry, &query, ""));
    assert_eq!(urls(&answer), [row(A, "http://é.", 1, "my node na")]);
    let query = access(A, "h", "123456789é");
    let answer = body(&get(&registry, &query, ""));
    assert_eq!(urls(&answer), [row(A, "h", 1, "123456789")]);
}

#[test]
fn survives_damaged_files() {
    let dir = from_c();
    let db = dir.path().join("registry.db");
    let log = dir.path().join("registry-log.db");
    let mut damaged = fs::read(&db).unwrap();
    damaged.extend_from_slice(b"garbage\nP\tshort\nU\t\n\0\0\0\0\n\xff\xfe\n");
    damaged.extend(std::iter::repeat_n(b'x', 100_000));
    fs::write(&db, damaged).unwrap();
    // a crash left half an entry
    let mut entries = fs::read(&log).unwrap();
    entries.extend_from_slice(b"A\t6b33");
    fs::write(&log, entries).unwrap();

    let registry = Registry::open(config(dir.path()));
    let statistics = registry.statistics().unwrap();
    assert_eq!((statistics.persons, statistics.machines), (1, 2));
    get(&registry, &access(A, "http://after.example/", "after"), P);
    let text = fs::read_to_string(&log).unwrap();
    assert!(text.contains("A\t6b33\nA\t"), "{text}");
}

#[test]
fn a_failed_save_loses_nothing() {
    let dir = from_c();
    let db = dir.path().join("registry.db");
    let log = dir.path().join("registry-log.db");
    let before = fs::read(&db).unwrap();
    let tmp = dir.path().join("registry.db.tmp");
    fs::create_dir(&tmp).unwrap();
    let mut config = config(dir.path());
    config.save_every_entries = 2;
    let registry = Registry::open(config.clone());

    let visit = access(A, "http://after.example/", "after");
    let at = |now: i64| {
        let mut request = request(&visit, P);
        request.now = now;
        send(&registry, request);
    };
    at(NOW);
    assert_eq!(fs::read(&db).unwrap(), before);
    assert_eq!(fs::read_to_string(&log).unwrap().lines().count(), 3);

    // the next attempt waits a minute
    fs::remove_dir(&tmp).unwrap();
    at(NOW + 59);
    assert_eq!(fs::read(&db).unwrap(), before);
    // a leftover of an interrupted save is written over
    fs::write(&tmp, "half a database, longer than nothing").unwrap();
    at(NOW + 60);
    assert_ne!(fs::read(&db).unwrap(), before);
    assert_eq!(fs::read(&log).unwrap(), b"");
    assert!(!tmp.exists());

    let statistics = registry.statistics();
    drop(registry);
    assert_eq!(Registry::open(config).statistics(), statistics);
}

#[test]
fn refuses_what_is_not_a_file() {
    let dir = TempDir::new().unwrap();
    fs::create_dir(dir.path().join("registry.db")).unwrap();
    fs::create_dir(dir.path().join("registry-log.db")).unwrap();
    let registry = Registry::open(config(dir.path()));
    let response = get(&registry, &access(A, "http://x", "n"), "");
    assert_eq!(response.status, 200);
}

/// Lists this long took minutes to load when every URL was compared with all those before it.
#[test]
fn loads_long_url_lists() {
    const URLS: u32 = 100_000;
    let dir = TempDir::new().unwrap();
    let times = "00000001\t00000001\t00000001";
    let url = |i: u32| format!("http://long.example/{}{i:08}", "x".repeat(80));
    let mut db = format!("M\t{times}\t{A}\n");
    for i in 0..URLS {
        db += &format!("V\t{times}\t00\t{}\n", url(i));
    }
    db += &format!("P\t{times}\t{P}\n");
    for i in 0..URLS {
        db += &format!("U\t{times}\t00\t{A}\tname\t{}\n", url(i));
    }
    fs::write(dir.path().join("registry.db"), db).unwrap();

    let registry = Registry::open(config(dir.path()));
    let statistics = registry.statistics().unwrap();
    assert_eq!(
        (statistics.persons_urls, statistics.machines_urls),
        (u64::from(URLS), u64::from(URLS))
    );
    // a URL that is visited again is shown first
    let answer = body(&get(&registry, &access(A, &url(1), "name"), P));
    assert_eq!(answer["urls"].as_array().unwrap().len(), URLS as usize);
    assert_eq!(
        (&answer["urls"][0][1], &answer["urls"][1][1]),
        (&json!(url(1)), &json!(url(0)))
    );
}
