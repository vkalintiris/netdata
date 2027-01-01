// SPDX-License-Identifier: GPL-3.0-or-later
//! Claiming against a fake Cloud: the request, the files of `cloud.d`, the reasons of failures, the
//! places the settings come from, and the claim API.

mod common;

use std::sync::Arc;

use common::*;
use nd_cloud::*;
use serde_json::{Value, json};
use uuid::Uuid;

fn read(daemon: &Daemon, name: &str) -> String {
    let path = daemon.dir.path().join("lib/cloud.d").join(name);
    std::fs::read_to_string(&path).unwrap_or_default()
}

fn put(daemon: &Daemon, path: &str, content: &str) {
    std::fs::write(daemon.dir.path().join(path), content).unwrap();
}

async fn claim_request(fake: &mut FakeCloud) -> (String, Value) {
    fake.expect("claim", |s| match s {
        Seen::Claim { id, body } => Some((id, body)),
        _ => None,
    })
    .await
}

fn claims(fake: &mut FakeCloud) -> usize {
    let seen = fake.drain();
    seen.iter()
        .filter(|s| matches!(s, Seen::Claim { .. }))
        .count()
}

#[tokio::test]
async fn a_claim_sends_the_request_and_writes_cloud_d() {
    let mut fake = FakeCloud::start().await;
    let daemon = daemon(&fake, |_| {});
    let id = daemon.cloud.claim(&Daemon::request(&fake)).await.unwrap();

    let (path_id, body) = claim_request(&mut fake).await;
    assert_eq!(path_id, id.to_string());
    assert_eq!(
        body["node"],
        json!({"id": id.to_string(), "hostname": "testhost"})
    );
    assert_eq!(body["token"], "tok");
    assert_eq!(body["rooms"], json!(["a", "b", "c"]));
    assert_eq!(body["mGUID"], "11111111-2222-3333-4444-555555555555");
    assert_eq!(body["publicKey"], read(&daemon, "public.pem"));

    assert_eq!(read(&daemon, "claimed_id"), id.to_string());
    let conf = read(&daemon, "cloud.conf");
    for line in [
        "[global]".to_string(),
        format!("\turl = {}", fake.url()),
        "\tproxy = none".into(),
        "\ttoken = tok".into(),
        "\trooms =  a, b,,c".into(),
        "\tinsecure = no".into(),
        "\tmachine_guid = 11111111-2222-3333-4444-555555555555".into(),
        format!("\tclaimed_id = {id}"),
        "\thostname = testhost".into(),
    ] {
        assert!(
            conf.lines().any(|l| l.trim_end() == line.trim_end()),
            "{line:?} in {conf}"
        );
    }
    #[cfg(unix)]
    for name in ["private.pem", "cloud.conf", "claimed_id"] {
        use std::os::unix::fs::PermissionsExt;
        let path = daemon.dir.path().join("lib/cloud.d").join(name);
        let mode = std::fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode & 0o007, 0, "{name}");
    }
    assert!(daemon.cloud.load_claiming_state().await);
    assert_eq!(daemon.cloud.claim_id(), Some(id));
    assert!(
        daemon
            .cloud
            .claim_id_matches(&id.simple().to_string(), false)
    );
    for other in ["", "x", "00000000-0000-0000-0000-000000000000"] {
        assert!(!daemon.cloud.claim_id_matches(other, true));
    }
    let parents = Uuid::new_v4();
    daemon.agent.parent.lock().unwrap().claim_id = Some(parents);
    assert!(daemon.cloud.claim_id_matches(&parents.to_string(), true));
    assert!(!daemon.cloud.claim_id_matches(&parents.to_string(), false));

    // claiming again keeps the key and makes a new id
    let public = read(&daemon, "public.pem");
    let second = daemon.cloud.claim(&Daemon::request(&fake)).await.unwrap();
    assert_ne!(id, second);
    assert_eq!(read(&daemon, "public.pem"), public);
    assert_eq!(read(&daemon, "claimed_id"), second.to_string());
}

