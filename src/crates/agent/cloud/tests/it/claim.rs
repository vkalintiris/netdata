// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use nd_cloud::*;
use nd_cloud_test::{FakeCloud, Seen};
use serde_json::{Value, json};
use uuid::Uuid;

use super::*;

async fn claim_request(fake: &mut FakeCloud) -> (String, Value) {
    fake.expect("claim", |s| match s {
        Seen::Claim { id, body } => Some((id, body)),
        _ => None,
    })
    .await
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
    assert_eq!(body["publicKey"], daemon.read("public.pem"));

    assert_eq!(daemon.read("claimed_id"), id.to_string());
    let conf = daemon.read("cloud.conf");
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
        let path = daemon.at("lib/cloud.d").join(name);
        let mode = std::fs::metadata(path).unwrap().permissions().mode();
        assert_eq!(mode & 0o007, 0, "{name}");
    }
    assert!(daemon.cloud.load_claiming_state().await);
    assert_eq!(daemon.cloud.claim_id(), Some(id));

    // claiming again keeps the key and makes a new id
    let public = daemon.read("public.pem");
    let second = daemon.cloud.claim(&Daemon::request(&fake)).await.unwrap();
    assert_ne!(id, second);
    assert_eq!(daemon.read("public.pem"), public);
    assert_eq!(daemon.read("claimed_id"), second.to_string());
}

#[tokio::test]
async fn a_claim_id_matches_ours_and_that_of_the_parent_where_it_counts() {
    let fake = FakeCloud::start().await;
    let daemon = daemon(&fake, |_| {});
    let id = daemon.cloud.claim(&Daemon::request(&fake)).await.unwrap();
    assert!(daemon.cloud.load_claiming_state().await);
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
    assert_eq!(daemon.read("claimed_id"), "");
    assert_eq!(daemon.read("cloud.conf"), "");

    let message = daemon.reload().await;
    assert_eq!(
        message,
        "Netdata Agent is not claimed to Netdata Cloud: Failed with response code 418"
    );
}

#[tokio::test]
async fn a_failed_request_says_why_and_how_it_was_made() {
    let fake = FakeCloud::start().await;
    let daemon = daemon(&fake, |_| {});
    let claim = async |request: &ClaimRequest| daemon.cloud.claim(request).await;
    let mut request = Daemon::request(&fake);

    request.url = "https://127.0.0.1:1".into();
    let error = claim(&request).await.unwrap_err().reason;
    assert!(error.starts_with("Request failed with error: "), "{error}");
    for part in [
        // "Connection refused" on Unix, "actively refused it" on Windows
        "refused",
        "proxy: 'none',",
        "insecure: false,",
        "public.pem',",
        "trusted.pem'",
    ] {
        assert!(error.contains(part), "{part} in {error}");
    }
    assert!(!error.contains("tok"), "{error}");

    request.url = "https://nowhere.invalid".into();
    let error = claim(&request).await.unwrap_err().reason;
    assert!(error.contains("dns error"), "{error}");

    // the password of the proxy stays out of it
    request.url = fake.url();
    request.proxy = "http://bob:secret@127.0.0.1:1".into();
    let error = claim(&request).await.unwrap_err().reason;
    assert!(error.contains("refused"), "{error}");
    assert!(!error.contains("secret"), "{error}");
}

#[tokio::test]
async fn an_unknown_authority_is_refused_unless_the_claim_is_insecure() {
    let fake = FakeCloud::start().await;
    let daemon = daemon(&fake, |_| {});
    std::fs::remove_file(daemon.at("lib/cloud.d/trusted.pem")).unwrap();
    let mut request = Daemon::request(&fake);
    let error = daemon.cloud.claim(&request).await.unwrap_err().reason;
    assert!(error.contains("certificate"), "{error}");
    assert!(error.contains("trusted key file: 'none'"), "{error}");
    request.insecure = true;
    daemon.cloud.claim(&request).await.unwrap();
}

#[tokio::test]
async fn claim_conf_claims_once() {
    let mut fake = FakeCloud::start().await;
    let daemon = daemon(&fake, |_| {});
    // as Notepad of Windows writes it
    let conf = format!(
        "\u{feff}[global]\r\n url = {}\r\n token = from-file\r\n rooms = r1\r\n proxy = none\r\n",
        fake.url()
    );
    daemon.put("etc/claim.conf", &conf);
    assert!(daemon.cloud.load_claiming_state().await);
    let (_, body) = claim_request(&mut fake).await;
    assert_eq!(body["token"], "from-file");
    assert_eq!(body["rooms"], json!(["r1"]));
    assert!(daemon.cloud.load_claiming_state().await);
    assert_eq!(claims(&mut fake), 0);
}

