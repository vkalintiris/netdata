//! Request parsing. The cases and expected values are those of the C unit tests in
//! `web_client-unittest.c` and `url_unittest.c`.

use nd_http::{
    Acl, Bearer, ContentType, ParseRules, Request, RequestReader, Validation, url_decode,
};
use uuid::Uuid;

fn rules() -> ParseRules<'static> {
    ParseRules {
        respect_do_not_track: false,
        gzip: true,
        tls_available: false,
        bearer: &|_| Bearer::Unknown,
    }
}

fn parse(bytes: &[u8]) -> (Validation, Request) {
    let mut reader = RequestReader::default();
    let mut req = Request::default();
    reader.push(bytes);
    let verdict = reader.validate(&mut req, &rules());
    (verdict, req)
}

#[test]
fn whitespace_around_header_values_does_not_count() {
    let cases = [
        ("X-Forwarded-For: 127.0.0.1\r\nHost: h", "127.0.0.1", "h"),
        ("X-Forwarded-For:\t127.0.0.1\r\nHost:\th", "127.0.0.1", "h"),
        (
            "X-Forwarded-For: \t 127.0.0.1 \t\r\nHost: h  ",
            "127.0.0.1",
            "h",
        ),
        ("X-Forwarded-For:127.0.0.1\r\nHost:h", "127.0.0.1", "h"),
        ("X-Forwarded-For: \t \r\nHost:", "", ""),
    ];
    for (headers, forwarded, host) in cases {
        let (verdict, req) =
            parse(format!("GET /api/v1/info HTTP/1.1\r\n{headers}\r\n\r\n").as_bytes());
        assert_eq!(verdict, Validation::Ok, "{headers:?}");
        assert_eq!(req.forwarded_for, forwarded, "{headers:?}");
        assert_eq!(req.host.as_deref(), Some(host.as_bytes()), "{headers:?}");
    }
}

#[test]
fn the_cookie_of_the_registry_is_read() {
    let (_, req) = parse(
        b"GET /api/v1/registry?action=hello HTTP/1.1\r\n\
          Cookie:\tnetdata_registry_id=b5dd255b-a36c-44ad-a598-115c1e06b964\r\n\r\n",
    );
    assert_eq!(req.registry_cookie, "b5dd255b-a36c-44ad-a598-115c1e06b964");
    assert_eq!(req.path, "/api/v1/registry");
    assert_eq!(req.query, "?action=hello");
}

#[test]
fn the_body_is_moved_and_nothing_behind_it() {
    let head = "POST /a HTTP/1.1\r\nContent-Length: 3\r\n\r\n";
    let mut reader = RequestReader::default();
    let mut req = Request::default();
    reader.push(format!("{head}abcGET /b HTTP/1.1\r\n\r\n").as_bytes());
    assert_eq!(reader.validate(&mut req, &rules()), Validation::Ok);
    assert_eq!(req.body, b"abc");
    // the reader does not keep a second copy
    assert_eq!(reader.len(), head.len());
}

#[test]
fn a_get_is_complete_whatever_comes_behind_it() {
    let (verdict, req) = parse(b"GET /a HTTP/1.1\r\n\r\nGET /b");
    assert_eq!((verdict, req.path.as_str()), (Validation::Ok, "/a"));
}

#[test]
fn malformed_headers_are_refused() {
    let cases: [&str; 16] = [
        "GET /api/v1/info HTTP/1.1\r\nJunk\r\nX-Forwarded-For: 127.0.0.1\r\n\r\n",
        "GET /api/v1/info HTTP/1.1\r\nX-Forwarded-For: 127.0.0.1\r\n continued\r\n\r\n",
        "GET /api/v1/info HTTP/1.1\r\nX-Forwarded-For: 127.0.0.1\r\n\tcontinued\r\n\r\n",
        "GET /api/v1/info HTTP/1.1\r\nHost: h\r\n X-Forwarded-For: 127.0.0.1\r\n\r\n",
        "POST /api/v1/info HTTP/1.1\r\nJunk\r\nContent-Length: 4\r\n\r\ntest",
        "POST /api/v1/info HTTP/1.1\r\nJunk\r\n\r\ntest",
        "PUT /api/v1/info HTTP/1.1\r\nContent-Length: 4\r\n folded\r\n\r\n",
        "GET /api/v1/info HTTP/1.1\r\n: value\r\n\r\n",
        "GET /api/v1/info HTTP/1.1\r\nHost : h\r\n\r\n",
        "GET /api/v1/info HTTP/1.1\r\nHost\t: h\r\n\r\n",
        "GET /api/v1/info HTTP/1.1\r\nX-Forwarded-For: 127.0.0.1\nHost: h\r\n\r\n",
        "GET /api/v1/info HTTP/1.1\r\nX-Forwarded-For: 127.0.0.1\rHost: h\r\n\r\n",
        "GET /api/v1/info HTTP/1.1\r\nX-Forward\ned-For: 127.0.0.1\r\n\r\n",
        "GET /api/v1/info\nSet-Cookie: a=b; Path=/ HTTP/1.1\r\nHost: h\r\n\r\n",
        "GET /api/v1/info HTTP/1.1\nHost: h\r\n\r\n",
        "GET /api/v1/info HTTP/1.1\rHost: h\r\n\r\n",
    ];
    for request in cases {
        let (verdict, _) = parse(request.as_bytes());
        assert_eq!(verdict, Validation::MalformedHeader, "{request:?}");
    }
}