#[tokio::test]
async fn refusals_have_the_texts_of_c_and_only_some_are_retried() {
    let mut fake = FakeCloud::start().await;
    let daemon = daemon(&fake, |_| {});
    let key = |k: &str| json!({"errorMsgKey": k}).to_string();
    // the texts of claim-with-api.c, send_curl_request()
    let cases = [
        (
            422,
            key("ErrInvalidNodeID"),
            "Failed: the node id is invalid",
            1,
        ),
        (
            422,
            key("ErrInvalidNodeName"),
            "Failed: the node name is invalid",
            1,
        ),
        (
            422,
            key("ErrInvalidRoomID"),
            "Failed: one or more room ids are invalid",
            1,
        ),
        (
            422,
            key("ErrInvalidPublicKey"),
            "Failed: the public key is invalid",
            1,
        ),
        (
            422,
            key("ErrOther"),
            "Failed with description 'ErrOther'",
            1,
        ),
        (422, "{}".into(), "Failed with a response code 422", 1),
        (422, "junk".into(), "Failed with a response code 422", 1),
        (
            422,
            String::new(),
            "Failed with an empty response, code 422",
            1,
        ),
        (
            403,
            String::new(),
            "Failed: token is expired, not found, or invalid",
            1,
        ),
        (409, String::new(), "Failed: agent is already claimed", 1),
        (
            500,
            String::new(),
            "Failed: received Internal Server Error",
            5,
        ),
        (
            503,
            String::new(),
            "Failed: Netdata Cloud is unavailable",
            5,
        ),
        (504, String::new(), "Failed: Gateway Timeout", 5),
        (418, "x".repeat(100_000), "Failed with response code 418", 5),
    ];
    for (status, body, reason, attempts) in cases {
        fake.behave(|b| b.claim = Some((status, body)));
        let error = daemon
            .cloud
            .claim(&Daemon::request(&fake))
            .await
            .unwrap_err();
        assert_eq!(error.reason, reason);
        assert_eq!(daemon.cloud.claim_failure(), reason);
        assert_eq!(claims(&mut fake), attempts, "{status}");
    }
    assert_eq!(read(&daemon, "claimed_id"), "");
    assert_eq!(read(&daemon, "cloud.conf"), "");

    let message = daemon.cloud.reload_claiming_state().await;
    assert_eq!(
        message,
        "Netdata Agent is not claimed to Netdata Cloud: Failed with response code 418"
    );
}

#[tokio::test]
async fn transport_failures_say_how_the_request_was_made() {
    let fake = FakeCloud::start().await;
    let daemon = daemon(&fake, |_| {});
    let mut request = Daemon::request(&fake);
    request.url = "https://127.0.0.1:1".into();
    let error = daemon.cloud.claim(&request).await.unwrap_err().reason;
    assert!(error.starts_with("Request failed with error: "), "{error}");
    for part in [
        "proxy: 'none',",
        "insecure: false,",
        "public.pem',",
        "trusted.pem'",
    ] {
        assert!(error.contains(part), "{part} in {error}");
    }
    assert!(!error.contains("tok"), "{error}");

    // a proxy password stays out of it
    request.proxy = "http://bob:secret@127.0.0.1:1".into();
    let error = daemon.cloud.claim(&request).await.unwrap_err().reason;
    assert!(!error.contains("secret"), "{error}");

    // an unknown certificate authority is refused, unless the claim is insecure
    std::fs::remove_file(daemon.dir.path().join("lib/cloud.d/trusted.pem")).unwrap();
    let mut request = Daemon::request(&fake);
    let error = daemon.cloud.claim(&request).await.unwrap_err().reason;
    assert!(error.contains("trusted key file: 'none'"), "{error}");
    request.insecure = true;
    daemon.cloud.claim(&request).await.unwrap();
}

