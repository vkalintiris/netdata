//! Access lists, the resulting ACL bits and the identity of a request.

use std::net::SocketAddr;
use std::ops::{BitAnd, BitOr, BitOrAssign};

use uuid::Uuid;

use crate::pattern::AccessPattern;

/// What a connection may reach, as the C `HTTP_ACL` bits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Acl(pub u32);

impl Acl {
    pub const NONE: Acl = Acl(0);
    pub const API: Acl = Acl(1 << 1);
    pub(crate) const API_UDP: Acl = Acl(1 << 2);
    pub(crate) const API_UNIX: Acl = Acl(1 << 3);
    pub const ACLK: Acl = Acl(1 << 5);
    pub const METRICS: Acl = Acl(1 << 10);
    pub const FUNCTIONS: Acl = Acl(1 << 11);
    pub const NODES: Acl = Acl(1 << 12);
    pub const ALERTS: Acl = Acl(1 << 13);
    pub const DYNCFG: Acl = Acl(1 << 14);
    pub const REGISTRY: Acl = Acl(1 << 15);
    pub const BADGES: Acl = Acl(1 << 16);
    pub const MANAGEMENT: Acl = Acl(1 << 17);
    pub(crate) const STREAMING: Acl = Acl(1 << 18);
    pub(crate) const NETDATACONF: Acl = Acl(1 << 19);
    pub(crate) const MCP: Acl = Acl(1 << 20);
    pub(crate) const SSL_OPTIONAL: Acl = Acl(1 << 28);
    pub const SSL_FORCE: Acl = Acl(1 << 29);
    pub(crate) const SSL_DEFAULT: Acl = Acl(1 << 30);

    pub const DASHBOARD: Acl =
        Acl(Self::METRICS.0 | Self::FUNCTIONS.0 | Self::NODES.0 | Self::ALERTS.0 | Self::DYNCFG.0);
    pub(crate) const TRANSPORTS: Acl =
        Acl(Self::API.0 | Self::API_UDP.0 | Self::API_UNIX.0 | Self::ACLK.0);
    pub const ALL_FEATURES: Acl = Acl(Self::DASHBOARD.0
        | Self::REGISTRY.0
        | Self::BADGES.0
        | Self::MANAGEMENT.0
        | Self::STREAMING.0
        | Self::NETDATACONF.0
        | Self::MCP.0);

    /// All the bits of `group` are present.
    pub fn contains(self, group: Acl) -> bool {
        self.0 & group.0 == group.0
    }

    pub(crate) fn intersects(self, other: Acl) -> bool {
        self.0 & other.0 != 0
    }
}

impl BitOr for Acl {
    type Output = Acl;
    fn bitor(self, rhs: Acl) -> Acl {
        Acl(self.0 | rhs.0)
    }
}

impl BitOrAssign for Acl {
    fn bitor_assign(&mut self, rhs: Acl) {
        self.0 |= rhs.0;
    }
}

impl BitAnd for Acl {
    type Output = Acl;
    fn bitand(self, rhs: Acl) -> Acl {
        Acl(self.0 & rhs.0)
    }
}

/// Permission bits of a user, as the C `HTTP_ACCESS`.
pub mod access {
    pub(crate) const NONE: u32 = 0;
    pub const SIGNED_ID: u32 = 1 << 0;
    pub const ANONYMOUS_DATA: u32 = 1 << 3;
    pub const ALL: u32 = 0x7ff;
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Role {
    #[default]
    None,
    Admin,
    Manager,
    Troubleshooter,
    Observer,
    Member,
    Billing,
    Any,
}

const ROLE_NAMES: [(&str, Role); 11] = [
    ("none", Role::None),
    ("admin", Role::Admin),
    ("manager", Role::Manager),
    ("troubleshooter", Role::Troubleshooter),
    ("observer", Role::Observer),
    ("member", Role::Member),
    ("billing", Role::Billing),
    ("any", Role::Any),
    ("members", Role::Member),
    ("admins", Role::Admin),
    ("all", Role::Any),
];

impl Role {
    /// An empty name is a member; an unknown one has no role. C compares exactly.
    pub fn from_name(name: &str) -> Role {
        if name.is_empty() {
            return Role::Member;
        }
        ROLE_NAMES
            .iter()
            .find(|(n, _)| *n == name)
            .map_or(Role::None, |(_, r)| *r)
    }

    pub fn name(self) -> &'static str {
        ROLE_NAMES[self as usize].0
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AuthMethod {
    #[default]
    None,
    Cloud,
    Bearer,
    God,
}

/// Who is asking.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Auth {
    pub method: AuthMethod,
    pub role: Role,
    pub access: u32,
    pub user_name: String,
    pub account_id: Uuid,
}

impl Auth {
    /// An endpoint is allowed when the user has all of its permission bits.
    pub fn permits(&self, endpoint_access: u32) -> bool {
        self.access & endpoint_access == endpoint_access
    }
}

/// The `[web] allow ... from` lists. The defaults are those of netdata.conf.
#[derive(Debug, Clone)]
pub struct AccessLists {
    pub connections: AccessPattern,
    pub dashboard: AccessPattern,
    pub registry: AccessPattern,
    pub badges: AccessPattern,
    pub management: AccessPattern,
    pub streaming: AccessPattern,
    pub mcp: AccessPattern,
    pub netdata_conf: AccessPattern,
}

pub(crate) const DEFAULT_NETDATA_CONF_FROM: &str = "localhost fd* 10.* 192.168.* 172.16.* 172.17.* \
     172.18.* 172.19.* 172.20.* 172.21.* 172.22.* 172.23.* 172.24.* 172.25.* 172.26.* 172.27.* \
     172.28.* 172.29.* 172.30.* 172.31.* UNKNOWN";

impl Default for AccessLists {
    fn default() -> Self {
        let h = |list| AccessPattern::new(list, "heuristic");
        Self {
            connections: h("localhost *"),
            dashboard: h("localhost *"),
            registry: h("*"),
            badges: h("*"),
            management: h("localhost"),
            streaming: h("*"),
            mcp: h("localhost *"),
            netdata_conf: AccessPattern::new(DEFAULT_NETDATA_CONF_FROM, "no"),
        }
    }
}

impl AccessLists {
    /// Whether a list has to look up the name of this address, which may take long.
    pub(crate) fn need_name(&self, ip: &str) -> bool {
        [
            &self.connections,
            &self.dashboard,
            &self.registry,
            &self.badges,
            &self.management,
            &self.streaming,
            &self.mcp,
            &self.netdata_conf,
        ]
        .iter()
        .any(|list| list.needs_name(ip))
    }

    /// The ACL of a connection accepted on a port that offers `port_acl`.
    pub(crate) fn connection_acl(
        &self,
        port_acl: Acl,
        peer: Option<SocketAddr>,
        ip: &str,
        host: &mut String,
    ) -> Acl {
        let mut acl = Acl::TRANSPORTS;
        if !port_acl.intersects(Acl::ACLK) {
            let lists = [
                (&self.dashboard, Acl::DASHBOARD),
                (&self.registry, Acl::REGISTRY),
                (&self.badges, Acl::BADGES),
                (&self.management, Acl::MANAGEMENT),
                (&self.streaming, Acl::STREAMING),
                (&self.mcp, Acl::MCP),
                (&self.netdata_conf, Acl::NETDATACONF),
            ];
            for (list, bits) in lists {
                if list.allows(peer, ip, host) {
                    acl |= bits;
                }
            }
        }
        acl & port_acl
    }
}
