//! Status lines, content types, dates, escaping, URL coding and UUID text forms.

use uuid::Uuid;

/// The reason phrase C puts after a status code.
#[allow(clippy::match_overlapping_arm)]
pub fn status_text(code: u16) -> &'static str {
    match code {
        100 => "Continue",
        101 => "Switching Protocols",
        102 => "Processing",
        103 => "Early Hints",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        203 => "Non-Authoritative Information",
        204 => "No Content",
        205 => "Reset Content",
        206 => "Partial Content",
        207 => "Multi-Status",
        208 => "Already Reported",
        226 => "IM Used",
        300 => "Multiple Choices",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        305 => "Use Proxy",
        306 => "Switch Proxy",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        402 => "Payment Required",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        407 => "Proxy Authentication Required",
        408 => "Request Timeout",
        409 => "Conflict",
        410 => "Gone",
        411 => "Length Required",
        412 => "Precondition Failed",
        413 => "Payload Too Large",
        414 => "URI Too Long",
        415 => "Unsupported Media Type",
        416 => "Range Not Satisfiable",
        417 => "Expectation Failed",
        418 => "I'm a teapot",
        421 => "Misdirected Request",
        422 => "Unprocessable Entity",
        423 => "Locked",
        424 => "Failed Dependency",
        425 => "Too Early",
        426 => "Upgrade Required",
        428 => "Precondition Required",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        451 => "Unavailable For Legal Reasons",
        499 => "Client Closed Request",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        505 => "HTTP Version Not Supported",
        506 => "Variant Also Negotiates",
        507 => "Insufficient Storage",
        508 => "Loop Detected",
        510 => "Not Extended",
        511 => "Network Authentication Required",
        100..200 => "Informational",
        200..300 => "Successful",
        300..400 => "Redirection",
        400..500 => "Client Error",
        500..600 => "Server Error",
        _ => "Undefined Error",
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ContentType {
    Json,
    #[default]
    TextPlain,
    EventStream,
    Html,
    Css,
    TextYaml,
    ApplicationYaml,
    TextXml,
    Xsl,
    ApplicationXml,
    Javascript,
    OctetStream,
    Svg,
    Truetype,
    Opentype,
    Woff,
    Woff2,
    MsFontObject,
    Png,
    Jpeg,
    Gif,
    Icon,
    Bmp,
    Icns,
    Mpeg,
    Ogg,
    Mp4,
    Pdf,
    Zip,
    Wasm,
    Prometheus,
}

const CONTENT_TYPES: [(&str, ContentType); 37] = {
    use ContentType::*;
    [
        ("application/json", Json),
        ("text/plain", TextPlain),
        ("text/event-stream", EventStream),
        ("text/html", Html),
        ("text/css", Css),
        ("text/yaml", TextYaml),
        ("application/yaml", ApplicationYaml),
        ("text/xml", TextXml),
        ("text/xsl", Xsl),
        ("application/xml", ApplicationXml),
        ("application/javascript", Javascript),
        ("application/octet-stream", OctetStream),
        ("image/svg+xml", Svg),
        ("application/x-font-truetype", Truetype),
        ("application/x-font-opentype", Opentype),
        ("application/font-woff", Woff),
        ("application/font-woff2", Woff2),
        ("application/vnd.ms-fontobject", MsFontObject),
        ("image/png", Png),
        ("image/jpeg", Jpeg),
        ("image/gif", Gif),
        ("image/x-icon", Icon),
        ("image/bmp", Bmp),
        ("image/icns", Icns),
        ("audio/mpeg", Mpeg),
        ("audio/ogg", Ogg),
        ("video/mp4", Mp4),
        ("application/pdf", Pdf),
        ("application/zip", Zip),
        ("application/wasm", Wasm),
        // accepted on input only
        ("prometheus", Prometheus),
        ("text", TextPlain),
        ("txt", TextPlain),
        ("json", Json),
        ("html", Html),
        ("xml", ApplicationXml),
        ("text/plain", Prometheus),
    ]
};

impl ContentType {
    /// Anything unknown is plain text.
    pub fn from_name(name: &str) -> ContentType {
        CONTENT_TYPES
            .iter()
            .find(|(n, _)| *n == name)
            .map_or(ContentType::TextPlain, |(_, t)| *t)
    }

    /// The value of the `Content-Type` header.
    pub fn header_value(self) -> String {
        use ContentType::*;
        if self == Prometheus {
            return "text/plain; charset=utf-8; version=0.0.4".into();
        }
        let name = CONTENT_TYPES
            .iter()
            .find(|(_, t)| *t == self)
            .map_or("text/plain", |(n, _)| *n);
        match self {
            Json | TextPlain | EventStream | Html | Css | TextYaml | ApplicationYaml | TextXml
            | Xsl | ApplicationXml | Javascript => format!("{name}; charset=utf-8"),
            _ => name.into(),
        }
    }

    /// By the extension after the last dot of a path.
    pub fn for_filename(path: &str) -> ContentType {
        use ContentType::*;
        match path.rsplit_once('.').map(|(_, e)| e) {
            Some("html") => Html,
            Some("js") => Javascript,
            Some("css") => Css,
            Some("xml") => TextXml,
            Some("xsl") => Xsl,
            Some("txt") => TextPlain,
            Some("svg") => Svg,
            Some("ttf") => Truetype,
            Some("otf") => Opentype,
            Some("woff2") => Woff2,
            Some("woff") => Woff,
            Some("eot") => MsFontObject,
            Some("png") => Png,
            Some("jpg" | "jpeg") => Jpeg,
            Some("gif") => Gif,
            Some("bmp") => Bmp,
            Some("ico") => Icon,
            Some("icns") => Icns,
            Some("wasm") => Wasm,
            _ => OctetStream,
        }
    }
}

/// `Thu, 01 Jan 1970 00:00:00 GMT`.
pub fn rfc7231_date(epoch: i64) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let days = epoch.div_euclid(86_400);
    let secs = epoch.rem_euclid(86_400);
    // civil date from the day number, counting years from March
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{}, {day:02} {} {year:04} {:02}:{:02}:{:02} GMT",
        DAYS[(days + 4).rem_euclid(7) as usize],
        MONTHS[(month - 1) as usize],
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

pub fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '/' => out.push_str("&#x2F;"),
            '\'' => out.push_str("&#x27;"),
            c => out.push(c),
        }
    }
    out
}