#[tokio::test]
async fn claim_conf_then_the_environment_then_the_token_file() {
    let mut fake = FakeCloud::start().await;
    let url = fake.url();

    // claim.conf, here as Notepad of Windows writes it
    let by_file = daemon(&fake, |_| {});
    put(
        &by_file,
        "etc/claim.conf",
        &format!(
            "\u{feff}[global]\r\n url = {url}\r\n token = from-file\r\n rooms = r1\r\n proxy = none\r\n"
        ),
    );
    assert!(by_file.cloud.load_claiming_state().await);
    let (_, body) = claim_request(&mut fake).await;
    assert_eq!(
        (&body["token"], &body["rooms"]),
        (&json!("from-file"), &json!(["r1"]))
    );
    // once claimed, nothing claims again
    assert!(by_file.cloud.load_claiming_state().await);
    assert_eq!(claims(&mut fake), 0);

    // the environment
    let env_url = url.clone();
    let by_env = daemon(&fake, |c| {
        c.env = Arc::new(move |name| match name {
            "NETDATA_CLAIM_TOKEN" => Some("from-env".into()),
            "NETDATA_CLAIM_URL" => Some(env_url.clone()),
            "NETDATA_CLAIM_PROXY" => Some("none".into()),
            _ => None,
        });
    });
    assert!(by_env.cloud.load_claiming_state().await);
    assert_eq!(claim_request(&mut fake).await.1["token"], "from-env");

    // cloud.d/token, which is consumed
    let by_token = daemon(&fake, |c| c.proxy = None);
    put(
        &by_token,
        "lib/cloud.d/cloud.conf",
        &format!("[global]\n cloud base url = {url}\n proxy = none\n"),
    );
    put(&by_token, "lib/cloud.d/token", "\u{feff}from-token\r\n");
    put(&by_token, "lib/cloud.d/rooms", "r2,r3\n");
    let by_token = Daemon {
        cloud: Cloud::new(
            {
                let mut c = config(by_token.dir.path(), &fake);
                c.proxy = None;
                c
            },
            by_token.agent.clone(),
            Arc::new(Executor),
        )
        .0,
        ..by_token
    };
    assert!(by_token.cloud.load_claiming_state().await);
    let (_, body) = claim_request(&mut fake).await;
    assert_eq!(
        (&body["token"], &body["rooms"]),
        (&json!("from-token"), &json!(["r2", "r3"]))
    );
    assert_eq!(read(&by_token, "token"), "");
    assert_eq!(read(&by_token, "rooms"), "");
    assert_eq!(by_token.cloud.url(), url);

    // a failure is remembered
    fake.behave(|b| b.claim = Some((403, String::new())));
    let refused = daemon(&fake, |_| {});
    put(
        &refused,
        "etc/claim.conf",
        &format!("[global]\n url = {url}\n token = x\n proxy = none\n"),
    );
    assert!(!refused.cloud.load_claiming_state().await);
    assert_eq!(
        refused.cloud.claim_failure(),
        "Failed: token is expired, not found, or invalid"
    );
    assert_eq!(refused.cloud.status(), CloudStatus::Available);
}

#[tokio::test]
async fn the_claim_id_of_older_agents_and_bad_files() {
    let fake = FakeCloud::start().await;
    let one = daemon(&fake, |_| {});
    let id = Uuid::new_v4();
    put(&one, "lib/cloud.d/claimed_id", &format!("{id}\n"));
    let conf = format!("[global]\n cloud base url = {}\n", fake.url());
    put(&one, "lib/cloud.d/cloud.conf", &conf);
    assert!(one.cloud.load_claiming_state().await);
    assert_eq!(one.cloud.claim_id(), Some(id));

    for bad in ["", "nonsense", "00000000-0000-0000-0000-000000000000"] {
        put(&one, "lib/cloud.d/claimed_id", bad);
        assert!(!one.cloud.load_claiming_state().await, "{bad:?}");
    }
    std::fs::write(one.dir.path().join("lib/cloud.d/cloud.conf"), [0xff; 1000]).unwrap();
    std::fs::write(one.dir.path().join("etc/claim.conf"), [0xfe; 1000]).unwrap();
    assert!(!one.cloud.load_claiming_state().await);
}

