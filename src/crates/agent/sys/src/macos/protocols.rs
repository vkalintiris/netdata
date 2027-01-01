// SPDX-License-Identifier: GPL-3.0-or-later
//! The counters of TCP, UDP, IP and ICMP: `struct tcpstat`, `udpstat`, `ipstat`, `ip6stat`, `icmpstat` and `icmp6stat`.
//! The kernel counts in 32 bits, except for IPv6; here all are numbers of 64 bits, under the names of the headers without
//! their prefix, as FreeBSD has them.
//!
//! A structure grows between releases. Of each only the part up to the last counter that is read is described: it is at
//! the same places from release 14 on, by the headers of xnu 10002 to 12377 (`tcpstat` differs, see there). A size that
//! none of these headers and no kernel that was looked at has is an error: nothing is guessed.

use std::ffi::CStr;
use std::io;

use super::sysctl::{self, KernelStructure, kernel_structures, structures_in};

/// A counter of the kernel, or an array of them.
trait Widen {
    type Wide;
    fn wide_counter(self) -> Self::Wide;
}

impl Widen for u32 {
    type Wide = u64;
    fn wide_counter(self) -> u64 {
        self.into()
    }
}

impl Widen for u64 {
    type Wide = u64;
    fn wide_counter(self) -> u64 {
        self
    }
}

impl<T: Widen, const N: usize> Widen for [T; N] {
    type Wide = [T::Wide; N];
    fn wide_counter(self) -> Self::Wide {
        self.map(Widen::wide_counter)
    }
}

