// SPDX-License-Identifier: GPL-3.0-or-later
//! The `STREAM` request: how a child writes it, how a parent reads it and decides whether to take the child.

use crate::capabilities::Capabilities;
use crate::conf::ConfLookup;
use crate::number::{str2i, strtol, strtoul};

/// What a child tells about its machine, in the request.
///
/// The `system_os` fields describe the host OS; a parent renames them to `NETDATA_HOST_OS_*`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemInfo {
    pub ml_capable: bool,
    pub ml_enabled: bool,
    pub mc_version: i32,
    pub cloud_provider_type: String,
    pub cloud_instance_type: String,
    pub cloud_instance_region: String,
    pub host_os_name: String,
    pub host_os_id: String,
    pub host_os_id_like: String,
    pub host_os_version: String,
    pub host_os_version_id: String,
    pub host_os_detection: String,
    pub is_k8s_node: String,
    pub kernel_name: String,
    pub kernel_version: String,
    pub architecture: String,
    pub virtualization: String,
    pub virt_detection: String,
    pub container: String,
    pub container_detection: String,
    pub container_os_name: String,
    pub container_os_id: String,
    pub container_os_id_like: String,
    pub container_os_version: String,
    pub container_os_version_id: String,
    pub container_os_detection: String,
    pub host_cores: String,
    pub host_cpu_freq: String,
    pub host_ram_total: String,
    pub host_disk_space: String,
}

impl SystemInfo {
    /// The text parameters in the order they are sent.
    fn parameters(&self) -> [(&'static str, &str); 27] {
        [
            ("NETDATA_INSTANCE_CLOUD_TYPE", &self.cloud_provider_type),
            (
                "NETDATA_INSTANCE_CLOUD_INSTANCE_TYPE",
                &self.cloud_instance_type,
            ),
            (
                "NETDATA_INSTANCE_CLOUD_INSTANCE_REGION",
                &self.cloud_instance_region,
            ),
            ("NETDATA_SYSTEM_OS_NAME", &self.host_os_name),
            ("NETDATA_SYSTEM_OS_ID", &self.host_os_id),
            ("NETDATA_SYSTEM_OS_ID_LIKE", &self.host_os_id_like),
            ("NETDATA_SYSTEM_OS_VERSION", &self.host_os_version),
            ("NETDATA_SYSTEM_OS_VERSION_ID", &self.host_os_version_id),
            ("NETDATA_SYSTEM_OS_DETECTION", &self.host_os_detection),
            ("NETDATA_HOST_IS_K8S_NODE", &self.is_k8s_node),
            ("NETDATA_SYSTEM_KERNEL_NAME", &self.kernel_name),
            ("NETDATA_SYSTEM_KERNEL_VERSION", &self.kernel_version),
            ("NETDATA_SYSTEM_ARCHITECTURE", &self.architecture),
            ("NETDATA_SYSTEM_VIRTUALIZATION", &self.virtualization),
            ("NETDATA_SYSTEM_VIRT_DETECTION", &self.virt_detection),
            ("NETDATA_SYSTEM_CONTAINER", &self.container),
            (
                "NETDATA_SYSTEM_CONTAINER_DETECTION",
                &self.container_detection,
            ),
            ("NETDATA_CONTAINER_OS_NAME", &self.container_os_name),
            ("NETDATA_CONTAINER_OS_ID", &self.container_os_id),
            ("NETDATA_CONTAINER_OS_ID_LIKE", &self.container_os_id_like),
            ("NETDATA_CONTAINER_OS_VERSION", &self.container_os_version),
            (
                "NETDATA_CONTAINER_OS_VERSION_ID",
                &self.container_os_version_id,
            ),
            (
                "NETDATA_CONTAINER_OS_DETECTION",
                &self.container_os_detection,
            ),
            ("NETDATA_SYSTEM_CPU_LOGICAL_CPU_COUNT", &self.host_cores),
            ("NETDATA_SYSTEM_CPU_FREQ", &self.host_cpu_freq),
            ("NETDATA_SYSTEM_TOTAL_RAM", &self.host_ram_total),
            ("NETDATA_SYSTEM_TOTAL_DISK_SIZE", &self.host_disk_space),
        ]
    }
}

/// `url_encode()`.
fn url_encode(out: &mut String, value: &str) {
    for byte in value.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            b' ' => out.push('+'),
            _ => {
                // C shifts a signed char; the mask in to_hex() makes that the same as these two nibbles
                out.push('%');
                for nibble in [byte >> 4, byte & 15] {
                    out.push(char::from_digit(u32::from(nibble), 16).unwrap_or('0'));
                }
            }
        }
    }
}