fn answer(reply: ClaimApiReply) -> (u16, Option<bool>, String) {
    match reply {
        ClaimApiReply::Json {
            http_code,
            success,
            message,
        } => (http_code, success, message),
        ClaimApiReply::Refused(text) => (400, None, text.to_string()),
    }
}

#[tokio::test]
async fn the_claim_api() {
    let mut fake = FakeCloud::start().await;
    let daemon = daemon(&fake, |_| {});
    let file = daemon
        .dir
        .path()
        .join("lib")
        .join("netdata_random_session_id");
    let key = || std::fs::read_to_string(&file).unwrap().trim().to_string();
    let url = fake.url();
    put(
        &daemon,
        "lib/cloud.d/cloud.conf",
        "[global]\n proxy = none\n",
    );
    daemon.cloud.set_conf_value("proxy", "none");

    let info = daemon.cloud.claim_api(3, ClaimApiRequest::default()).await;
    assert_eq!(answer(info), (200, None, String::new()));
    let mut wb = nd_text::JsonWriter::new(Default::default());
    daemon
        .cloud
        .write_claim_api(&mut wb, None, "", false, 4_000_000_000);
    let json: Value = serde_json::from_slice(&wb.finalize()).unwrap();
    assert_eq!(json["cloud"]["status"], "available");
    assert_eq!(json["cloud"]["reason"], "Agent is not claimed yet");
    assert_eq!(json["can_be_claimed"], true);
    assert_eq!(json["key_filename"], file.display().to_string());
    assert_eq!(json["cmd"], format!("sudo cat {}", file.display()));
    assert_eq!(json.get("success"), None);

    let request = |key: &'static str, token, url| ClaimApiRequest {
        key: Some(key),
        token,
        rooms: None,
        url,
    };
    // a wrong key does not replace the right one
    let right = key();
    let reply = daemon
        .cloud
        .claim_api(2, request("wrong", Some("t"), Some("u")))
        .await;
    assert_eq!(reply, ClaimApiReply::Refused("invalid key"));
    let reply = daemon
        .cloud
        .claim_api(3, request("wrong", Some("t"), Some("u")))
        .await;
    assert_eq!(answer(reply), (400, Some(false), "invalid key".into()));
    assert_eq!(key(), right);

    // the right key is used once
    let with = |key, token, url| ClaimApiRequest {
        key: Some(key),
        token,
        rooms: Some("r"),
        url,
    };
    let reply = daemon
        .cloud
        .claim_api(3, with(&right, Some("a b"), Some(url.as_str())))
        .await;
    assert_eq!(
        answer(reply),
        (400, Some(false), "invalid parameters".into())
    );
    assert_ne!(key(), right);
    let reply = daemon
        .cloud
        .claim_api(3, with(&right, Some("t"), Some(url.as_str())))
        .await;
    assert_eq!(answer(reply).2, "invalid key");
    assert_eq!(claims(&mut fake), 0);

    fake.behave(|b| b.claim = Some((409, String::new())));
    let next = key();
    let reply = daemon
        .cloud
        .claim_api(3, with(&next, Some("t"), Some(url.as_str())))
        .await;
    assert_eq!(
        answer(reply),
        (200, Some(false), "Failed: agent is already claimed".into())
    );
    fake.behave(|b| b.claim = None);
    let next = key();
    let reply = daemon
        .cloud
        .claim_api(3, with(&next, Some("t"), Some(url.as_str())))
        .await;
    assert_eq!(answer(reply), (200, Some(true), "ok".into()));
    assert!(daemon.cloud.claim_id().is_some());
    let mut wb = nd_text::JsonWriter::new(Default::default());
    daemon
        .cloud
        .write_claim_api(&mut wb, Some(true), "ok", true, 4_000_000_000);
    let json: Value = serde_json::from_slice(&wb.finalize()).unwrap();
    assert_eq!(json["success"], true);
    assert_eq!(json.get("key_filename"), None);
}

