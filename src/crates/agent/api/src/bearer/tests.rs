use super::*;

const AGENT: Uuid = Uuid::from_u128(0x4471bbcc_8981_4a77_837e_c48a5f2abaa4);
const NOW: Seconds = 1_798_571_000;

fn user(name: &str) -> Auth {
    Auth {
        method: AuthMethod::Cloud,
        role: Role::Admin,
        access: access::SIGNED_ID | access::SAME_SPACE | access::SENSITIVE_DATA,
        user_name: name.into(),
        account_id: Uuid::from_u128(7),
    }
}

fn files(varlib: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(varlib.join("bearer_tokens")).unwrap();
    entries.map(|e| e.unwrap().path()).collect()
}

#[test]
fn a_token_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let tokens = BearerTokens::open(dir.path(), AGENT, false);
    let now = nd_base::now_s();
    let issued = tokens.issue(&user("José"));
    assert!(issued.expires >= now + LIFETIME);

    let again = BearerTokens::open(dir.path(), AGENT, true);
    for header in [
        issued.token.to_string(),
        issued.token.simple().to_string().to_uppercase(),
    ] {
        let auth = again.identity(&header, now).unwrap();
        assert_eq!(
            auth,
            Auth {
                method: AuthMethod::Bearer,
                ..user("José")
            }
        );
        assert!(again.identity(&header, issued.expires).is_none());
    }
    // made while the other runs
    let other = tokens.issue(&user("other"));
    assert!(again.identity(&other.token.to_string(), now).is_some());
    for wrong in [
        "",
        "null",
        "undefined",
        "../../etc/passwd",
        &Uuid::nil().to_string(),
        &Uuid::new_v4().to_string(),
    ] {
        assert!(again.identity(wrong, now).is_none(), "{wrong}");
    }
}

#[test]
fn the_same_user_gets_the_same_token_while_it_lasts() {
    let dir = tempfile::tempdir().unwrap();
    let tokens = BearerTokens::open(dir.path(), AGENT, false);
    let first = tokens.issue_at(&user("a"), NOW);
    assert_eq!(
        tokens.issue_at(&user("a"), NOW + LIFETIME - REUSE_ABOVE - 1),
        first
    );
    assert_ne!(
        tokens.issue_at(&user("a"), NOW + LIFETIME - REUSE_ABOVE),
        first
    );
    assert_ne!(tokens.issue_at(&user("b"), NOW), first);
    let less = Auth {
        access: access::SIGNED_ID,
        ..user("a")
    };
    assert_ne!(tokens.issue_at(&less, NOW), first);
}

#[test]
fn a_name_is_cut_where_c_cuts_it() {
    let dir = tempfile::tempdir().unwrap();
    let tokens = BearerTokens::open(dir.path(), AGENT, false);
    // 62 bytes and a letter of two
    let name = format!("{}é and more", "x".repeat(62));
    let issued = tokens.issue(&user(&name));
    let auth = tokens.identity(&issued.token.to_string(), NOW).unwrap();
    assert_eq!(auth.user_name, "x".repeat(62));
    assert_eq!(tokens.issue(&user(&name)), issued);
}

#[test]
fn a_changed_file_is_not_a_token() {
    let dir = tempfile::tempdir().unwrap();
    let tokens = BearerTokens::open(dir.path(), AGENT, false);
    let issued = tokens.issue(&user("a"));
    let path = files(dir.path()).remove(0);
    let good = fs::read_to_string(&path).unwrap();
    for (from, to) in [
        ("\"admin\"", "\"manager\""),
        (
            &issued.expires.to_string(),
            &(issued.expires + 1).to_string(),
        ),
        ("\"version\":1,", ""),
    ] {
        let bad = good.replace(from, to);
        assert_ne!(bad, good, "{from}");
        fs::write(&path, bad).unwrap();
        let other = BearerTokens::open(dir.path(), AGENT, false);
        assert!(
            other.identity(&issued.token.to_string(), NOW).is_none(),
            "{from}"
        );
        assert!(!path.exists());
    }
    fs::write(&path, &good).unwrap();
    assert!(
        BearerTokens::open(dir.path(), Uuid::from_u128(1), false)
            .lock()
            .tokens
            .is_empty()
    );
}

/// This file was put in the directory of a C daemon that GCC 14 made, which then answered `/api/v3/me` with this
/// identity. The other signature comes from the same C code compiled with Clang 19, or with GCC at `-O1`; the RPM of
/// Rocky 9 has it too.
#[test]
fn reads_and_writes_what_c_accepts() {
    const TOKEN: Uuid = Uuid::from_u128(0x0c4d5de1_2d8c_4a55_a5dc_93bc36bf1a11);
    const FILE: &str = r#"{"version":1,"host_uuid":"4471bbcc-8981-4a77-837e-c48a5f2abaa4","token":"0c4d5de1-2d8c-4a55-a5dc-93bc36bf1a11","cloud_account_id":"00000000-0000-0000-0000-000000000007","client_name":"José","access":["signed-in","same-space","sensitive-data"],"user_role":"admin","created_s":1798571000,"expires_s":4000000000,"signature":12644393459822878031}"#;
    let dir = tempfile::tempdir().unwrap();
    let tokens = BearerTokens::open(dir.path(), AGENT, false);
    let t = Token {
        account_id: Uuid::from_u128(7),
        client_name: "José".into(),
        access: user("").access,
        role: Role::Admin,
        created: NOW,
        // in 2096: C removes expired tokens
        expires: 4_000_000_000,
    };
    tokens.save(&TOKEN, &t).unwrap();
    let path = files(dir.path()).remove(0);
    assert_eq!(
        path.file_name().unwrap(),
        "0c4d5de1-2d8c-4a55-a5dc-93bc36bf1a11"
    );
    let by_clang = FILE.replace("12644393459822878031", "14072896894964884052");
    let expected = if cfg!(target_os = "freebsd") {
        by_clang.as_str()
    } else {
        FILE
    };
    assert_eq!(fs::read_to_string(&path).unwrap(), expected);
    assert_eq!(tokens.load(&TOKEN), Some(t.clone()));

    for file in [FILE, &by_clang] {
        fs::write(&path, file).unwrap();
        assert_eq!(tokens.load(&TOKEN).as_ref(), Some(&t));
        // new ones are like those that are there
        tokens.save(&TOKEN, &t).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), file);
    }
}