fn two_parts(bytes: &[u8], first: usize) -> (Validation, Validation, Request) {
    let mut reader = RequestReader::default();
    let mut req = Request::default();
    reader.push(&bytes[..first]);
    let a = reader.validate(&mut req, &rules());
    reader.push(&bytes[first..]);
    let b = reader.validate(&mut req, &rules());
    (a, b, req)
}

#[test]
fn malformed_headers_that_arrive_in_parts_are_refused() {
    let get = b"GET /api/v1/info HTTP/1.1\r\nJunk\r\nHost: h\r\n\r\n";
    let (a, b, _) = two_parts(get, 30);
    assert_eq!(
        (a, b),
        (Validation::Incomplete, Validation::MalformedHeader)
    );

    let post = b"POST /api/v1/info HTTP/1.1\r\nContent-Length: 4\r\nHost : h\r\n\r\ntest";
    let headers = post.len() - 4;
    let (a, b, _) = two_parts(&post[..headers], headers - 3);
    assert_eq!(
        (a, b),
        (Validation::Incomplete, Validation::MalformedHeader)
    );
}

#[test]
fn malformed_header_closes_the_connection() {
    let (verdict, req) = parse(
        b"GET /api/v1/info HTTP/1.1\r\nConnection: keep-alive, upgrade\r\nUpgrade: websocket\r\nJunk\r\n\r\n",
    );
    assert_eq!(verdict, Validation::MalformedHeader);
    assert!(!req.keep_alive);
}

#[test]
fn a_post_needs_one_valid_content_length() {
    use ContentType::{Json, TextPlain};
    let cases = [
        (
            "Content-Length: 4\r\nContent-Type: application/json",
            Some(Json),
        ),
        (
            "Content-Length:\t4\r\nContent-Type:\tapplication/json",
            Some(Json),
        ),
        (
            "Content-Length:4\r\nContent-Type:application/json",
            Some(Json),
        ),
        (
            "content-length: 4 \t\r\ncontent-type: application/json; charset=utf-8",
            Some(Json),
        ),
        (
            "X-Orig-Content-Length: 0\r\nX-Content-Type: text/html\r\nContent-Length: 4\r\nContent-Type: application/json",
            Some(Json),
        ),
        (
            "X-Note: Content-Length: 0\r\nContent-Length: 4",
            Some(TextPlain),
        ),
        ("Content-Length: 4\r\nContent-Length: 4", Some(TextPlain)),
        ("Content-Length: 4\r\nContent-Length: 5", None),
        ("Content-Length: 4\r\nContent-Length: x", None),
        ("X-A: b\r\n\r\nContent-Length: 4", None),
        ("Content-Length: 4x", None),
        ("Content-Length:", None),
    ];
    for (headers, expected) in cases {
        let request = format!("POST /api/v1/info HTTP/1.1\r\n{headers}\r\n\r\ntest");
        let (verdict, req) = parse(request.as_bytes());
        match expected {
            Some(content_type) => {
                assert_eq!(verdict, Validation::Ok, "{headers:?}");
                assert_eq!(req.body, b"test");
                assert_eq!(req.body_type, content_type, "{headers:?}");
            }
            None => assert_eq!(verdict, Validation::LengthRequired, "{headers:?}"),
        }
    }
}

#[test]
fn binary_body_is_not_read_as_headers() {
    let post = b"POST /api/v1/info HTTP/1.1\r\nContent-Length: 28\r\n\r\n\0\r\nContent-Length: 2\r\n\r\nxy\0z";
    let (verdict, req) = parse(post);
    assert_eq!(verdict, Validation::Ok);
    assert_eq!(req.body, &post[post.len() - 28..]);
}