#[tokio::test]
async fn a_proxy_that_is_not_understood_fails_the_claim() {
    let mut fake = FakeCloud::start().await;
    let plain = daemon(&fake, |_| {});
    let mut request = Daemon::request(&fake);
    for scheme in ["htp", "sock5", "bogus"] {
        request.proxy = format!("{scheme}://bob:secret@127.0.0.1:1");
        let error = plain.cloud.claim(&request).await.unwrap_err().reason;
        let wanted = format!("unsupported proxy scheme '{scheme}'");
        assert!(error.contains(&wanted), "{error}");
        assert!(!error.contains("secret"), "{error}");
    }

    // the environment's is read the same way
    let from_env = daemon(&fake, |c| {
        c.env = Arc::new(|name| (name == "https_proxy").then(|| "htp://127.0.0.1:1".into()));
    });
    request.proxy = "env".into();
    let error = from_env.cloud.claim(&request).await.unwrap_err().reason;
    assert!(error.contains("unsupported proxy scheme 'htp'"), "{error}");
    assert_eq!(claims(&mut fake), 0);
}

#[tokio::test]
async fn socks_is_socks4_as_for_libcurl() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let version = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        tokio::io::AsyncReadExt::read_u8(&mut socket).await.unwrap()
    });
    let mut fake = FakeCloud::start().await;
    let daemon = daemon(&fake, |_| {});
    let mut request = Daemon::request(&fake);
    request.proxy = format!("socks://127.0.0.1:{port}");
    daemon.cloud.claim(&request).await.unwrap_err();
    assert_eq!(claims(&mut fake), 0);
    assert_eq!(version.await.unwrap(), 4);
}

/// The words of the system: "Connection refused" on Unix, "actively refused it" on Windows.
fn refused(error: &str) -> bool {
    error.contains("refused")
}

#[tokio::test]
async fn a_failed_request_says_why() {
    let fake = FakeCloud::start().await;
    let daemon = daemon(&fake, |_| {});
    let mut request = Daemon::request(&fake);
    request.url = "https://127.0.0.1:1".into();
    let error = daemon.cloud.claim(&request).await.unwrap_err().reason;
    assert!(refused(&error), "{error}");

    request.url = "https://nowhere.invalid".into();
    let error = daemon.cloud.claim(&request).await.unwrap_err().reason;
    assert!(error.contains("dns error"), "{error}");

    request.url = fake.url();
    request.proxy = "http://bob:secret@127.0.0.1:1".into();
    let error = daemon.cloud.claim(&request).await.unwrap_err().reason;
    assert!(refused(&error), "{error}");
    assert!(!error.contains("secret"), "{error}");

    std::fs::remove_file(daemon.dir.path().join("lib/cloud.d/trusted.pem")).unwrap();
    let error = daemon
        .cloud
        .claim(&Daemon::request(&fake))
        .await
        .unwrap_err()
        .reason;
    assert!(error.contains("certificate"), "{error}");
}

#[tokio::test]
async fn an_unreadable_trusted_file_is_passed_over() {
    let fake = FakeCloud::start().await;
    let daemon = daemon(&fake, |_| {});
    let trusted = daemon.dir.path().join("lib/cloud.d/trusted.pem");
    std::fs::remove_file(&trusted).unwrap();
    // unreadable for root too
    std::fs::create_dir(&trusted).unwrap();

    // to the next file, then to the system's authorities, which do not know the fake
    let mut request = Daemon::request(&fake);
    request.insecure = true;
    daemon.cloud.claim(&request).await.unwrap();
    put(&daemon, "lib/cloud.d/cloud_fullchain.pem", &fake.ca_pem);
    daemon.cloud.claim(&Daemon::request(&fake)).await.unwrap();
}

