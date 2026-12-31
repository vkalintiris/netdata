// SPDX-License-Identifier: GPL-3.0-or-later
//! The counters of TCP, UDP, IP and ICMP: `struct tcpstat`, `udpstat`, `ipstat`, `ip6stat`, `icmpstat` and `icmp6stat`.
//! All are numbers of 64 bits (`u_long` is one on AMD64). The names are those of the headers without their prefix.
//!
//! All but `tcpstat` are the same in releases 14 and 15.

use std::io;

use super::sysctl;

/// A part of a structure of the kernel: counters, and arrays of them.
macro_rules! counters {
    (@type) => { u64 };
    (@type $len:literal) => { [u64; $len] };
    ($(#[$doc:meta])* $name:ident { $($field:ident $([$len:literal])?),+ $(,)? }) => {
        $(#[$doc])*
        #[repr(C)]
        #[derive(Clone, Copy, Debug)]
        pub struct $name {
            $(pub $field: counters!(@type $($len)?),)+
        }
        sysctl::kernel_structures!($name);
    };
}

counters! {
    /// What `tcpstat` begins with in both releases.
    TcpHead {
        connattempt, accepts, connects, drops, conndrops, minmssdrops, closed, segstimed, rttupdated, delack,
        timeoutdrop, rexmttimeo, persisttimeo, keeptimeo, keepprobe, keepdrops, progdrops, sndtotal, sndpack,
        sndbyte, sndrexmitpack, sndrexmitbyte, sndrexmitbad, sndacks, sndprobe, sndurg, sndwinup, sndctrl,
        rcvtotal, rcvpack, rcvbyte, rcvbadsum, rcvbadoff, rcvreassfull, rcvshort, rcvduppack, rcvdupbyte,
        rcvpartduppack, rcvpartdupbyte, rcvoopack, rcvoobyte, rcvpackafterwin, rcvbyteafterwin, rcvafterclose,
        rcvwinprobe, rcvdupack, rcvacktoomuch, rcvackpack, rcvackbyte, rcvwinupd, pawsdrop, predack, preddat,
        pcbcachemiss, cachedrtt, cachedrttvar, cachedssthresh, usedrtt, usedrttvar, usedssthresh, persistdrop,
        badsyn, mturesent, listendrop, badrst, sc_added, sc_retransmitted, sc_dupsyn, sc_dropped,
        sc_completed, sc_bucketoverflow, sc_cacheoverflow, sc_reset, sc_stale, sc_aborted, sc_badack,
        sc_unreach, sc_zonefail, sc_sendcookie, sc_recvcookie,
    }
}

counters! {
    /// Release 15 counts the SYN cookies that it refused.
    TcpRejected {
        sc_spurcookie, sc_failcookie,
    }
}

counters! {
    TcpMiddle {
        hc_added, hc_bucketoverflow, finwait2_drops, sack_recovery_episode, sack_rexmits,
    }
}

counters! {
    TcpTail {
        sack_rexmit_bytes, sack_rcv_blocks, sack_send_blocks, sack_lostrexmt, sack_sboverflow, ecn_rcvce,
        ecn_rcvect0, ecn_rcvect1, ecn_shs, ecn_rcwnd, sig_rcvgoodsig, sig_rcvbadsig, sig_err_buildsig,
        sig_err_sigopt, sig_err_nosigopt, pmtud_blackhole_activated, pmtud_blackhole_activated_min_mss,
        pmtud_blackhole_failed, tunneled_pkts, tunneled_errs, dsack_count, dsack_bytes, dsack_tlp_bytes,
        tw_recycles, tw_resets, tw_responds, ace_nect, ace_ect1, ace_ect0, ace_ce, ecn_sndect0, ecn_sndect1,
        tlpresends, tlpresend_bytes, rcvghostack, rcvacktooold,
    }
}

/// `struct tcpstat`. Release 15 added three counters in its middle and took one of the spare ones at its end.
#[derive(Clone, Copy, Debug)]
pub struct Tcp {
    pub head: TcpHead,
    /// None before release 15.
    pub rejected: Option<TcpRejected>,
    pub middle: TcpMiddle,
    pub tail: TcpTail,
}

/// The spare counters at the end, and `sack_rexmits_tso` of release 15.
const SPARE_14: usize = 2;
const SPARE_15: usize = 1;
const TSO_15: usize = 1;

const SIZE_14: usize =
    size_of::<TcpHead>() + size_of::<TcpMiddle>() + size_of::<TcpTail>() + SPARE_14 * 8;
const SIZE_15: usize = size_of::<TcpHead>()
    + size_of::<TcpRejected>()
    + size_of::<TcpMiddle>()
    + size_of::<TcpTail>()
    + (TSO_15 + SPARE_15) * 8;

/// Takes one part from the front of `value`.
fn take<T: sysctl::KernelStructure>(value: &mut &[u8]) -> Option<T> {
    let (part, rest) = value.split_at_checked(size_of::<T>())?;
    *value = rest;
    sysctl::structures_in(part).next()
}

/// The layout is told by the size: a release that has another one is not guessed at.
fn tcp_from(value: &[u8]) -> Option<Tcp> {
    let newer = match value.len() {
        SIZE_14 => false,
        SIZE_15 => true,
        _ => return None,
    };
    let mut rest = value;
    let head = take(&mut rest)?;
    let rejected = if newer { Some(take(&mut rest)?) } else { None };
    let middle = take(&mut rest)?;
    if newer {
        rest = rest.get(TSO_15 * 8..)?;
    }
    let tail = take(&mut rest)?;
    Some(Tcp {
        head,
        rejected,
        middle,
        tail,
    })
}

/// `net.inet.tcp.stats`.
pub fn tcp() -> io::Result<Tcp> {
    let value = sysctl::bytes(c"net.inet.tcp.stats")?;
    tcp_from(&value)
        .ok_or_else(|| io::Error::other(format!("tcpstat of {} bytes is not known", value.len())))
}

/// The connections that are established now: the entry `TCPS_ESTABLISHED` of `net.inet.tcp.states`.
pub fn tcp_established() -> io::Result<u64> {
    const TCPS_ESTABLISHED: usize = 4;
    let states = sysctl::numbers(c"net.inet.tcp.states")?;
    let established = states.get(TCPS_ESTABLISHED).copied();
    established.ok_or_else(|| io::Error::other("net.inet.tcp.states is too short"))
}

counters! {
    /// `struct udpstat`.
    Udp {
        ipackets, hdrops, badsum, nosum, badlen, noport, noportbcast, fullsock, pcbcachemiss, pcbhashmiss,
        opackets, fastout, noportmcast, filtermcast,
    }
}

/// `net.inet.udp.stats`.
pub fn udp() -> io::Result<Udp> {
    sysctl::structure(c"net.inet.udp.stats")
}

counters! {
    /// `struct ipstat`.
    Ip {
        total, badsum, tooshort, toosmall, badhlen, badlen, fragments, fragdropped, fragtimeout, forward,
        fastforward, cantforward, redirectsent, noproto, delivered, localout, odropped, reassembled,
        fragmented, ofragments, cantfrag, badoptions, noroute, badvers, rawout, toolong, notmember, nogif,
        badaddr,
    }
}

/// `net.inet.ip.stats`.
pub fn ip() -> io::Result<Ip> {
    sysctl::structure(c"net.inet.ip.stats")
}

counters! {
    /// `struct ip6stat`.
    Ip6 {
        total, tooshort, toosmall, fragments, fragdropped, fragtimeout, fragoverflow, forward, cantforward,
        redirectsent, delivered, localout, odropped, reassembled, atomicfrags, fragmented, ofragments,
        cantfrag, badoptions, noroute, badvers, rawout, badscope, notmember, nxthist[256], m1, m2m[32], mext1,
        mext2m, exthdrtoolong, nogif, toomanyhdr, sources_none, sources_sameif[16], sources_otherif[16],
        sources_samescope[16], sources_otherscope[16], sources_deprecated[16], sources_rule[16],
    }
}

/// `net.inet6.ip6.stats`.
pub fn ip6() -> io::Result<Ip6> {
    sysctl::structure(c"net.inet6.ip6.stats")
}

counters! {
    /// `struct icmpstat`.
    Icmp {
        error, oldshort, oldicmp, outhist[41], badcode, tooshort, checksum, badlen, reflect, inhist[41],
        bmcastecho, bmcasttstamp, badaddr, noroute,
    }
}

/// `net.inet.icmp.stats`.
pub fn icmp() -> io::Result<Icmp> {
    sysctl::structure(c"net.inet.icmp.stats")
}

counters! {
    /// `struct icmp6stat`.
    Icmp6 {
        error, canterror, toofreq, outhist[256], badcode, tooshort, checksum, badlen, dropped, reflect,
        inhist[256], nd_toomanyopt, odst_unreach_noroute, odst_unreach_admin, odst_unreach_beyondscope,
        odst_unreach_addr, odst_unreach_noport, opacket_too_big, otime_exceed_transit,
        otime_exceed_reassembly, oparamprob_header, oparamprob_nextheader, oparamprob_option, oredirect,
        ounknown, pmtuchg, nd_badopt, badns, badna, badrs, badra, badredirect, overflowdefrtr, overflowprfx,
        overflownndp, overflowredirect, invlhlim, spare[32],
    }
}

/// `net.inet6.icmp6.stats`.
pub fn icmp6() -> io::Result<Icmp6> {
    sysctl::structure(c"net.inet6.icmp6.stats")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A value whose counter at place `n` is `n`.
    fn places(len: usize) -> Vec<u8> {
        (0..len as u64 / 8).flat_map(u64::to_ne_bytes).collect()
    }

    /// The places are those of `offsetof()` in the headers of 14.4 and 15.2.
    #[test]
    fn both_layouts_of_tcp() {
        assert_eq!((SIZE_14, SIZE_15), (984, 1000));
        let old = tcp_from(&places(SIZE_14)).expect("14");
        let new = tcp_from(&places(SIZE_15)).expect("15");
        assert!(old.rejected.is_none());
        assert_eq!(
            new.rejected.map(|r| (r.sc_spurcookie, r.sc_failcookie)),
            Some((80, 81))
        );
        assert_eq!((old.head.sc_recvcookie, new.head.sc_recvcookie), (79, 79));
        assert_eq!(
            (old.middle.finwait2_drops, new.middle.finwait2_drops),
            (82, 84)
        );
        assert_eq!((old.tail.ecn_rcvce, new.tail.ecn_rcvce), (90, 93));
        assert_eq!((old.tail.ecn_sndect1, new.tail.ecn_sndect1), (116, 119));
        assert!(tcp_from(&places(SIZE_15 + 8)).is_none());
        assert!(tcp_from(&places(SIZE_14 - 8)).is_none());
    }

    #[test]
    fn this_kernel_has_these_sizes() {
        let size = |name| sysctl::bytes(name).map(|value| value.len()).ok();
        assert!(tcp().is_ok());
        assert!(tcp_established().is_ok());
        assert_eq!(size(c"net.inet.udp.stats"), Some(size_of::<Udp>()));
        assert_eq!(size(c"net.inet.ip.stats"), Some(size_of::<Ip>()));
        assert_eq!(size(c"net.inet6.ip6.stats"), Some(size_of::<Ip6>()));
        assert_eq!(size(c"net.inet.icmp.stats"), Some(size_of::<Icmp>()));
        assert_eq!(size(c"net.inet6.icmp6.stats"), Some(size_of::<Icmp6>()));
    }
}