#[test]
fn a_post_may_be_split_at_every_byte() {
    let post = b"POST /api/v1/info HTTP/1.1\r\nX-Orig-Content-Length: 0\r\nContent-Length:\t4\r\n\
                 Content-Type:\tapplication/json\r\n\r\ntest";
    for first in 5..post.len() {
        let (a, b, req) = two_parts(post, first);
        assert_eq!((a, b), (Validation::Incomplete, Validation::Ok), "{first}");
        assert_eq!(req.body, b"test");
        assert_eq!(req.body_type, ContentType::Json);
    }
}

#[test]
fn every_method_may_be_split_at_its_first_bytes() {
    for method in ["GET", "PUT", "POST", "DELETE", "STREAM", "OPTIONS"] {
        let length = if matches!(method, "PUT" | "POST") {
            "Content-Length: 0\r\n"
        } else {
            ""
        };
        let request = format!("{method} /api/v1/info HTTP/1.1\r\n{length}\r\n");
        for first in 1..=8.max(method.len() + 1) {
            let (a, b, _) = two_parts(request.as_bytes(), first);
            assert_eq!(
                (a, b),
                (Validation::Incomplete, Validation::Ok),
                "{method} {first}"
            );
        }
        assert_eq!(feed(request.as_bytes(), 1), Validation::Ok, "{method}");
    }
}

#[test]
fn an_unknown_method_is_refused_at_the_first_byte_that_tells() {
    for (request, refused_at) in [("GOT / HTTP/1.1", 2), ("HEAD / HTTP/1.1", 1), ("PUSH /", 3)] {
        let mut reader = RequestReader::default();
        let mut req = Request::default();
        for (n, byte) in request.bytes().enumerate().take(refused_at) {
            reader.push(&[byte]);
            let expected = if n + 1 == refused_at {
                Validation::NotSupported
            } else {
                Validation::Incomplete
            };
            assert_eq!(
                reader.validate(&mut req, &rules()),
                expected,
                "{request} {n}"
            );
        }
    }
}

fn padded(method: &str) -> Vec<u8> {
    let prefix = format!("{method} /api/v1/info HTTP/1.1\r\nX-Pad: ");
    let suffix = "\r\nContent-Length: 4\r\nContent-Type: text/plain\r\n\r\ntest";
    let mut request = prefix.into_bytes();
    request.resize(1024 * 1024 - suffix.len(), b'a');
    request.extend_from_slice(suffix.as_bytes());
    request
}

fn feed(bytes: &[u8], chunk: usize) -> Validation {
    let mut reader = RequestReader::default();
    let mut req = Request::default();
    let mut verdict = Validation::Incomplete;
    for part in bytes.chunks(chunk) {
        assert_eq!(verdict, Validation::Incomplete);
        reader.push(part);
        verdict = reader.validate(&mut req, &rules());
    }
    verdict
}

#[test]
fn a_request_of_a_mebibyte_is_taken() {
    let mut get = b"GET /".to_vec();
    get.resize(1024 * 1024 - 13, b'a');
    get.extend_from_slice(b" HTTP/1.1\r\n\r\n");
    assert_eq!(get.len(), 1024 * 1024);
    assert_eq!(feed(&get, get.len()), Validation::Ok);
    assert_eq!(feed(&get, 8192), Validation::Ok);
    for method in ["POST", "PUT"] {
        assert_eq!(feed(&padded(method), 1024), Validation::Ok, "{method}");
    }
}

#[test]
fn a_target_beyond_a_mebibyte_is_too_long() {
    let mut get = b"GET /".to_vec();
    get.resize(4 + 1024 * 1024, b'a');
    get.extend_from_slice(b" HTTP/1.1\r\n\r\n");
    assert_eq!(parse(&get).0, Validation::UriTooLong);
}

#[test]
fn slow_clients_are_dropped() {
    let mut reader = RequestReader::default();
    let mut req = Request::default();
    reader.push(b"GET ");
    // (1 MiB + 511) / 512 attempts are allowed
    for attempt in 1..=2048 {
        assert_eq!(
            reader.validate(&mut req, &rules()),
            Validation::Incomplete,
            "{attempt}"
        );
    }
    assert_eq!(
        reader.validate(&mut req, &rules()),
        Validation::TooManyReadRetries
    );
}

#[test]
fn unknown_methods_are_not_supported() {
    for request in ["HEAD / HTTP/1.1\r\n\r\n", "get / HTTP/1.1\r\n\r\n", "GE "] {
        assert_eq!(
            parse(request.as_bytes()).0,
            Validation::NotSupported,
            "{request:?}"
        );
    }
}