#[tokio::test]
async fn an_unreadable_cloud_conf_at_start_connects_nowhere() {
    let mut fake = FakeCloud::start().await;
    let dir = tempfile::tempdir().unwrap();
    prepare(dir.path(), &fake);
    let cloud_dir = dir.path().join("lib/cloud.d");
    // unreadable for root too
    std::fs::create_dir(cloud_dir.join("cloud.conf")).unwrap();
    let claim = format!(
        "[global]\n url = {}\n token = t\n proxy = none\n",
        fake.url()
    );
    std::fs::write(dir.path().join("etc/claim.conf"), claim).unwrap();
    let mut config = config(dir.path(), &fake);
    // should the public Cloud be tried, it must not be reached
    config.proxy = Some("http://127.0.0.1:1".into());
    let mut daemon = start(config, dir);

    // not claimed: nothing claims, the URL to claim at is not known
    assert!(!daemon.cloud.load_claiming_state().await);
    assert_eq!(claims(&mut fake), 0);
    let failure = daemon.cloud.claim_failure();
    assert!(failure.starts_with("cannot read cloud.conf: "), "{failure}");

    std::fs::write(cloud_dir.join("claimed_id"), Uuid::new_v4().to_string()).unwrap();
    assert!(daemon.cloud.load_claiming_state().await);
    daemon.run();
    daemon
        .reason("configuration error, cannot read cloud.conf")
        .await;
    assert_eq!(daemon.cloud.status(), CloudStatus::Offline);
    daemon.stop().await;
}

#[tokio::test]
async fn a_claim_that_cannot_be_saved_leaves_nothing_behind() {
    let fake = FakeCloud::start().await;
    let daemon = daemon(&fake, |_| {});
    let conf = daemon.dir.path().join("lib/cloud.d/cloud.conf");
    // nothing can replace a directory
    std::fs::create_dir(&conf).unwrap();
    let error = daemon.cloud.claim(&Daemon::request(&fake)).await;
    assert_eq!(
        error.unwrap_err().reason,
        "Failed to save claiming info to disk"
    );
    assert_eq!(read(&daemon, "claimed_id"), "");
    std::fs::remove_dir(&conf).unwrap();
    assert!(!daemon.cloud.load_claiming_state().await);
    assert_eq!(daemon.cloud.status(), CloudStatus::Available);

    // the other file is a copy for older Agents
    let id_file = daemon.dir.path().join("lib/cloud.d/claimed_id");
    std::fs::create_dir(&id_file).unwrap();
    let id = daemon.cloud.claim(&Daemon::request(&fake)).await.unwrap();
    assert!(daemon.cloud.load_claiming_state().await);
    assert_eq!(daemon.cloud.claim_id(), Some(id));
}

#[tokio::test]
async fn a_claim_id_with_an_empty_cloud_conf_connects_nowhere() {
    let fake = FakeCloud::start().await;
    for content in ["", "\n"] {
        let mut daemon = daemon(&fake, |c| {
            // should the public Cloud be tried, it must not be reached
            c.proxy = Some("http://127.0.0.1:1".into());
        });
        // an agent that was not claimed when it started
        assert!(!daemon.cloud.load_claiming_state().await);
        let id = Uuid::new_v4();
        put(&daemon, "lib/cloud.d/claimed_id", &id.to_string());
        put(&daemon, "lib/cloud.d/cloud.conf", content);
        assert!(daemon.cloud.load_claiming_state().await);
        daemon.run();
        daemon
            .reason("configuration error, cannot read cloud.conf")
            .await;
        // claiming again repairs it
        let mut request = Daemon::request(&fake);
        request.proxy = "none".into();
        let next = daemon.cloud.claim(&request).await.unwrap();
        assert!(daemon.cloud.load_claiming_state().await);
        assert_eq!(daemon.cloud.claim_id(), Some(next));
        assert_eq!(daemon.cloud.url(), fake.url());
        daemon.stop().await;
    }
}

