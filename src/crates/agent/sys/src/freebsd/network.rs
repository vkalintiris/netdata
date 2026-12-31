// SPDX-License-Identifier: GPL-3.0-or-later
//! Network interfaces and the rules of `ipfw`.

use std::{
    borrow::Cow,
    ffi::CStr,
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    ptr,
};

use super::sysctl::{self, kernel_structures, structures_in};

/// Whether there is a link: a cable, a carrier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    Unknown,
    Down,
    Up,
}

/// The state and the counters of an interface, or the counters of one of its addresses.
#[derive(Clone, Copy, Debug)]
pub struct Counters {
    pub link: Link,
    pub mtu: u32,
    /// Bits per second; zero when unknown.
    pub baudrate: u64,
    pub received_bytes: u64,
    pub sent_bytes: u64,
    pub received_packets: u64,
    pub sent_packets: u64,
    pub received_multicast: u64,
    pub sent_multicast: u64,
    pub input_errors: u64,
    pub output_errors: u64,
    pub collisions: u64,
    pub input_drops: u64,
    pub output_drops: u64,
}

/// What `getifaddrs()` lists: each interface once as a link, and then each of its addresses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Link,
    Ipv4,
    Ipv6,
}

pub struct Entry<'a> {
    pub name: Cow<'a, str>,
    pub family: Family,
    /// `IFF_UP`: the administrator wants it to work.
    pub is_up: bool,
    pub counters: Counters,
}

// the layout of releases 14 and 15
const _: () = assert!(size_of::<libc::if_data>() == 152);

fn counters(data: &libc::if_data) -> Counters {
    // LINK_STATE_DOWN and LINK_STATE_UP of `net/if.h`
    let link = match data.ifi_link_state {
        1 => Link::Down,
        2 => Link::Up,
        _ => Link::Unknown,
    };
    Counters {
        link,
        mtu: data.ifi_mtu,
        baudrate: data.ifi_baudrate,
        received_bytes: data.ifi_ibytes,
        sent_bytes: data.ifi_obytes,
        received_packets: data.ifi_ipackets,
        sent_packets: data.ifi_opackets,
        received_multicast: data.ifi_imcasts,
        sent_multicast: data.ifi_omcasts,
        input_errors: data.ifi_ierrors,
        output_errors: data.ifi_oerrors,
        collisions: data.ifi_collisions,
        input_drops: data.ifi_iqdrops,
        output_drops: data.ifi_oqdrops,
    }
}

/// The list of `getifaddrs()`, freed when dropped.
struct List(*mut libc::ifaddrs);

impl Drop for List {
    fn drop(&mut self) {
        // SAFETY: the list came from getifaddrs() and nothing of it is kept
        unsafe { libc::freeifaddrs(self.0) };
    }
}