#[test]
fn where_tls_is_demanded_a_get_is_redirected_and_a_stream_refused() {
    for (request, expected) in [
        ("GET / HTTP/1.1\r\n\r\n", Validation::Redirect),
        (
            "STREAM key=1&hostname=h& HTTP/1.1\r\n\r\n",
            Validation::NotSupported,
        ),
    ] {
        let mut reader = RequestReader::default();
        let mut req = Request::default();
        req.port_acl = Acl::SSL_FORCE;
        reader.push(request.as_bytes());
        let rules = ParseRules {
            tls_available: true,
            ..rules()
        };
        assert_eq!(reader.validate(&mut req, &rules), expected);
    }
}

#[test]
fn x_forwarded_for_counts_only_if_it_starts_with_an_address() {
    let cases = [
        ("203.0.113.7", "203.0.113.7"),
        ("2001:db8::7", "2001:db8::7"),
        ("\t203.0.113.7", "203.0.113.7"),
        ("203.0.113.7, 198.51.100.1", "203.0.113.7"),
        ("203.0.113.7 , 198.51.100.1", "203.0.113.7"),
        ("203.0.113.7,role=admin", "203.0.113.7"),
        ("role=admin", ""),
        ("203.0.113.7 role=admin", ""),
        ("203.0.113.7\" \"x", ""),
        ("unknown", ""),
        ("", ""),
        (",203.0.113.7", ""),
        (" \t, 203.0.113.7", ""),
        ("203.0.113.7:8080", "203.0.113.7"),
        ("203.0.113.7:1, 198.51.100.1:2", "203.0.113.7"),
        ("203.0.113.7:65535", "203.0.113.7"),
        ("[2001:db8::7]:443", "2001:db8::7"),
        ("[2001:db8::7]", "2001:db8::7"),
        (
            "[ffff:ffff:ffff:ffff:ffff:ffff:255.255.255.255]:65535",
            "ffff:ffff:ffff:ffff:ffff:ffff:255.255.255.255",
        ),
        ("2001:db8::7:8080", "2001:db8::7:8080"),
        ("203.0.113.7:", ""),
        ("203.0.113.7:0", ""),
        ("203.0.113.7:65536", ""),
        ("203.0.113.7:080080", ""),
        ("203.0.113.7:80x", ""),
        ("203.0.113.7: 80", ""),
        (":80", ""),
        ("role=admin:80", ""),
        ("[2001:db8::7", ""),
        ("[2001:db8::7]x", ""),
        ("[2001:db8::7]:", ""),
        ("[2001:db8::7]:0", ""),
        ("[]:80", ""),
        ("[203.0.113.7]:80", ""),
        ("[ffff:ffff:ffff:ffff:ffff:ffff:255.255.255.2550]:80", ""),
    ];
    for (header, expected) in cases {
        let request = format!("GET /api/v1/info HTTP/1.1\r\nX-Forwarded-For: {header}\r\n\r\n");
        let (verdict, req) = parse(request.as_bytes());
        assert_eq!(verdict, Validation::Ok);
        assert_eq!(req.forwarded_for, expected, "{header:?}");
    }
}

#[test]
fn a_valid_transaction_id_of_the_client_is_kept() {
    let generated = Uuid::from_u128(1);
    let given = Uuid::parse_str("5a3e7b1c-9d24-4f6a-8b0e-2c71d9f4a6e3").unwrap();
    for (header, replaces) in [
        ("5a3e7b1c-9d24-4f6a-8b0e-2c71d9f4a6e3", true),
        ("5a3e7b1c9d244f6a8b0e2c71d9f4a6e3", true),
        ("00000000-0000-0000-0000-000000000000", false),
        ("00000000000000000000000000000000", false),
        ("not-a-uuid", false),
        ("5a3e7b1c-9d24", false),
        ("", false),
    ] {
        let mut reader = RequestReader::default();
        let mut req = Request::default();
        req.transaction = generated;
        reader.push(format!("GET / HTTP/1.1\r\nX-Transaction-Id: {header}\r\n\r\n").as_bytes());
        assert_eq!(reader.validate(&mut req, &rules()), Validation::Ok);
        assert_eq!(
            req.transaction,
            if replaces { given } else { generated },
            "{header:?}"
        );
    }
}

#[test]
fn urls_are_decoded_and_broken_escapes_refused() {
    for (encoded, decoded) in [
        ("plain", Some("plain")),
        ("a+b", Some("a b")),
        ("%41", Some("A")),
        ("%2Fapi%2f", Some("/api/")),
        ("%C3%A9", Some("\u{e9}")),
        ("%C3xA9", None),
        ("%1g", None),
        ("%zz", None),
        ("%4", None),
        ("%00", None),
        ("%C3%28", None),
        ("%E2%82", None),
        ("%C0%AF", None),
    ] {
        assert_eq!(
            url_decode(encoded.as_bytes()).as_deref(),
            decoded,
            "{encoded}"
        );
    }
}