/// The child's side of the request (`stream_connect`).
#[derive(Clone, Debug, Default)]
pub struct ChildRequest<'a> {
    pub api_key: &'a str,
    pub hostname: &'a str,
    pub registry_hostname: &'a str,
    pub machine_guid: &'a str,
    pub update_every: i32,
    pub os: &'a str,
    pub timezone: &'a str,
    pub abbrev_timezone: &'a str,
    pub utc_offset: i32,
    /// The hops of the data at the parent: ingestion hops of the host, plus one.
    pub hops: i16,
    /// What the child offers; see [`Capabilities::ours`].
    pub capabilities: Capabilities,
    pub program_name: &'a str,
    pub program_version: &'a str,
}

impl ChildRequest<'_> {
    /// The bytes to send.
    pub fn render(&self, system: &SystemInfo) -> String {
        fn param(out: &mut String, name: &str, value: &str) {
            out.push_str(name);
            out.push('=');
            url_encode(out, value);
        }

        let mut out = String::from("STREAM ");
        param(&mut out, "key", self.api_key);
        param(&mut out, "&hostname", self.hostname);
        param(&mut out, "&registry_hostname", self.registry_hostname);
        param(&mut out, "&machine_guid", self.machine_guid);
        out += &format!("&update_every={}", self.update_every);
        param(&mut out, "&os", self.os);
        param(&mut out, "&timezone", self.timezone);
        param(&mut out, "&abbrev_timezone", self.abbrev_timezone);
        out += &format!("&utc_offset={}", self.utc_offset);
        out += &format!("&hops={}", self.hops);
        out += &format!("&ver={}", self.capabilities.bits());
        out += &format!(
            "&ml_capable={}&ml_enabled={}&mc_version={}",
            u8::from(system.ml_capable),
            u8::from(system.ml_enabled),
            system.mc_version
        );
        for (name, value) in system.parameters() {
            out.push('&');
            param(&mut out, name, value);
        }
        param(&mut out, "&NETDATA_PROTOCOL_VERSION", "1.1");
        out += &format!(
            " HTTP/1.1\r\nUser-Agent: {}/{}\r\nAccept: */*\r\n\r\n",
            self.program_name, self.program_version
        );
        out
    }
}

/// A request as a parent reads it (`stream_receiver_accept_connection`). Missing and empty parameters are `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParentRequest {
    pub api_key: Option<String>,
    pub hostname: Option<String>,
    /// The hostname when the child sent none.
    pub registry_hostname: Option<String>,
    pub machine_guid: Option<String>,
    pub os: Option<String>,
    pub timezone: Option<String>,
    pub abbrev_timezone: Option<String>,
    pub utc_offset: i32,
    /// `None` when the child sent none; the parent then keeps its own default.
    pub update_every: Option<i32>,
    /// 1 when the child sent none.
    pub hops: i16,
    /// A `hops` parameter was not a number from 1 to 32767; [`Self::admit`] refuses the child.
    pub invalid_hops: bool,
    /// Already reduced to what both sides have.
    pub capabilities: Capabilities,
    pub ml_capable: Option<i32>,
    pub ml_enabled: Option<i32>,
    pub mc_version: Option<i32>,
    /// The other parameters in the order received, for the system information of the host. The OS names are already
    /// renamed to `NETDATA_HOST_OS_*`.
    pub system_info: Vec<(String, String)>,
    pub program_name: Option<String>,
    pub program_version: Option<String>,
}