#[tokio::test]
async fn a_claim_id_of_before_cloud_conf_goes_to_the_default_address() {
    let fake = FakeCloud::start().await;
    let claimed = daemon(&fake, |_| {});
    let id = claimed.cloud.claim(&Daemon::request(&fake)).await.unwrap();
    std::fs::remove_file(claimed.dir.path().join("lib/cloud.d/cloud.conf")).unwrap();
    // after a restart; the default address must not be reached
    let mut config = config(claimed.dir.path(), &fake);
    config.proxy = Some("http://127.0.0.1:1".into());
    let mut daemon = start(config, claimed.dir);
    assert!(daemon.cloud.load_claiming_state().await);
    assert_eq!(daemon.cloud.claim_id(), Some(id));
    assert_eq!(daemon.cloud.url(), DEFAULT_URL);
    daemon.run();
    daemon.reason("connection refused").await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_running_agent_keeps_its_address_when_cloud_conf_goes() {
    let fake = FakeCloud::start().await;
    let daemon = daemon(&fake, |_| {});
    let id = daemon.cloud.claim(&Daemon::request(&fake)).await.unwrap();
    assert!(daemon.cloud.load_claiming_state().await);
    std::fs::remove_file(daemon.dir.path().join("lib/cloud.d/cloud.conf")).unwrap();
    for _ in 0..2 {
        assert!(daemon.cloud.load_claiming_state().await);
        assert_eq!(daemon.cloud.claim_id(), Some(id));
        assert_eq!(daemon.cloud.url(), fake.url());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_dashboard_does_not_wait_for_another_claim() {
    // it takes the connection and says nothing
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", silent.local_addr().unwrap());
    let fake = FakeCloud::start().await;
    let daemon = daemon(&fake, |_| {});
    let conf = format!("[global]\n url = {url}\n token = t\n proxy = none\n");
    put(&daemon, "etc/claim.conf", &conf);
    let cloud = daemon.cloud.clone();
    let claiming = tokio::spawn(async move { cloud.load_claiming_state().await });
    silent.accept().await.unwrap();

    let key = std::fs::read_to_string(
        daemon
            .dir
            .path()
            .join("lib")
            .join("netdata_random_session_id"),
    );
    let key = key.unwrap();
    let fake_url = fake.url();
    let request = ClaimApiRequest {
        key: Some(key.trim()),
        token: Some("t"),
        rooms: None,
        url: Some(&fake_url),
    };
    let begin = std::time::Instant::now();
    let reply = daemon.cloud.claim_api(3, request.clone()).await;
    assert!(begin.elapsed().as_secs() < 2);
    let (code, success, message) = answer(reply);
    assert_eq!((code, success), (200, Some(false)));
    assert!(message.contains("in progress"), "{message}");

    // the key was not used up
    claiming.abort();
    let _ = claiming.await;
    let reply = daemon.cloud.claim_api(3, request).await;
    assert_eq!(answer(reply), (200, Some(true), "ok".into()));
}

#[tokio::test]
async fn a_key_file_that_could_not_be_written_is_written_when_asked_for() {
    let fake = FakeCloud::start().await;
    let dir = tempfile::tempdir().unwrap();
    prepare(dir.path(), &fake);
    let file = dir.path().join("lib").join("netdata_random_session_id");
    std::fs::create_dir(&file).unwrap();
    let daemon = start(config(dir.path(), &fake), dir);
    std::fs::remove_dir(&file).unwrap();

    daemon.cloud.claim_api(3, ClaimApiRequest::default()).await;
    let key = std::fs::read_to_string(&file).unwrap();
    let request = ClaimApiRequest {
        key: Some(key.trim()),
        ..ClaimApiRequest::default()
    };
    // the key is taken: only the parameters are missing
    let reply = daemon.cloud.claim_api(3, request).await;
    assert_eq!(answer(reply).2, "invalid parameters");
}

#[test]
fn debug_output_has_no_secrets() {
    let claim = ClaimRequest {
        url: "https://bob:secret1@host".into(),
        token: "secret2".into(),
        proxy: "http://bob:secret3@proxy".into(),
        ..ClaimRequest::default()
    };
    let api = ClaimApiRequest {
        key: Some("secret4"),
        token: Some("secret5"),
        url: Some("https://bob:secret6@host"),
        rooms: None,
    };
    let text = format!("{claim:?} {api:?}");
    assert!(!text.contains("secret"), "{text}");
}
