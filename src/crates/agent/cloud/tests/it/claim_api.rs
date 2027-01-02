// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use nd_cloud::*;
use nd_cloud_test::FakeCloud;
use nd_text::JsonWriter;
use serde_json::Value;

use super::*;

const KEY_FILE: &str = "lib/netdata_random_session_id";

/// The HTTP code, whether it succeeded, and the text.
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

fn key(daemon: &Daemon) -> String {
    let file = std::fs::read_to_string(daemon.at(KEY_FILE)).unwrap();
    file.trim().to_owned()
}

/// What the dashboard shows after this answer.
fn shown(daemon: &Daemon, success: Option<bool>, message: &str, is_done: bool) -> Value {
    let mut json = JsonWriter::new(Default::default());
    daemon
        .cloud
        .write_claim_api(&mut json, success, message, is_done, 4_000_000_000);
    serde_json::from_slice(&json.finalize()).unwrap()
}

#[tokio::test]
async fn the_dashboard_tells_how_to_claim_until_that_is_done() {
    let fake = FakeCloud::start().await;
    let daemon = daemon(&fake, |_| {});
    let info = daemon.cloud.claim_api(3, ClaimApiRequest::default()).await;
    assert_eq!(answer(info), (200, None, String::new()));
    let before = shown(&daemon, None, "", false);
    assert_eq!(before["cloud"]["status"], "available");
    assert_eq!(before["cloud"]["reason"], "Agent is not claimed yet");
    assert_eq!(before["can_be_claimed"], true);
    let file = daemon.at(KEY_FILE).display().to_string();
    assert_eq!(before["key_filename"], file);
    assert_eq!(before["cmd"], format!("sudo cat {file}"));
    assert_eq!(before.get("success"), None);

    let after = shown(&daemon, Some(true), "ok", true);
    assert_eq!(after["success"], true);
    assert_eq!(after.get("key_filename"), None);
}

/// Nothing connects in these tests, and a claim need not wait for it.
fn without_connection(fake: &FakeCloud) -> Daemon {
    daemon(fake, |c| c.timing.reload_wait = Duration::ZERO)
}

#[tokio::test]
async fn each_key_is_good_for_one_request() {
    let mut fake = FakeCloud::start().await;
    let url = fake.url();
    let daemon = without_connection(&fake);
    daemon.cloud.set_conf_value("proxy", "none");
    let claim = async |version, key: &str, token| {
        let request = ClaimApiRequest {
            key: Some(key),
            token: Some(token),
            rooms: Some("r"),
            url: Some(&url),
        };
        daemon.cloud.claim_api(version, request).await
    };

    // a wrong one does not replace the right one
    let right = key(&daemon);
    let refused = claim(2, "wrong", "t").await;
    assert_eq!(refused, ClaimApiReply::Refused("invalid key"));
    let refused = claim(3, "wrong", "t").await;
    assert_eq!(answer(refused), (400, Some(false), "invalid key".into()));
    assert_eq!(key(&daemon), right);

    // the right one is used up, also by a bad request
    let refused = claim(3, &right, "a b").await;
    let bad = "invalid parameters".to_owned();
    assert_eq!(answer(refused), (400, Some(false), bad));
    assert_ne!(key(&daemon), right);
    assert_eq!(answer(claim(3, &right, "t").await).2, "invalid key");
    assert_eq!(claims(&mut fake), 0);

    fake.behave(|b| b.claim = Some((409, String::new())));
    let refused = claim(3, &key(&daemon), "t").await;
    let text = "Failed: agent is already claimed".to_owned();
    assert_eq!(answer(refused), (200, Some(false), text));
    fake.behave(|b| b.claim = None);
    let claimed = claim(3, &key(&daemon), "t").await;
    assert_eq!(answer(claimed), (200, Some(true), "ok".into()));
    assert!(daemon.cloud.claim_id().is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_dashboard_does_not_wait_for_another_claim() {
    // it takes the connection and says nothing
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", silent.local_addr().unwrap());
    let fake = FakeCloud::start().await;
    let daemon = without_connection(&fake);
    let conf = format!("[global]\n url = {url}\n token = t\n proxy = none\n");
    daemon.put("etc/claim.conf", &conf);
    let cloud = daemon.cloud.clone();
    let claiming = tokio::spawn(async move { cloud.load_claiming_state().await });
    let asked = nd_test::in_time_async("the claim", silent.accept());
    asked.await.unwrap();

    let key = key(&daemon);
    let fake_url = fake.url();
    let request = ClaimApiRequest {
        key: Some(&key),
        token: Some("t"),
        rooms: None,
        url: Some(&fake_url),
    };
    let reply = daemon.cloud.claim_api(3, request.clone()).await;
    assert!(!claiming.is_finished());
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
    let file = dir.path().join(KEY_FILE);
    std::fs::create_dir(&file).unwrap();
    let daemon = start(config(dir.path(), &fake), dir);
    std::fs::remove_dir(&file).unwrap();

    daemon.cloud.claim_api(3, ClaimApiRequest::default()).await;
    let key = key(&daemon);
    let request = ClaimApiRequest {
        key: Some(&key),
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
