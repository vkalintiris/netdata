//! Status lines, content types, dates, escaping, URL coding and UUID text forms.

/// The reason phrase C puts after a status code.
#[allow(clippy::match_overlapping_arm)]
pub(crate) fn status_text(code: u16) -> &'static str {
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
    pub(crate) fn for_filename(path: &str) -> ContentType {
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