/// The beginning of a structure of the kernel, and the same counters with 64 bits.
macro_rules! counters {
    (@type $word:ty) => { $word };
    (@type $word:ty, $len:literal) => { [$word; $len] };
    ($(#[$doc:meta])* $name:ident, $raw:ident: $word:ty { $($field:ident $([$len:literal])?),+ $(,)? }) => {
        #[repr(C)]
        struct $raw {
            $($field: counters!(@type $word $(, $len)?),)+
        }
        kernel_structures!($raw);

        $(#[$doc])*
        #[derive(Clone, Copy, Debug)]
        pub struct $name {
            $(pub $field: counters!(@type u64 $(, $len)?),)+
        }

        impl From<$raw> for $name {
            fn from(raw: $raw) -> Self {
                Self { $($field: raw.$field.wide_counter(),)+ }
            }
        }
    };
}

/// The value of `name`, which has one of the `sizes`.
fn of_known_size(name: &CStr, sizes: &[usize]) -> io::Result<Vec<u8>> {
    let value = sysctl::bytes(name)?;
    if sizes.contains(&value.len()) {
        return Ok(value);
    }
    Err(unknown_size(name, value.len()))
}

fn unknown_size(name: &CStr, size: usize) -> io::Error {
    io::Error::other(format!(
        "{name:?} has {size} bytes, a size that is not known"
    ))
}

/// The structure that `value` begins with.
fn beginning<T: KernelStructure>(name: &CStr, value: &[u8]) -> io::Result<T> {
    let one = structures_in(value).next();
    one.ok_or_else(|| unknown_size(name, value.len()))
}

fn read<Raw: KernelStructure, T: From<Raw>>(name: &CStr, sizes: &[usize]) -> io::Result<T> {
    let value = of_known_size(name, sizes)?;
    beginning::<Raw>(name, &value).map(T::from)
}

counters! {
    /// What `tcpstat` begins with in all releases.
    TcpHead, RawTcpHead: u32 {
        connattempt, accepts, connects, drops, conndrops, closed, segstimed, rttupdated, delack, timeoutdrop,
        rexmttimeo, persisttimeo, keeptimeo, keepprobe, keepdrops, sndtotal, sndpack, sndbyte, sndrexmitpack,
        sndrexmitbyte, sndacks, sndprobe, sndurg, sndwinup, sndctrl, rcvtotal, rcvpack, rcvbyte, rcvbadsum,
        rcvbadoff, rcvmemdrop, rcvshort, rcvduppack, rcvdupbyte, rcvpartduppack, rcvpartdupbyte, rcvoopack,
        rcvoobyte, rcvpackafterwin, rcvbyteafterwin, rcvafterclose,
    }
}

/// `struct tcpstat`. The counters after its beginning moved between releases.
#[derive(Clone, Copy, Debug)]
pub struct Tcp {
    pub head: TcpHead,
    pub persistdrop: u64,
    pub sc_sendcookie: u64,
    pub sc_recvcookie: u64,
    pub ecn_not_supported: u64,
    pub ecn_recv_ce: u64,
}

/// Where a release has the counters that moved: `offsetof()` in its header. `sc_recvcookie` follows `sc_sendcookie`, and
/// `ecn_recv_ce` follows `ecn_not_supported`.
struct TcpLayout {
    size: usize,
    persistdrop: usize,
    sc_sendcookie: usize,
    ecn_not_supported: usize,
}

const fn layout(size: usize, persistdrop: usize, cookie: usize, ecn: usize) -> TcpLayout {
    TcpLayout {
        size,
        persistdrop,
        sc_sendcookie: cookie,
        ecn_not_supported: ecn,
    }
}

const TCP_LAYOUTS: [TcpLayout; 4] = [
    // release 14
    layout(976, 228, 316, 656),
    // release 15
    layout(992, 228, 316, 668),
    // release 26.0
    layout(896, 224, 272, 576),
    // releases 26.4 and 27
    layout(912, 224, 272, 576),
];

const TCP: &CStr = c"net.inet.tcp.stats";

fn tcp_from(value: &[u8]) -> io::Result<Tcp> {
    let layout = TCP_LAYOUTS.iter().find(|layout| layout.size == value.len());
    let layout = layout.ok_or_else(|| unknown_size(TCP, value.len()))?;
    let at = |place: usize| -> io::Result<u64> {
        let rest = value.get(place..).unwrap_or_default();
        beginning::<u32>(TCP, rest).map(u64::from)
    };
    Ok(Tcp {
        head: beginning::<RawTcpHead>(TCP, value)?.into(),
        persistdrop: at(layout.persistdrop)?,
        sc_sendcookie: at(layout.sc_sendcookie)?,
        sc_recvcookie: at(layout.sc_sendcookie + size_of::<u32>())?,
        ecn_not_supported: at(layout.ecn_not_supported)?,
        ecn_recv_ce: at(layout.ecn_not_supported + size_of::<u32>())?,
    })
}

/// Whether the kernel answers with zeros: it does to all but root, unless `net.inet.tcp.disable_access_to_stats` is 0
/// (`sysctl_tcpstat()` in `bsd/netinet/tcp_input.c` of xnu). A kernel without that value does not.
fn gives_zeros(disabled: Option<u64>, user: libc::uid_t) -> bool {
    disabled.is_some_and(|disabled| disabled != 0) && user != 0
}

/// `net.inet.tcp.stats`. An error of the kind `PermissionDenied` when this process would get zeros.
pub fn tcp() -> io::Result<Tcp> {
    let disabled = sysctl::number(c"net.inet.tcp.disable_access_to_stats");
    // SAFETY: has no arguments, and cannot fail
    if gives_zeros(disabled, unsafe { libc::geteuid() }) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the kernel gives the counters of TCP only to root, and zeros to others, \
             while net.inet.tcp.disable_access_to_stats is not 0",
        ));
    }
    tcp_from(&sysctl::bytes(TCP)?)
}

counters! {
    /// `struct udpstat`.
    Udp, RawUdp: u32 {
        ipackets, hdrops, badsum, badlen, noport, noportbcast, fullsock, pcbcachemiss, pcbhashmiss, opackets,
        fastout, nosum, noportmcast, filtermcast,
    }
}

/// `net.inet.udp.stats`.
pub fn udp() -> io::Result<Udp> {
    read::<RawUdp, _>(c"net.inet.udp.stats", &[88, 104])
}

counters! {
    /// `struct ipstat`.
    Ip, RawIp: u32 {
        total, badsum, tooshort, toosmall, badhlen, badlen, fragments, fragdropped, fragtimeout, forward,
        fastforward, cantforward, redirectsent, noproto, delivered, localout, odropped, reassembled,
        fragmented, ofragments, cantfrag, badoptions, noroute, badvers, rawout, toolong, notmember, nogif,
        badaddr,
    }
}

/// `net.inet.ip.stats`.
pub fn ip() -> io::Result<Ip> {
    read::<RawIp, _>(c"net.inet.ip.stats", &[184, 196])
}