#[tokio::test]
async fn the_environment_claims() {
    let mut fake = FakeCloud::start().await;
    let url = fake.url();
    let daemon = daemon(&fake, |c| {
        c.env = Arc::new(move |name| match name {
            "NETDATA_CLAIM_TOKEN" => Some("from-env".into()),
            "NETDATA_CLAIM_URL" => Some(url.clone()),
            "NETDATA_CLAIM_PROXY" => Some("none".into()),
            _ => None,
        });
    });
    assert!(daemon.cloud.load_claiming_state().await);
    assert_eq!(claim_request(&mut fake).await.1["token"], "from-env");
}

#[tokio::test]
async fn the_files_for_a_claim_in_cloud_d_are_used_up() {
    let mut fake = FakeCloud::start().await;
    let url = fake.url();
    let daemon = daemon(&fake, |c| c.proxy = None);
    let conf = format!("[global]\n cloud base url = {url}\n proxy = none\n");
    daemon.put("lib/cloud.d/cloud.conf", &conf);
    daemon.put("lib/cloud.d/token", "\u{feff}from-token\r\n");
    daemon.put("lib/cloud.d/rooms", "r2,r3\n");
    assert!(daemon.cloud.load_claiming_state().await);
    let (_, body) = claim_request(&mut fake).await;
    assert_eq!(body["token"], "from-token");
    assert_eq!(body["rooms"], json!(["r2", "r3"]));
    assert_eq!(daemon.read("token"), "");
    assert_eq!(daemon.read("rooms"), "");
    assert_eq!(daemon.cloud.url(), url);
}

#[tokio::test]
async fn why_a_claim_at_the_start_failed_is_remembered() {
    let fake = FakeCloud::start().await;
    fake.behave(|b| b.claim = Some((403, String::new())));
    let daemon = daemon(&fake, |_| {});
    let conf = format!(
        "[global]\n url = {}\n token = x\n proxy = none\n",
        fake.url()
    );
    daemon.put("etc/claim.conf", &conf);
    assert!(!daemon.cloud.load_claiming_state().await);
    assert_eq!(
        daemon.cloud.claim_failure(),
        "Failed: token is expired, not found, or invalid"
    );
    assert_eq!(daemon.cloud.status(), CloudStatus::Available);
}

#[tokio::test]
async fn the_claim_id_of_older_agents_and_bad_files() {
    let fake = FakeCloud::start().await;
    let one = daemon(&fake, |_| {});
    let id = Uuid::new_v4();
    one.put("lib/cloud.d/claimed_id", &format!("{id}\n"));
    let conf = format!("[global]\n cloud base url = {}\n", fake.url());
    one.put("lib/cloud.d/cloud.conf", &conf);
    assert!(one.cloud.load_claiming_state().await);
    assert_eq!(one.cloud.claim_id(), Some(id));

    for bad in ["", "nonsense", "00000000-0000-0000-0000-000000000000"] {
        one.put("lib/cloud.d/claimed_id", bad);
        assert!(!one.cloud.load_claiming_state().await, "{bad:?}");
    }
    std::fs::write(one.at("lib/cloud.d/cloud.conf"), [0xff; 1000]).unwrap();
    std::fs::write(one.at("etc/claim.conf"), [0xfe; 1000]).unwrap();
    assert!(!one.cloud.load_claiming_state().await);
}

#[tokio::test]
async fn an_unreadable_trusted_file_is_passed_over() {
    let fake = FakeCloud::start().await;
    let daemon = daemon(&fake, |_| {});
    let trusted = daemon.at("lib/cloud.d/trusted.pem");
    std::fs::remove_file(&trusted).unwrap();
    // unreadable for root too
    std::fs::create_dir(&trusted).unwrap();

    // to the next file, then to the system's authorities, which do not know the fake
    let mut request = Daemon::request(&fake);
    request.insecure = true;
    daemon.cloud.claim(&request).await.unwrap();
    daemon.put("lib/cloud.d/cloud_fullchain.pem", &fake.ca_pem);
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
    let conf = daemon.at("lib/cloud.d/cloud.conf");
    // nothing can replace a directory
    std::fs::create_dir(&conf).unwrap();
    let error = daemon.cloud.claim(&Daemon::request(&fake)).await;
    assert_eq!(
        error.unwrap_err().reason,
        "Failed to save claiming info to disk"
    );
    assert_eq!(daemon.read("claimed_id"), "");
    std::fs::remove_dir(&conf).unwrap();
    assert!(!daemon.cloud.load_claiming_state().await);
    assert_eq!(daemon.cloud.status(), CloudStatus::Available);

    // the other file is a copy for older Agents
    let id_file = daemon.at("lib/cloud.d/claimed_id");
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
        daemon.put("lib/cloud.d/claimed_id", &id.to_string());
        daemon.put("lib/cloud.d/cloud.conf", content);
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
    std::fs::remove_file(claimed.at("lib/cloud.d/cloud.conf")).unwrap();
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
    std::fs::remove_file(daemon.at("lib/cloud.d/cloud.conf")).unwrap();
    for _ in 0..2 {
        assert!(daemon.cloud.load_claiming_state().await);
        assert_eq!(daemon.cloud.claim_id(), Some(id));
        assert_eq!(daemon.cloud.url(), fake.url());
    }
}
