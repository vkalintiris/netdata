// SPDX-License-Identifier: GPL-3.0-or-later
//! What a request may hold, and the codes of its errors.

use super::*;

#[test]
fn errors_name_the_parameter_and_the_position() {
    let store = stored(1);
    let long = |name: &str, message: &str| format!(r#"invalid parameter \"{name}\": {message}"#);
    for (url, code, kind, message) in [
        (
            "query?query=1%2B%2B&time=1",
            400,
            "bad_data",
            long("query", "1:4: parse error: unexpected end of input"),
        ),
        (
            "query?query=&time=1",
            400,
            "bad_data",
            long(
                "query",
                "unknown position: parse error: no expression found in input",
            ),
        ),
        (
            "query?query=1&time=x",
            400,
            "bad_data",
            long(
                "time",
                r#"invalid time value for 'time': cannot parse \"x\" to a valid timestamp"#,
            ),
        ),
        (
            "query_range?query=1&start=x&end=1&step=1",
            400,
            "bad_data",
            long("start", r#"cannot parse \"x\" to a valid timestamp"#),
        ),
        (
            "query_range?query=1&start=2&end=1&step=1",
            400,
            "bad_data",
            long("end", "end timestamp must not be before start time"),
        ),
        (
            "query_range?query=1&start=1&end=2&step=0",
            400,
            "bad_data",
            long(
                "step",
                "zero or negative query resolution step widths are not accepted. Try a positive integer",
            ),
        ),
        (
            "query_range?query=counter_total&start=1&end=2&step=0.0005",
            422,
            "execution",
            "unexpected error: runtime error: integer divide by zero".into(),
        ),
        (
            "query?query=1&limit=-1",
            400,
            "bad_data",
            long("limit", "limit must be non-negative"),
        ),
        (
            "labels?limit=9223372036854775808",
            400,
            "bad_data",
            long(
                "limit",
                r#"strconv.Atoi: parsing \"9223372036854775808\": value out of range"#,
            ),
        ),
        (
            "query_range?query=a[1s]&start=1&end=2&step=1",
            400,
            "bad_data",
            long(
                "query",
                r#"invalid expression type \"range vector\" for range query, must be Scalar or instant Vector"#,
            ),
        ),
        (
            "query?query=1&lookback_delta=x",
            400,
            "bad_data",
            r#"error parsing lookback delta duration: cannot parse \"x\" to a valid duration"#
                .into(),
        ),
        (
            "query?query=1&tier=3",
            400,
            "bad_data",
            long("tier", "expected a configured storage tier index"),
        ),
        (
            "query?query=1&options=relative",
            400,
            "bad_data",
            long(
                "options",
                "unsupported PromQL option; supported value is absolute",
            ),
        ),
        (
            "query?query=1&timeout=0",
            503,
            "timeout",
            "query deadline exceeded".into(),
        ),
        (
            "series",
            400,
            "bad_data",
            "no match[] parameter provided".into(),
        ),
        (
            "series?match[]=a&x=%zz",
            400,
            "bad_data",
            r#"error parsing form values: invalid URL escape \"%zz\""#.into(),
        ),
        (
            r#"series?match[]={a=~".*"}"#,
            400,
            "bad_data",
            long(
                "match[]",
                "match[] must contain at least one non-empty matcher",
            ),
        ),
        (
            r#"labels?match[]={a=~".*"}"#,
            400,
            "bad_data",
            "match[] must contain at least one non-empty matcher".into(),
        ),
        ("label/a/b/values", 404, "not_found", "not found".into()),
        (
            "label//values",
            400,
            "bad_data",
            r#"invalid label name: \"\""#.into(),
        ),
        (
            "metadata?limit=x",
            400,
            "bad_data",
            "limit must be a number".into(),
        ),
    ] {
        assert_eq!(
            get(&store, &format!("/api/v1/{url}")),
            (code, error(kind, &message)),
            "{url}"
        );
    }
}

#[test]
fn a_stopped_request_and_a_failed_read_have_their_own_codes() {
    let mut store = stored(1);
    let url = request("/api/v1/query?query=counter_total&time=2");
    let control = Control::default();
    control.cancellation.cancel();
    assert_eq!(
        answer_with(&store, &url, &control),
        (499, error("canceled", "query cancelled"))
    );
    let late = Control {
        deadline: Some(Instant::now()),
        ..Control::default()
    };
    assert_eq!(
        answer_with(&store, &url, &late),
        (503, error("timeout", "query deadline exceeded"))
    );
    store.provider.series[0].fails = true;
    let (code, body) = answer_with(&store, &url, &Control::default());
    assert_eq!(code, 500);
    assert!(
        body.starts_with(r#"{"status":"error","errorType":"internal","error":""#),
        "{body}"
    );
}

#[test]
fn only_some_endpoints_take_a_post() {
    let store = stored(1);
    for (url, allowed) in [
        ("query?query=1&time=1", true),
        ("labels", true),
        ("label/job/values", false),
        ("metadata", false),
    ] {
        let url = format!("/api/v1/{url}");
        let mut request = request(&url);
        request.method = Method::Post;
        let (code, body) = answer_with(&store, &request, &Control::default());
        if allowed {
            assert_eq!(code, 200, "{url}: {body}");
        } else {
            assert_eq!(
                (code, body),
                (405, error("bad_data", "method not allowed")),
                "{url}"
            );
        }
        request.method = Method::Other;
        assert_eq!(answer_with(&store, &request, &Control::default()).0, 405);
    }
}

fn form(content_type: &str, body: &str, url: &str) -> Form {
    Form::new(&Request {
        method: Method::Post,
        content_type: content_type.as_bytes(),
        body: body.as_bytes(),
        url: url.as_bytes(),
        ..request("/api/v1/query")
    })
}

#[test]
fn form_fields_come_from_the_body_first() {
    let mime = "application/x-www-form-urlencoded";
    let both = form(
        mime,
        "qu%65ry=a%2Bb+c%3Bd&match[]=1",
        "/x?query=url&match%5B%5D=2&step=3",
    );
    assert_eq!(both.value("query"), b"a+b c;d");
    assert_eq!(both.value("step"), b"3");
    assert_eq!(both.all("match[]").collect::<Vec<_>>(), [b"1", b"2"]);
    assert_eq!(both.get("time"), None);
    assert_eq!(both.error, None);
    // A malformed field is dropped, the others stay.
    let bad = form(mime, "query=%2&step=1;2&time=3", "/x?query=%zz");
    assert_eq!(bad.get("query"), None);
    assert_eq!(bad.get("step"), None);
    assert_eq!(bad.value("time"), b"3");
    assert_eq!(
        bad.error.as_deref(),
        Some("invalid semicolon separator in query")
    );
}

#[test]
fn media_types_are_read_as_go_reads_them() {
    for (content_type, used, error) in [
        ("application/x-www-form-urlencoded", true, None),
        (
            " Application/X-WWW-Form-Urlencoded ; charset=utf-8;",
            true,
            None,
        ),
        (r#"application/x-www-form-urlencoded; a="b\"c""#, true, None),
        ("application/x-www-form-urlencoded; a=1; A=1", true, None),
        // Go's lower case makes ASCII letters of these two.
        ("APPL\u{130}CATION/X-WWW-FORM-URLENCODED", true, None),
        ("\u{212a}", false, None),
        ("application/json", false, None),
        ("", false, None),
        (
            "application/x-www-form-urlencoded; a",
            true,
            Some("mime: invalid media parameter"),
        ),
        (
            "application/x-www-form-urlencoded; a=1; A=2",
            false,
            Some("mime: duplicate parameter name"),
        ),
        ("/x", false, Some("mime: no media type")),
        ("a b", false, Some("mime: expected slash after first token")),
        ("a/", false, Some("mime: expected token after slash")),
        (
            "a/b c",
            false,
            Some("mime: unexpected content after media subtype"),
        ),
    ] {
        let form = form(content_type, "query=1", "/x");
        assert_eq!(form.get("query").is_some(), used, "{content_type}");
        assert_eq!(form.error.as_deref(), error, "{content_type}");
    }
}

#[test]
fn label_names_in_paths_are_unescaped_twice() {
    for (path, expected) in [
        ("job", Some("job")),
        ("a%2fb", Some("a/b")),
        ("a+b", Some("a+b")),
        ("U__a_2e_b__c", Some("a.b_c")),
        // Not a valid escaped name, so it is a name as it is.
        ("U__a_zz_b", Some("U__a_zz_b")),
        ("U__a_d800_", Some("U__a_d800_")),
        ("%ff", None),
        ("%f", None),
    ] {
        let url = format!("/api/v1/label/{path}/values?limit=1");
        assert_eq!(
            form::label_name(url.as_bytes()).ok().as_deref(),
            expected.map(str::as_bytes),
            "{path}"
        );
    }
}

#[test]
fn the_earlier_of_two_deadlines_counts() {
    let deadline = |url: &str, caller| {
        let form = Form::new(&request(url));
        super::deadline(&form, caller).unwrap().unwrap()
    };
    let now = Instant::now();
    let soon = now + Duration::from_secs(5);
    assert!(deadline("/api/v1/query", None) > now + Duration::from_secs(100));
    assert_eq!(deadline("/api/v1/query", Some(soon)), soon);
    assert_eq!(deadline("/api/v1/query?timeout=1h", Some(soon)), soon);
    assert!(deadline("/api/v1/query?timeout=1s", Some(soon)) < soon);
    // A step without its own limit gets the one of Prometheus.
    assert!(deadline("/api/v1/query?timeout=1h", None) > now + Duration::from_secs(3000));
}

#[test]
fn a_failed_query_reports_what_it_used() {
    let mut store = stored(1);
    store.provider.series[0].fails = true;
    let (code, body) = get(&store, "/api/v1/query?query=counter_total&time=2&stats=all");
    assert_eq!(code, 500);
    assert!(
        body.contains(
            r#"","stats":{"available":true,"netdata":{"snapshot":"execution-report","samplesRead":0,"#
        ) && body.ends_with("}}}}"),
        "{body}"
    );
}