counters! {
    /// `struct ip6stat`.
    Ip6, RawIp6: u64 {
        total, tooshort, toosmall, fragments, fragdropped, fragtimeout, fragoverflow, forward, cantforward,
        redirectsent, delivered, localout, odropped, reassembled, atmfrag_rcvd, fragmented, ofragments,
        cantfrag, badoptions, noroute, badvers, rawout, badscope, notmember, nxthist[256], m1, m2m[32], mext1,
        mext2m, exthdrtoolong, nogif, toomanyhdr, sources_none,
    }
}

/// `net.inet6.ip6.stats`. The headers have 3592 bytes, the kernel of release 27 has more at the end.
pub fn ip6() -> io::Result<Ip6> {
    read::<RawIp6, _>(c"net.inet6.ip6.stats", &[3592, 3600])
}

counters! {
    /// `struct icmpstat`.
    Icmp, RawIcmp: u32 {
        error, oldshort, oldicmp, outhist[41], badcode, tooshort, checksum, badlen, reflect, inhist[41],
    }
}

/// `net.inet.icmp.stats`.
pub fn icmp() -> io::Result<Icmp> {
    read::<RawIcmp, _>(c"net.inet.icmp.stats", &[368])
}

counters! {
    /// `struct icmp6stat`.
    Icmp6, RawIcmp6: u64 {
        error, canterror, toofreq, outhist[256], badcode, tooshort, checksum, badlen, reflect, inhist[256],
    }
}

/// `net.inet6.icmp6.stats`.
pub fn icmp6() -> io::Result<Icmp6> {
    read::<RawIcmp6, _>(c"net.inet6.icmp6.stats", &[4344])
}

#[cfg(test)]
mod tests {
    use std::mem::offset_of;

    use super::*;

    /// A `tcpstat` of `size` bytes whose counter at place `n` is `n`.
    fn places(size: usize) -> Vec<u8> {
        let words = u32::try_from(size / 4).expect("a small size");
        (0..words).flat_map(u32::to_ne_bytes).collect()
    }

    /// The places are those of `offsetof()` in the headers of xnu.
    #[test]
    fn places_of_the_counters() {
        assert_eq!(offset_of!(RawTcpHead, sndtotal), 60);
        assert_eq!(offset_of!(RawTcpHead, rcvtotal), 100);
        assert_eq!(offset_of!(RawTcpHead, rcvafterclose), 160);
        assert_eq!(offset_of!(RawUdp, filtermcast), 52);
        assert_eq!(offset_of!(RawIp, badaddr), 112);
        assert_eq!(offset_of!(RawIp6, exthdrtoolong), 2520);
        assert_eq!(offset_of!(RawIp6, sources_none), 2544);
        assert_eq!(offset_of!(RawIcmp, inhist), 196);
        assert_eq!(offset_of!(RawIcmp6, inhist), 2112);

        let old = tcp_from(&places(976)).expect("14");
        let new = tcp_from(&places(912)).expect("27");
        assert_eq!((old.head.rcvafterclose, new.head.rcvafterclose), (40, 40));
        assert_eq!((old.persistdrop, new.persistdrop), (57, 56));
        assert_eq!((old.sc_recvcookie, new.sc_recvcookie), (80, 69));
        assert_eq!((old.ecn_recv_ce, new.ecn_recv_ce), (165, 145));
        assert!(tcp_from(&places(916)).is_err());
    }

    #[test]
    fn who_gets_zeros() {
        assert!(gives_zeros(Some(1), 501));
        assert!(!gives_zeros(Some(1), 0));
        assert!(!gives_zeros(Some(0), 501));
        assert!(!gives_zeros(None, 501));
    }

    #[test]
    fn this_kernel_answers() {
        assert!(udp().is_ok_and(|udp| udp.opackets > 0));
        assert!(ip().is_ok_and(|ip| ip.total > 0));
        assert!(ip6().is_ok_and(|ip| ip.total > 0));
        assert!(icmp().is_ok());
        assert!(icmp6().is_ok());
        // a size that the layouts have, whoever asks
        assert!(sysctl::bytes(TCP).is_ok_and(|value| tcp_from(&value).is_ok()));
        let refused = tcp().err().map(|error| error.kind());
        assert!(matches!(
            refused,
            None | Some(io::ErrorKind::PermissionDenied)
        ));
    }
}