/// Percent-encodes everything but letters, digits and `-_.~`; a space becomes `+`.
pub fn url_encode(s: &[u8]) -> String {
    let mut out = String::with_capacity(s.len());
    for &c in s {
        match c {
            b' ' => out.push('+'),
            c if c.is_ascii_alphanumeric() || b"-_.~".contains(&c) => out.push(c as char),
            c => out.push_str(&format!("%{c:02x}")),
        }
    }
    out
}

fn hex(c: u8) -> Option<u8> {
    (c as char).to_digit(16).map(|d| d as u8)
}

fn escaped_byte(s: &[u8]) -> Option<u8> {
    match s {
        [b'%', h, l, ..] => Some(hex(*h)? << 4 | hex(*l)?),
        _ => None,
    }
}

/// Decodes a URL with the rules of C: `+` is a space, escaped ASCII must be printable, escaped
/// bytes above ASCII must form complete sequences and the result must be valid UTF-8.
pub fn url_decode(s: &[u8]) -> Option<String> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        match s[i] {
            b'%' => {
                let first = escaped_byte(&s[i..])?;
                i += 3;
                if first < 0x80 {
                    if !(0x20..0x7f).contains(&first) {
                        return None;
                    }
                    out.push(first);
                    continue;
                }
                if first & 0xc0 != 0xc0 {
                    return None;
                }
                let len = first.leading_ones() as usize;
                if len > 4 {
                    return None;
                }
                out.push(first);
                for _ in 1..len {
                    let next = escaped_byte(&s[i..])?;
                    if next & 0xc0 != 0x80 {
                        return None;
                    }
                    out.push(next);
                    i += 3;
                }
            }
            c => {
                out.push(if c == b'+' { b' ' } else { c });
                i += 1;
            }
        }
    }
    let out = String::from_utf8(out).ok()?;
    // C also refuses the two non-characters of the basic plane
    (!out.contains(['\u{fffe}', '\u{ffff}'])).then_some(out)
}

/// 32 hex digits, with no hyphens or exactly four; anything after the sixteenth byte is ignored.
pub fn uuid_parse_flexi(s: &[u8]) -> Option<Uuid> {
    let mut bytes = [0u8; 16];
    let (mut i, mut n, mut hyphens) = (0, 0, 0);
    while i < s.len() && n < 16 {
        if s[i] == b'-' {
            i += 1;
            hyphens += 1;
            if hyphens > 4 {
                return None;
            }
        }
        let high = hex(*s.get(i)?)?;
        let low = hex(*s.get(i + 1)?)?;
        bytes[n] = high << 4 | low;
        n += 1;
        i += 2;
    }
    (n == 16 && (hyphens == 0 || hyphens == 4)).then(|| Uuid::from_bytes(bytes))
}