/// Why a child is refused. The reply is always [`super::Refusal::NOT_PERMITTED`] with HTTP status 401, so that a
/// stranger learns nothing; the message is for the parent's log.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("rejecting streaming connection; {0}")]
pub struct Rejection(pub &'static str);

/// Whether `guid` is a UUID in one of the two forms the daemon accepts for hosts.
pub fn machine_guid_is_valid(guid: &str) -> bool {
    matches!(guid.len(), 32 | 36) && uuid::Uuid::try_parse(guid).is_ok()
}

impl ParentRequest {
    /// Reads the URL-decoded query of a `STREAM` request line and the `User-Agent` header. `ours` is what the parent
    /// offers.
    pub fn parse(query: &str, user_agent: Option<&str>, ours: Capabilities) -> Self {
        let mut r = Self {
            api_key: None,
            hostname: None,
            registry_hostname: None,
            machine_guid: None,
            os: None,
            timezone: None,
            abbrev_timezone: None,
            utc_offset: 0,
            update_every: None,
            hops: 1,
            invalid_hops: false,
            capabilities: Capabilities::empty(),
            ml_capable: None,
            ml_enabled: None,
            mc_version: None,
            system_info: Vec::new(),
            program_name: None,
            program_version: None,
        };
        let mut capabilities = None;

        for pair in query.split('&') {
            // consecutive separators count as one, before the name and between the name and the value
            let Some((name, value)) = pair.trim_start_matches('=').split_once('=') else {
                continue;
            };
            if value.is_empty() {
                continue;
            }

            let first = |slot: &mut Option<String>| {
                if slot.is_none() {
                    *slot = Some(value.to_string());
                }
            };
            match name {
                "key" => first(&mut r.api_key),
                "hostname" => first(&mut r.hostname),
                "registry_hostname" => first(&mut r.registry_hostname),
                "machine_guid" => first(&mut r.machine_guid),
                "os" => first(&mut r.os),
                "timezone" => first(&mut r.timezone),
                "abbrev_timezone" => first(&mut r.abbrev_timezone),
                "update_every" => r.update_every = Some(strtoul(value) as i32),
                "utc_offset" => r.utc_offset = strtol(value) as i32,
                "hops" => match parse_hops(value) {
                    Some(hops) => r.hops = hops,
                    None => r.invalid_hops = true,
                },
                "ml_capable" => r.ml_capable = Some(str2i(value)),
                "ml_enabled" => r.ml_enabled = Some(str2i(value)),
                "mc_version" => r.mc_version = Some(str2i(value)),
                "ver" if capabilities.is_none() => {
                    capabilities = Some(Capabilities::negotiate(strtoul(value) as i32, ours));
                }
                _ => {
                    if name == "NETDATA_PROTOCOL_VERSION" && capabilities.is_none() {
                        capabilities = Some(Capabilities::negotiate(1, ours));
                    }
                    let name = match name.strip_prefix("NETDATA_SYSTEM_OS_") {
                        Some(
                            rest @ ("NAME" | "ID" | "ID_LIKE" | "VERSION" | "VERSION_ID"
                            | "DETECTION"),
                        ) => {
                            format!("NETDATA_HOST_OS_{rest}")
                        }
                        _ => name.to_string(),
                    };
                    r.system_info.push((name, value.to_string()));
                }
            }
        }

        r.capabilities = capabilities.unwrap_or_else(|| Capabilities::negotiate(0, ours));
        if r.registry_hostname.is_none() {
            r.registry_hostname.clone_from(&r.hostname);
        }
        if let Some(agent) = user_agent.filter(|a| !a.is_empty()) {
            let (name, version) = agent.split_once('/').unwrap_or((agent, ""));
            r.program_name = Some(name.to_string());
            r.program_version = (!version.is_empty()).then(|| version.to_string());
        }
        r
    }

    /// The checks of a request against `stream.conf`, in the order of C. `allowed` matches the client address against
    /// an `allow from` simple pattern (exact mode); it is not asked about a list without patterns.
    /// The patterns know a loopback client as `localhost` (`accept4()` wrapper of `socket.c`), so pass that as
    /// `client_ip`.
    ///
    /// The checks that need the state of the daemon come after: the child is the parent itself or one of its local
    /// vnodes, the rate limit, and a receiver already attached to the host.
    pub fn admit(
        &self,
        conf: &impl ConfLookup,
        client_ip: &str,
        allowed: impl Fn(&str, &str) -> bool,
    ) -> Result<(), Rejection> {
        let reject = |why| Err(Rejection(why));
        let allows = |section| {
            crate::conf::allow_from(conf, section).is_none_or(|list| allowed(list, client_ip))
        };

        if self.invalid_hops {
            return reject("request has an invalid hops value");
        }
        let Some(key) = self.api_key.as_deref() else {
            return reject("request without an API key");
        };
        if self.hostname.is_none() {
            return reject("request without a hostname");
        }
        let Some(guid) = self.machine_guid.as_deref() else {
            return reject("request without a machine UUID");
        };
        if !machine_guid_is_valid(guid) {
            return reject("machine UUID is not a valid UUID");
        }
        if crate::conf::api_key_is_reserved(key) {
            return reject(
                "API key names the [stream] section of stream.conf, which is not an API key",
            );
        }
        if !conf.has_section(key) {
            return reject("API key is not enabled in stream.conf");
        }
        if !crate::conf::section_is_of_type(conf, key, "api") {
            return reject("API key provided is a machine UUID (did you mix them up?)");
        }
        if !crate::conf::section_is_enabled(conf, key, false) {
            return reject("API key is not enabled in stream.conf");
        }
        if !allows(key) {
            return reject("API key is not allowed from this IP");
        }
        if !crate::conf::section_is_of_type(conf, guid, "machine") {
            return reject("machine UUID is an API key (did you mix them up?)");
        }
        if !crate::conf::section_is_enabled(conf, guid, true) {
            return reject("machine UUID is not enabled in stream.conf");
        }
        if !allows(guid) {
            return reject("machine UUID is not allowed from this IP");
        }
        Ok(())
    }
}

/// `stream_receiver_parse_hops()`.
fn parse_hops(value: &str) -> Option<i16> {
    let n = crate::number::scan_integer(value, 0);
    if n.used != value.len() || n.used == 0 || n.negative || n.overflow {
        return None;
    }
    i16::try_from(n.magnitude).ok().filter(|h| *h >= 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conf::ConfSections;

    const GUID: &str = "11111111-2222-3333-4444-555555555555";
    const KEY: &str = "my-key";

    fn ours() -> Capabilities {
        Capabilities::ours(Capabilities::empty())
    }

    // Expected text: the format strings of stream_connect() and rrdhost_system_info_to_url_encode_stream().
    #[test]
    fn render_and_parse() {
        let system = SystemInfo {
            ml_enabled: true,
            host_os_name: "Debian GNU/Linux".into(),
            ..Default::default()
        };
        let request = ChildRequest {
            api_key: KEY,
            hostname: "a b&é",
            registry_hostname: "r",
            machine_guid: GUID,
            update_every: 1,
            os: "linux",
            timezone: "Europe/Athens",
            abbrev_timezone: "EET",
            utc_offset: 7200,
            hops: 1,
            capabilities: ours(),
            program_name: "netdata",
            program_version: "v2",
        };
        let text = request.render(&system);
        assert!(text.starts_with(&format!(
            "STREAM key=my-key&hostname=a+b%26%c3%a9&registry_hostname=r&machine_guid={GUID}&update_every=1&os=linux\
             &timezone=Europe%2fAthens&abbrev_timezone=EET&utc_offset=7200&hops=1&ver={}&ml_capable=0&ml_enabled=1\
             &mc_version=0&NETDATA_INSTANCE_CLOUD_TYPE=&",
            ours().bits()
        )));
        assert!(text.ends_with(
            "&NETDATA_SYSTEM_TOTAL_DISK_SIZE=&NETDATA_PROTOCOL_VERSION=1.1 HTTP/1.1\r\n\
             User-Agent: netdata/v2\r\nAccept: */*\r\n\r\n"
        ));

        let query =
            "key=my-key&hostname=h&ver=4294967295&NETDATA_SYSTEM_OS_NAME=Debian&hops=0x10&&=x&y==z";
        let parsed = ParentRequest::parse(query, Some("netdata/v2.1/x"), ours());
        assert_eq!(parsed.registry_hostname.as_deref(), Some("h"));
        assert_eq!((parsed.hops, parsed.invalid_hops), (16, false));
        assert_eq!(parsed.capabilities, Capabilities::V1);
        assert_eq!(parsed.program_version.as_deref(), Some("v2.1/x"));
        assert_eq!(
            parsed.system_info,
            [
                ("NETDATA_HOST_OS_NAME".into(), "Debian".into()),
                ("y".into(), "=z".into())
            ]
        );
    }

    #[test]
    fn versions_and_hops() {
        let parse = |q: &str| ParentRequest::parse(q, None, ours());
        assert_eq!(parse("").capabilities, Capabilities::V1);
        assert_eq!(
            parse("NETDATA_PROTOCOL_VERSION=1.1&ver=5").capabilities,
            Capabilities::V1
        );
        assert_eq!(
            parse("ver=3&ver=5").capabilities,
            Capabilities::negotiate(3, ours())
        );
        for bad in ["0", "-1", "32768", "1x", "08", " "] {
            assert!(parse(&format!("hops={bad}")).invalid_hops, "{bad}");
        }
        assert_eq!(parse("hops=32767").hops, 32767);
        assert_eq!(parse("hops= +2").hops, 2);
    }

    #[test]
    fn admission() {
        let mut conf = ConfSections::new();
        conf.set(KEY, "enabled", "yes");
        let ask = |conf: &ConfSections, query: &str| {
            ParentRequest::parse(query, None, ours())
                .admit(conf, "10.0.0.1", |pattern, ip| {
                    pattern == "*" || pattern == ip
                })
                .map_err(|r| r.0)
        };
        let query = format!("key={KEY}&hostname=h&machine_guid={GUID}");
        assert_eq!(ask(&conf, &query), Ok(()));
        assert_eq!(
            ask(&conf, "hops=0"),
            Err("request has an invalid hops value")
        );
        assert_eq!(ask(&conf, "hostname=h"), Err("request without an API key"));
        assert_eq!(
            ask(
                &conf,
                "key=stream&hostname=h&machine_guid=11111111222233334444555555555555"
            ),
            Err("API key names the [stream] section of stream.conf, which is not an API key")
        );
        assert_eq!(
            ask(&conf, &format!("key=other&hostname=h&machine_guid={GUID}")),
            Err("API key is not enabled in stream.conf")
        );

        conf.set(KEY, "allow from", "10.0.0.2");
        assert_eq!(
            ask(&conf, &query),
            Err("API key is not allowed from this IP")
        );
        // stream_conf_api_key_allows_client(): no SIMPLE_PATTERN is made of these, so nobody is refused
        for none in ["", "!", "\\", "! \\"] {
            conf.set(KEY, "allow from", none);
            assert_eq!(ask(&conf, &query), Ok(()), "{none:?}");
        }
        conf.set(KEY, "allow from", "*");
        conf.set(GUID, "type", "api");
        assert_eq!(
            ask(&conf, &query),
            Err("machine UUID is an API key (did you mix them up?)")
        );
        conf.set(GUID, "type", "machine");
        conf.set(GUID, "enabled", "no");
        assert_eq!(
            ask(&conf, &query),
            Err("machine UUID is not enabled in stream.conf")
        );
        conf.set(KEY, "type", "");
        assert_eq!(
            ask(&conf, &query),
            Err("API key provided is a machine UUID (did you mix them up?)")
        );
    }
}