/// Gives every entry that has counters to `each`.
pub fn interfaces(mut each: impl FnMut(&Entry<'_>)) -> io::Result<()> {
    let mut first = ptr::null_mut();
    // SAFETY: the call writes the head of a new list
    if unsafe { libc::getifaddrs(&mut first) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let list = List(first);
    let mut at = list.0;
    // SAFETY: each pointer is null or an entry of the list, which lives as long as `list`
    while let Some(entry) = unsafe { at.as_ref() } {
        at = entry.ifa_next;
        // SAFETY: an address, when there is one, begins with its length and family
        let Some(address) = (unsafe { entry.ifa_addr.as_ref() }) else {
            continue;
        };
        let family = match i32::from(address.sa_family) {
            libc::AF_LINK => Family::Link,
            libc::AF_INET => Family::Ipv4,
            libc::AF_INET6 => Family::Ipv6,
            _ => continue,
        };
        if entry.ifa_data.is_null() {
            continue;
        }
        // SAFETY: for these families the data is a `struct if_data`; its alignment does not matter here
        let data = unsafe { ptr::read_unaligned(entry.ifa_data.cast::<libc::if_data>()) };
        // SAFETY: the name of an entry is a string that ends in zero
        let name = unsafe { CStr::from_ptr(entry.ifa_name) };
        each(&Entry {
            name: name.to_string_lossy(),
            family,
            is_up: entry.ifa_flags & libc::IFF_UP.cast_unsigned() != 0,
            counters: counters(&data),
        });
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Duplex {
    Unknown,
    Half,
    Full,
}

/// A socket that answers about the media of interfaces.
pub struct Media(OwnedFd);

// of `net/if_media.h`
const IFM_AVALID: i32 = 0x1;
const IFM_ACTIVE: i32 = 0x2;
const IFM_NMASK: i32 = 0xe0;
const IFM_ETHER: i32 = 0x20;
const IFM_FDX: i32 = 0x0010_0000;
const IFM_HDX: i32 = 0x0020_0000;

fn socket(kind: libc::c_int, protocol: libc::c_int) -> io::Result<OwnedFd> {
    // SAFETY: no pointers
    let fd = unsafe { libc::socket(libc::AF_INET, kind | libc::SOCK_CLOEXEC, protocol) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new descriptor that nobody else has
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn duplex_of(active: i32) -> Duplex {
    if active & IFM_NMASK != IFM_ETHER {
        Duplex::Unknown
    } else if active & IFM_FDX != 0 {
        Duplex::Full
    } else if active & IFM_HDX != 0 {
        Duplex::Half
    } else {
        Duplex::Unknown
    }
}

impl Media {
    pub fn open() -> io::Result<Self> {
        socket(libc::SOCK_DGRAM, 0).map(Self)
    }

    /// The duplex mode of an interface that has a working link; None without one, or without media at all.
    pub fn active(&self, name: &str) -> Option<Duplex> {
        // SAFETY: numbers, a name and a null pointer are valid as zeros
        let mut request: libc::ifmediareq = unsafe { std::mem::zeroed() };
        // the last byte stays zero
        let room = request.ifm_name.len() - 1;
        for (to, from) in request.ifm_name.iter_mut().take(room).zip(name.bytes()) {
            *to = libc::c_char::from_ne_bytes([from]);
        }
        let get = libc::_IOWR::<libc::ifmediareq>(libc::c_ulong::from(b'i'), 56);
        // SAFETY: SIOCGIFMEDIA fills this structure; with no room for a list it writes nothing else
        let result = unsafe { libc::ioctl(self.0.as_raw_fd(), get, &mut request) };
        let working = IFM_AVALID | IFM_ACTIVE;
        (result == 0 && request.ifm_status & working == working)
            .then(|| duplex_of(request.ifm_active))
    }
}

/// A rule of `ipfw` with its counters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rule {
    pub number: u32,
    /// Tells rules of one number apart.
    pub id: u32,
    pub packets: u64,
    pub bytes: u64,
}

/// A state that a rule made for a connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    pub rule: u32,
    pub expired: bool,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Configuration {
    /// The bytes of the whole configuration, and of them those of the states.
    pub size: usize,
    pub states_size: usize,
    pub rules: Vec<Rule>,
    pub states: Vec<State>,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Tlv {
    kind: u16,
    flags: u16,
    length: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ListHeader {
    head: Tlv,
    count: u32,
    object_size: u16,
    version: u8,
    flags: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ConfigurationHeader {
    opcode: u16,
    version: u16,
    reserved: [u16; 2],
    set_mask: u32,
    spare: u32,
    flags: u32,
    size: u32,
    start_rule: u32,
    end_rule: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RuleCounters {
    size: u16,
    flags: u8,
    spare: u8,
    timestamp: u32,
    packets: u64,
    bytes: u64,
}

/// The beginning of `struct ip_fw_rule`; instructions follow.
#[repr(C)]
#[derive(Clone, Copy)]
struct RuleHeader {
    action_offset: u16,
    command_length: u16,
    spare: u16,
    set: u8,
    flags: u8,
    number: u32,
    id: u32,
}

kernel_structures!(
    Tlv,
    ListHeader,
    ConfigurationHeader,
    RuleCounters,
    RuleHeader
);

const _: () = assert!(size_of::<ConfigurationHeader>() == 32);
const _: () = assert!(size_of::<ListHeader>() == 16);
const _: () = assert!(size_of::<RuleCounters>() == 24);
const _: () = assert!(size_of::<RuleHeader>() == 16);

// of `netinet/ip_fw.h`
const IP_FW3: libc::c_int = 48;
const IP_FW_XGET: u16 = 97;
const GET_ALL: u32 = 0x01 | 0x02 | 0x04;
const TABLE_NAMES: u16 = 2;
const RULES: u16 = 3;
const STATES: u16 = 4;
const STATE: u16 = 6;

/// `ipfw_obj_dyntlv`: release 15 has another structure of a state than 14, and they differ in size.
struct StateLayout {
    length: usize,
    rule: usize,
    /// Release 14 passes the number of the rule in the low bytes of a pointer.
    rule_is_wide: bool,
    expire: usize,
}

const STATE_LAYOUTS: [StateLayout; 2] = [
    StateLayout {
        length: 136,
        rule: 16,
        rule_is_wide: false,
        expire: 104,
    },
    StateLayout {
        length: 112,
        rule: 72,
        rule_is_wide: true,
        expire: 68,
    },
];

fn first<T: sysctl::KernelStructure>(bytes: &[u8]) -> Option<T> {
    structures_in(bytes).next()
}

fn unexpected(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("ipfw: {what}"))
}

/// The next part that begins with a header of its kind and length, and what follows it.
fn part(bytes: &[u8]) -> Option<(Tlv, &[u8], &[u8])> {
    let head: Tlv = first(bytes)?;
    let length = usize::try_from(head.length).ok()?;
    if length < size_of::<Tlv>() {
        return None;
    }
    let (part, rest) = bytes.split_at_checked(length)?;
    Some((head, part, rest))
}

fn rule(entry: &[u8]) -> Option<Rule> {
    let body = entry.get(size_of::<Tlv>()..)?;
    let counters: RuleCounters = first(body)?;
    let header: RuleHeader = first(body.get(usize::from(counters.size)..)?)?;
    Some(Rule {
        number: header.number,
        id: header.id,
        packets: counters.packets,
        bytes: counters.bytes,
    })
}

fn state(entry: &[u8]) -> Option<State> {
    let layout = STATE_LAYOUTS.iter().find(|l| l.length == entry.len())?;
    let at = entry.get(layout.rule..)?;
    let number = if layout.rule_is_wide {
        first::<u32>(at)?
    } else {
        u16::from_ne_bytes(*at.first_chunk()?).into()
    };
    let expire: u32 = first(entry.get(layout.expire..)?)?;
    Some(State {
        rule: number,
        expired: expire == 0,
    })
}

fn states(mut entries: &[u8]) -> io::Result<Vec<State>> {
    let mut all = Vec::new();
    while let Some((head, entry, next)) = part(entries) {
        if head.kind != STATE {
            break;
        }
        all.push(state(entry).ok_or_else(|| unexpected("a state of unknown size"))?);
        entries = next;
    }
    Ok(all)
}

fn parse(value: &[u8]) -> io::Result<Configuration> {
    let header: ConfigurationHeader = first(value).ok_or_else(|| unexpected("no header"))?;
    let mut rest = value.get(size_of::<ConfigurationHeader>()..).unwrap_or(&[]);
    let mut all = Configuration {
        size: value.len(),
        ..Configuration::default()
    };
    if header.flags & GET_ALL == 0 {
        return Ok(all);
    }
    while let Some(head) = first::<Tlv>(rest) {
        let header = size_of::<ListHeader>();
        // the list of states comes last, and its own header does not give its length
        if head.kind == STATES {
            let entries = rest.get(header..).unwrap_or(&[]);
            // a list without states counts as none of the bytes
            if !entries.is_empty() {
                all.states_size = rest.len();
            }
            all.states = states(entries)?;
            break;
        }
        let (_, list, after) = part(rest).ok_or_else(|| unexpected("a cut list"))?;
        match head.kind {
            TABLE_NAMES => {}
            RULES => {
                let count = first::<ListHeader>(list).map_or(0, |list| list.count);
                let mut entries = list.get(header..).unwrap_or(&[]);
                for _ in 0..count {
                    let (_, entry, next) = part(entries).ok_or_else(|| unexpected("a cut rule"))?;
                    let rule = rule(entry).ok_or_else(|| unexpected("a short rule"))?;
                    all.rules.push(rule);
                    entries = next;
                }
            }
            _ => return Err(unexpected("an unknown list")),
        }
        rest = after;
    }
    Ok(all)
}

/// The socket over which `ipfw` is asked. Only root may open it.
pub struct Ipfw {
    socket: OwnedFd,
    /// The version of the request: release 15 numbers rules with 32 bits and calls that version 1.
    version: u16,
    buffer: Vec<u8>,
}

impl Ipfw {
    pub fn open() -> io::Result<Self> {
        let release = sysctl::number(c"kern.osreldate").unwrap_or_default();
        Ok(Self {
            socket: socket(libc::SOCK_RAW, libc::IPPROTO_RAW)?,
            version: u16::from(release >= 1_500_000),
            buffer: vec![0; 4096],
        })
    }

    /// The rules, their counters and states. `ENOPROTOOPT` says that `ipfw` is not loaded.
    pub fn configuration(&mut self) -> io::Result<Configuration> {
        // the rules may grow between two calls
        for _ in 0..8 {
            let mut request = [0; 32];
            let words = [(0, IP_FW_XGET), (2, self.version)];
            for (at, word) in words {
                if let Some(to) = request.get_mut(at..at + 2) {
                    to.copy_from_slice(&word.to_ne_bytes());
                }
            }
            if let Some(to) = request.get_mut(16..20) {
                to.copy_from_slice(&GET_ALL.to_ne_bytes());
            }
            self.buffer.fill(0);
            if let Some(to) = self.buffer.get_mut(..request.len()) {
                to.copy_from_slice(&request);
            }
            let mut length =
                libc::socklen_t::try_from(self.buffer.len()).map_err(io::Error::other)?;
            // SAFETY: the buffer has `length` bytes, which the kernel reads the request from and writes at most
            let result = unsafe {
                libc::getsockopt(
                    self.socket.as_raw_fd(),
                    libc::IPPROTO_IP,
                    IP_FW3,
                    self.buffer.as_mut_ptr().cast(),
                    &mut length,
                )
            };
            let error = (result != 0).then(io::Error::last_os_error);
            let needed = first::<ConfigurationHeader>(&self.buffer).map_or(0, |h| h.size);
            let needed = usize::try_from(needed).map_err(io::Error::other)?;
            match error {
                Some(error) if error.raw_os_error() != Some(libc::ENOMEM) => return Err(error),
                None if needed <= self.buffer.len() => {
                    let length = usize::try_from(length).map_err(io::Error::other)?;
                    return parse(self.buffer.get(..length).unwrap_or(&self.buffer));
                }
                _ => {
                    let size = needed.max(self.buffer.len());
                    self.buffer.resize(size + size / 8, 0);
                }
            }
        }
        Err(io::Error::from_raw_os_error(libc::ENOMEM))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(to: &mut Vec<u8>, words: &[u32]) {
        for word in words {
            to.extend_from_slice(&word.to_ne_bytes());
        }
    }

    /// A header of a part: kind, no flags, length.
    fn tlv(to: &mut Vec<u8>, kind: u16, length: usize) {
        to.extend_from_slice(&kind.to_ne_bytes());
        to.extend_from_slice(&[0; 2]);
        put(to, &[length as u32]);
    }

    fn rules(to: &mut Vec<u8>, rules: &[(u32, u64)]) {
        const ENTRY: usize = 8 + 24 + 24;
        tlv(to, RULES, 16 + rules.len() * ENTRY);
        put(to, &[rules.len() as u32, 0]);
        for (number, packets) in rules {
            tlv(to, 7, ENTRY);
            put(to, &[24, 0]);
            to.extend_from_slice(&packets.to_ne_bytes());
            to.extend_from_slice(&(packets * 100).to_ne_bytes());
            put(to, &[0, 0, *number, 7, 0, 0]);
        }
    }

    fn state_list(to: &mut Vec<u8>, layout: &StateLayout, states: &[(u32, u32)]) {
        tlv(to, STATES, 0);
        put(to, &[states.len() as u32, 0]);
        for (number, expire) in states {
            let start = to.len();
            tlv(to, STATE, layout.length);
            to.resize(start + layout.length, 0);
            for (at, value) in [(layout.rule, number), (layout.expire, expire)] {
                to[start + at..start + at + 4].copy_from_slice(&value.to_ne_bytes());
            }
        }
    }

    fn header() -> Vec<u8> {
        let mut value = Vec::new();
        put(&mut value, &[97, 0, 0, 0, GET_ALL, 0, 0, 0]);
        value
    }

    #[test]
    fn rules_and_the_states_of_both_releases() {
        for layout in &STATE_LAYOUTS {
            let mut value = header();
            tlv(&mut value, TABLE_NAMES, 16);
            put(&mut value, &[0, 0]);
            rules(&mut value, &[(100, 5), (65535, 9)]);
            let before = value.len();
            state_list(&mut value, layout, &[(100, 30), (100, 0)]);
            let all = parse(&value).unwrap();
            assert_eq!(all.size, value.len());
            assert_eq!(all.states_size, value.len() - before);
            assert_eq!(
                all.rules,
                [(100, 5), (65535, 9)].map(|(number, packets)| Rule {
                    number,
                    id: 7,
                    packets,
                    bytes: packets * 100
                })
            );
            let state = |expired| State { rule: 100, expired };
            assert_eq!(all.states, [state(false), state(true)]);
        }
    }

    #[test]
    fn an_empty_list_of_states_takes_no_room() {
        let mut value = header();
        rules(&mut value, &[(65535, 1)]);
        state_list(&mut value, &STATE_LAYOUTS[0], &[]);
        let all = parse(&value).unwrap();
        assert_eq!((all.states_size, all.states.len()), (0, 0));
    }

    #[test]
    fn what_is_cut_off_is_an_error() {
        let mut value = header();
        rules(&mut value, &[(65535, 1)]);
        let count = value.len() - 56 - 8;
        value[count] = 2;
        assert!(parse(&value).is_err());
        assert!(parse(&[0; 8]).is_err());
    }

    #[test]
    fn the_loopback_interface_is_there_with_its_addresses() {
        let mut found = Vec::new();
        interfaces(|entry| {
            if entry.name == "lo0" {
                found.push((entry.family, entry.counters.mtu));
            }
        })
        .unwrap();
        // 65535 from release 16 on
        assert!(
            found
                .iter()
                .any(|(family, mtu)| *family == Family::Link && *mtu >= 16384)
        );
        assert!(found.iter().any(|(family, _)| *family == Family::Ipv4));
        assert_eq!(Media::open().unwrap().active("lo0"), None);
    }
}
