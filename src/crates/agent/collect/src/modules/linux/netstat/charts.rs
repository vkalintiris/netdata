// SPDX-License-Identifier: GPL-3.0-or-later
//! The charts of each of the three files. One may also show counters of another.

use nd_base::ChartType;

use super::counters::Net;
use crate::{ChartDef, Switch, Toggle, Value, dim};

/// Every chart is a line unless it says otherwise, and `auto` without a test.
#[allow(clippy::too_many_arguments)]
const fn chart(
    type_id: &'static str,
    id: &'static str,
    family: &'static str,
    title: &'static str,
    units: &'static str,
    priority: i32,
    option: &'static str,
    dims: &'static [crate::Dim<Net>],
) -> ChartDef<Net> {
    ChartDef {
        type_id,
        id,
        family,
        title,
        units,
        priority,
        switch: Switch::OnDemand(option, Toggle::Auto),
        dims,
        ..ChartDef::LINE
    }
}

pub(super) static NETSTAT_CHARTS: [ChartDef<Net>; 13] = [
    ChartDef {
        kind: ChartType::Area,
        ..chart(
            "system",
            "ip",
            "network",
            "IPv4 Bandwidth",
            "kilobits/s",
            501,
            "bandwidth",
            &[
                dim("received")
                    .scale(8, 1000)
                    .incremental(|n| n.ipext_in_octets.into()),
                dim("sent")
                    .scale(-8, 1000)
                    .incremental(|n| n.ipext_out_octets.into()),
            ],
        )
    },
    ChartDef {
        kind: ChartType::Area,
        ..chart(
            "ipv4",
            "mcast",
            "multicast",
            "IP Multicast Bandwidth",
            "kilobits/s",
            5150,
            "multicast bandwidth",
            &[
                dim("received")
                    .scale(8, 1000)
                    .incremental(|n| n.ipext_in_mcast_octets.into()),
                dim("sent")
                    .scale(-8, 1000)
                    .incremental(|n| n.ipext_out_mcast_octets.into()),
            ],
        )
    },
    ChartDef {
        kind: ChartType::Area,
        ..chart(
            "ipv4",
            "bcast",
            "broadcast",
            "IPv4 Broadcast Bandwidth",
            "kilobits/s",
            5100,
            "broadcast bandwidth",
            &[
                dim("received")
                    .scale(8, 1000)
                    .incremental(|n| n.ipext_in_bcast_octets.into()),
                dim("sent")
                    .scale(-8, 1000)
                    .incremental(|n| n.ipext_out_bcast_octets.into()),
            ],
        )
    },
    chart(
        "ipv4",
        "mcastpkts",
        "multicast",
        "IPv4 Multicast Packets",
        "packets/s",
        5155,
        "multicast packets",
        &[
            dim("received").incremental(|n| n.ipext_in_mcast_pkts.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|n| n.ipext_out_mcast_pkts.into()),
        ],
    ),
    chart(
        "ipv4",
        "bcastpkts",
        "broadcast",
        "IPv4 Broadcast Packets",
        "packets/s",
        5105,
        "broadcast packets",
        &[
            dim("received").incremental(|n| n.ipext_in_bcast_pkts.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|n| n.ipext_out_bcast_pkts.into()),
        ],
    ),
    chart(
        "ipv4",
        "ecnpkts",
        "ecn",
        "IPv4 ECN Statistics",
        "packets/s",
        5350,
        "ECN packets",
        &[
            dim("InCEPkts")
                .named("CEP")
                .incremental(|n| n.ipext_in_ce_pkts.into()),
            dim("InNoECTPkts")
                .named("NoECTP")
                .scale(-1, 1)
                .incremental(|n| n.ipext_in_no_ect_pkts.into()),
            dim("InECT0Pkts")
                .named("ECTP0")
                .incremental(|n| n.ipext_in_ect0_pkts.into()),
            dim("InECT1Pkts")
                .named("ECTP1")
                .incremental(|n| n.ipext_in_ect1_pkts.into()),
        ],
    ),
    chart(
        "ip",
        "tcpmemorypressures",
        "tcp",
        "TCP Memory Pressures",
        "events/s",
        4300,
        "TCP memory pressures",
        &[dim("TCPMemoryPressures")
            .named("pressures")
            .incremental(|n| n.tcpext_tcp_memory_pressures.into())],
    ),
    chart(
        "ip",
        "tcpconnaborts",
        "tcp",
        "TCP Connection Aborts",
        "connections/s",
        4240,
        "TCP connection aborts",
        &[
            dim("TCPAbortOnData")
                .named("baddata")
                .incremental(|n| n.tcpext_tcp_abort_on_data.into()),
            dim("TCPAbortOnClose")
                .named("userclosed")
                .incremental(|n| n.tcpext_tcp_abort_on_close.into()),
            dim("TCPAbortOnMemory")
                .named("nomemory")
                .incremental(|n| n.tcpext_tcp_abort_on_memory.into()),
            dim("TCPAbortOnTimeout")
                .named("timeout")
                .incremental(|n| n.tcpext_tcp_abort_on_timeout.into()),
            dim("TCPAbortOnLinger")
                .named("linger")
                .incremental(|n| n.tcpext_tcp_abort_on_linger.into()),
            dim("TCPAbortFailed")
                .named("failed")
                .scale(-1, 1)
                .incremental(|n| n.tcpext_tcp_abort_failed.into()),
        ],
    ),
    chart(
        "ip",
        "tcpreorders",
        "tcp",
        "TCP Reordered Packets by Detection Method",
        "packets/s",
        4270,
        "TCP reorders",
        &[
            dim("TCPTSReorder")
                .named("timestamp")
                .incremental(|n| n.tcpext_tcpts_reorder.into()),
            dim("TCPSACKReorder")
                .named("sack")
                .incremental(|n| n.tcpext_tcpsack_reorder.into()),
            dim("TCPFACKReorder")
                .named("fack")
                .incremental(|n| Value::or_absent(n.tcpext_tcpfack_reorder)),
            dim("TCPRenoReorder")
                .named("reno")
                .incremental(|n| n.tcpext_tcp_reno_reorder.into()),
        ],
    ),
    chart(
        "ip",
        "tcpofo",
        "tcp",
        "TCP Out-Of-Order Queue",
        "packets/s",
        4280,
        "TCP out-of-order queue",
        &[
            dim("TCPOFOQueue")
                .named("inqueue")
                .incremental(|n| n.tcpext_tcpofo_queue.into()),
            dim("TCPOFODrop")
                .named("dropped")
                .scale(-1, 1)
                .incremental(|n| n.tcpext_tcpofo_drop.into()),
            dim("TCPOFOMerge")
                .named("merged")
                .incremental(|n| n.tcpext_tcpofo_merge.into()),
            dim("OfoPruned")
                .named("pruned")
                .scale(-1, 1)
                .incremental(|n| n.tcpext_ofo_pruned.into()),
        ],
    ),
    chart(
        "ip",
        "tcpsyncookies",
        "tcp",
        "TCP SYN Cookies",
        "packets/s",
        4290,
        "TCP SYN cookies",
        &[
            dim("received").incremental(|n| n.tcpext_syncookies_recv.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|n| n.tcpext_syncookies_sent.into()),
            dim("failed")
                .scale(-1, 1)
                .incremental(|n| n.tcpext_syncookies_failed.into()),
        ],
    ),
    chart(
        "ip",
        "tcp_syn_queue",
        "tcp",
        "TCP SYN Queue Issues",
        "packets/s",
        4250,
        "TCP SYN queue",
        &[
            dim("TCPReqQFullDrop")
                .named("drops")
                .incremental(|n| n.tcpext_tcp_req_q_full_drop.into()),
            dim("TCPReqQFullDoCookies")
                .named("cookies")
                .incremental(|n| n.tcpext_tcp_req_q_full_do_cookies.into()),
        ],
    ),
    chart(
        "ip",
        "tcp_accept_queue",
        "tcp",
        "TCP Accept Queue Issues",
        "packets/s",
        4260,
        "TCP accept queue",
        &[
            dim("ListenOverflows")
                .named("overflows")
                .incremental(|n| n.tcpext_listen_overflows.into()),
            dim("ListenDrops")
                .named("drops")
                .incremental(|n| n.tcpext_listen_drops.into()),
        ],
    ),
];

pub(super) static SNMP_CHARTS: [ChartDef<Net>; 16] = [
    chart(
        "ipv4",
        "packets",
        "packets",
        "IPv4 Packets",
        "packets/s",
        5000,
        "ipv4 packets",
        &[
            dim("received").incremental(|n| n.ip_in_receives.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|n| n.ip_out_requests.into()),
            dim("forwarded").incremental(|n| n.ip_forw_datagrams.into()),
            dim("delivered").incremental(|n| n.ip_in_delivers.into()),
        ],
    ),
    chart(
        "ipv4",
        "fragsout",
        "fragments",
        "IPv4 Fragments Sent",
        "packets/s",
        5405,
        "ipv4 fragments sent",
        &[
            dim("FragOKs")
                .named("ok")
                .incremental(|n| n.ip_frag_o_ks.into()),
            dim("FragFails")
                .named("failed")
                .scale(-1, 1)
                .incremental(|n| n.ip_frag_fails.into()),
            dim("FragCreates")
                .named("created")
                .incremental(|n| n.ip_frag_creates.into()),
        ],
    ),
    chart(
        "ipv4",
        "fragsin",
        "fragments",
        "IPv4 Fragments Reassembly",
        "packets/s",
        5400,
        "ipv4 fragments assembly",
        &[
            dim("ReasmOKs")
                .named("ok")
                .incremental(|n| n.ip_reasm_o_ks.into()),
            dim("ReasmFails")
                .named("failed")
                .scale(-1, 1)
                .incremental(|n| n.ip_reasm_fails.into()),
            dim("ReasmReqds")
                .named("all")
                .incremental(|n| n.ip_reasm_reqds.into()),
        ],
    ),
    chart(
        "ipv4",
        "errors",
        "errors",
        "IPv4 Errors",
        "packets/s",
        5050,
        "ipv4 errors",
        &[
            dim("InDiscards").incremental(|n| n.ip_in_discards.into()),
            dim("OutDiscards")
                .scale(-1, 1)
                .incremental(|n| n.ip_out_discards.into()),
            dim("InNoRoutes").incremental(|n| n.ipext_in_no_routes.into()),
            dim("OutNoRoutes")
                .scale(-1, 1)
                .incremental(|n| n.ip_out_no_routes.into()),
            dim("InHdrErrors").incremental(|n| n.ip_in_hdr_errors.into()),
            dim("InAddrErrors").incremental(|n| n.ip_in_addr_errors.into()),
            dim("InUnknownProtos").incremental(|n| n.ip_in_unknown_protos.into()),
            dim("InTruncatedPkts").incremental(|n| n.ipext_in_truncated_pkts.into()),
            dim("InCsumErrors").incremental(|n| n.ipext_in_csum_errors.into()),
        ],
    ),
    chart(
        "ipv4",
        "icmp",
        "icmp",
        "IPv4 ICMP Packets",
        "packets/s",
        5200,
        "ipv4 ICMP packets",
        &[
            dim("received").incremental(|n| n.icmp_in_msgs.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|n| n.icmp_out_msgs.into()),
        ],
    ),
    chart(
        "ipv4",
        "icmp_errors",
        "icmp",
        "IPv4 ICMP Errors",
        "packets/s",
        5210,
        "ipv4 ICMP packets",
        &[
            dim("InErrors").incremental(|n| n.icmp_in_errors.into()),
            dim("OutErrors")
                .scale(-1, 1)
                .incremental(|n| n.icmp_out_errors.into()),
            dim("InCsumErrors").incremental(|n| n.icmp_in_csum_errors.into()),
        ],
    ),
    chart(
        "ipv4",
        "icmpmsg",
        "icmp",
        "IPv4 ICMP Messages",
        "packets/s",
        5205,
        "ipv4 ICMP messages",
        &[
            dim("InType0")
                .named("InEchoReps")
                .incremental(|n| n.icmpmsg_in_echo_reps.into()),
            dim("OutType0")
                .named("OutEchoReps")
                .scale(-1, 1)
                .incremental(|n| n.icmpmsg_out_echo_reps.into()),
            dim("InType3")
                .named("InDestUnreachs")
                .incremental(|n| n.icmpmsg_in_dest_unreachs.into()),
            dim("OutType3")
                .named("OutDestUnreachs")
                .scale(-1, 1)
                .incremental(|n| n.icmpmsg_out_dest_unreachs.into()),
            dim("InType5")
                .named("InRedirects")
                .incremental(|n| n.icmpmsg_in_redirects.into()),
            dim("OutType5")
                .named("OutRedirects")
                .scale(-1, 1)
                .incremental(|n| n.icmpmsg_out_redirects.into()),
            dim("InType8")
                .named("InEchos")
                .incremental(|n| n.icmpmsg_in_echos.into()),
            dim("OutType8")
                .named("OutEchos")
                .scale(-1, 1)
                .incremental(|n| n.icmpmsg_out_echos.into()),
            dim("InType9")
                .named("InRouterAdvert")
                .incremental(|n| n.icmpmsg_in_router_advert.into()),
            dim("OutType9")
                .named("OutRouterAdvert")
                .scale(-1, 1)
                .incremental(|n| n.icmpmsg_out_router_advert.into()),
            dim("InType10")
                .named("InRouterSelect")
                .incremental(|n| n.icmpmsg_in_router_select.into()),
            dim("OutType10")
                .named("OutRouterSelect")
                .scale(-1, 1)
                .incremental(|n| n.icmpmsg_out_router_select.into()),
            dim("InType11")
                .named("InTimeExcds")
                .incremental(|n| n.icmpmsg_in_time_excds.into()),
            dim("OutType11")
                .named("OutTimeExcds")
                .scale(-1, 1)
                .incremental(|n| n.icmpmsg_out_time_excds.into()),
            dim("InType12")
                .named("InParmProbs")
                .incremental(|n| n.icmpmsg_in_parm_probs.into()),
            dim("OutType12")
                .named("OutParmProbs")
                .scale(-1, 1)
                .incremental(|n| n.icmpmsg_out_parm_probs.into()),
            dim("InType13")
                .named("InTimestamps")
                .incremental(|n| n.icmpmsg_in_timestamps.into()),
            dim("OutType13")
                .named("OutTimestamps")
                .scale(-1, 1)
                .incremental(|n| n.icmpmsg_out_timestamps.into()),
            dim("InType14")
                .named("InTimestampReps")
                .incremental(|n| n.icmpmsg_in_timestamp_reps.into()),
            dim("OutType14")
                .named("OutTimestampReps")
                .scale(-1, 1)
                .incremental(|n| n.icmpmsg_out_timestamp_reps.into()),
        ],
    ),
    chart(
        "ip",
        "tcpsock",
        "tcp",
        "TCP Connections",
        "active connections",
        4220,
        "ipv4 TCP connections",
        &[dim("CurrEstab")
            .named("connections")
            .absolute(|n| n.tcp_curr_estab.into())],
    ),
    chart(
        "ip",
        "tcppackets",
        "tcp",
        "IPv4 TCP Packets",
        "packets/s",
        4200,
        "ipv4 TCP packets",
        &[
            dim("received").incremental(|n| n.tcp_in_segs.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|n| n.tcp_out_segs.into()),
        ],
    ),
    chart(
        "ip",
        "tcperrors",
        "tcp",
        "IPv4 TCP Errors",
        "packets/s",
        4210,
        "ipv4 TCP errors",
        &[
            dim("InErrs").incremental(|n| n.tcp_in_errs.into()),
            dim("InCsumErrors").incremental(|n| n.tcp_in_csum_errors.into()),
            dim("RetransSegs")
                .scale(-1, 1)
                .incremental(|n| n.tcp_retrans_segs.into()),
        ],
    ),
    chart(
        "ip",
        "tcpopens",
        "tcp",
        "IPv4 TCP Opens",
        "connections/s",
        4220,
        "ipv4 TCP opens",
        &[
            dim("ActiveOpens")
                .named("active")
                .incremental(|n| n.tcp_active_opens.into()),
            dim("PassiveOpens")
                .named("passive")
                .incremental(|n| n.tcp_passive_opens.into()),
        ],
    ),
    chart(
        "ip",
        "tcphandshake",
        "tcp",
        "IPv4 TCP Handshake Issues",
        "events/s",
        4230,
        "ipv4 TCP handshake issues",
        &[
            dim("EstabResets").incremental(|n| n.tcp_estab_resets.into()),
            dim("OutRsts").incremental(|n| n.tcp_out_rsts.into()),
            dim("AttemptFails").incremental(|n| n.tcp_attempt_fails.into()),
            dim("TCPSynRetrans")
                .named("SynRetrans")
                .incremental(|n| n.tcpext_tcp_syn_retrans.into()),
        ],
    ),
    chart(
        "ipv4",
        "udppackets",
        "udp",
        "IPv4 UDP Packets",
        "packets/s",
        5250,
        "ipv4 UDP packets",
        &[
            dim("received").incremental(|n| n.udp_in_datagrams.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|n| n.udp_out_datagrams.into()),
        ],
    ),
    chart(
        "ipv4",
        "udperrors",
        "udp",
        "IPv4 UDP Errors",
        "events/s",
        5255,
        "ipv4 UDP errors",
        &[
            dim("RcvbufErrors").incremental(|n| n.udp_rcvbuf_errors.into()),
            dim("SndbufErrors")
                .scale(-1, 1)
                .incremental(|n| n.udp_sndbuf_errors.into()),
            dim("InErrors").incremental(|n| n.udp_in_errors.into()),
            dim("NoPorts").incremental(|n| n.udp_no_ports.into()),
            dim("InCsumErrors").incremental(|n| n.udp_in_csum_errors.into()),
            dim("IgnoredMulti").incremental(|n| Value::or_absent(n.udp_ignored_multi)),
        ],
    ),
    ChartDef {
        when: Some(|n| n.udplite),
        ..chart(
            "ipv4",
            "udplite",
            "udplite",
            "IPv4 UDPLite Packets",
            "packets/s",
            5300,
            "ipv4 UDPLite packets",
            &[
                dim("received").incremental(|n| n.udplite_in_datagrams.into()),
                dim("sent")
                    .scale(-1, 1)
                    .incremental(|n| n.udplite_out_datagrams.into()),
            ],
        )
    },
    ChartDef {
        when: Some(|n| n.udplite),
        ..chart(
            "ipv4",
            "udplite_errors",
            "udplite",
            "IPv4 UDPLite Errors",
            "events/s",
            5305,
            "ipv4 UDPLite packets",
            &[
                dim("RcvbufErrors").incremental(|n| n.udplite_rcvbuf_errors.into()),
                dim("SndbufErrors")
                    .scale(-1, 1)
                    .incremental(|n| n.udplite_sndbuf_errors.into()),
                dim("InErrors").incremental(|n| n.udplite_in_errors.into()),
                dim("NoPorts").incremental(|n| n.udplite_no_ports.into()),
                dim("InCsumErrors").incremental(|n| n.udplite_in_csum_errors.into()),
                dim("IgnoredMulti").incremental(|n| Value::or_absent(n.udplite_ignored_multi)),
            ],
        )
    },
];

pub(super) static SNMP6_CHARTS: [ChartDef<Net>; 22] = [
    ChartDef {
        kind: ChartType::Area,
        ..chart(
            "system",
            "ipv6",
            "network",
            "IPv6 Bandwidth",
            "kilobits/s",
            502,
            "bandwidth",
            &[
                dim("received")
                    .scale(8, 1000)
                    .incremental(|n| n.ip6_in_octets.into()),
                dim("sent")
                    .scale(-8, 1000)
                    .incremental(|n| n.ip6_out_octets.into()),
            ],
        )
    },
    chart(
        "ipv6",
        "packets",
        "packets",
        "IPv6 Packets",
        "packets/s",
        6000,
        "ipv6 packets",
        &[
            dim("received").incremental(|n| n.ip6_in_receives.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|n| n.ip6_out_requests.into()),
            dim("forwarded")
                .scale(-1, 1)
                .incremental(|n| n.ip6_out_forw_datagrams.into()),
            dim("delivered").incremental(|n| n.ip6_in_delivers.into()),
        ],
    ),
    chart(
        "ipv6",
        "fragsout",
        "fragments6",
        "IPv6 Fragments Sent",
        "packets/s",
        6355,
        "ipv6 fragments sent",
        &[
            dim("FragOKs")
                .named("ok")
                .incremental(|n| n.ip6_frag_o_ks.into()),
            dim("FragFails")
                .named("failed")
                .scale(-1, 1)
                .incremental(|n| n.ip6_frag_fails.into()),
            dim("FragCreates")
                .named("all")
                .incremental(|n| n.ip6_frag_creates.into()),
        ],
    ),
    chart(
        "ipv6",
        "fragsin",
        "fragments6",
        "IPv6 Fragments Reassembly",
        "packets/s",
        6350,
        "ipv6 fragments assembly",
        &[
            dim("ReasmOKs")
                .named("ok")
                .incremental(|n| n.ip6_reasm_o_ks.into()),
            dim("ReasmFails")
                .named("failed")
                .scale(-1, 1)
                .incremental(|n| n.ip6_reasm_fails.into()),
            dim("ReasmTimeout")
                .named("timeout")
                .scale(-1, 1)
                .incremental(|n| n.ip6_reasm_timeout.into()),
            dim("ReasmReqds")
                .named("all")
                .incremental(|n| n.ip6_reasm_reqds.into()),
        ],
    ),
    chart(
        "ipv6",
        "errors",
        "errors",
        "IPv6 Errors",
        "packets/s",
        6005,
        "ipv6 errors",
        &[
            dim("InDiscards").incremental(|n| n.ip6_in_discards.into()),
            dim("OutDiscards")
                .scale(-1, 1)
                .incremental(|n| n.ip6_out_discards.into()),
            dim("InHdrErrors").incremental(|n| n.ip6_in_hdr_errors.into()),
            dim("InAddrErrors").incremental(|n| n.ip6_in_addr_errors.into()),
            dim("InUnknownProtos").incremental(|n| n.ip6_in_unknown_protos.into()),
            dim("InTooBigErrors").incremental(|n| n.ip6_in_too_big_errors.into()),
            dim("InTruncatedPkts").incremental(|n| n.ip6_in_truncated_pkts.into()),
            dim("InNoRoutes").incremental(|n| n.ip6_in_no_routes.into()),
            dim("OutNoRoutes")
                .scale(-1, 1)
                .incremental(|n| n.ip6_out_no_routes.into()),
        ],
    ),
    chart(
        "ipv6",
        "udppackets",
        "udp6",
        "IPv6 UDP Packets",
        "packets/s",
        6205,
        "ipv6 UDP packets",
        &[
            dim("received").incremental(|n| n.udp6_in_datagrams.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|n| n.udp6_out_datagrams.into()),
        ],
    ),
    chart(
        "ipv6",
        "udperrors",
        "udp6",
        "IPv6 UDP Errors",
        "events/s",
        6210,
        "ipv6 UDP errors",
        &[
            dim("RcvbufErrors").incremental(|n| n.udp6_rcvbuf_errors.into()),
            dim("SndbufErrors")
                .scale(-1, 1)
                .incremental(|n| n.udp6_sndbuf_errors.into()),
            dim("InErrors").incremental(|n| n.udp6_in_errors.into()),
            dim("NoPorts").incremental(|n| n.udp6_no_ports.into()),
            dim("InCsumErrors").incremental(|n| n.udp6_in_csum_errors.into()),
            dim("IgnoredMulti").incremental(|n| Value::or_absent(n.udp6_ignored_multi)),
        ],
    ),
    ChartDef {
        when: Some(|n| n.udplite6),
        ..chart(
            "ipv6",
            "udplitepackets",
            "udplite6",
            "IPv6 UDPlite Packets",
            "packets/s",
            6255,
            "ipv6 UDPlite packets",
            &[
                dim("received").incremental(|n| n.udp_lite6_in_datagrams.into()),
                dim("sent")
                    .scale(-1, 1)
                    .incremental(|n| n.udp_lite6_out_datagrams.into()),
            ],
        )
    },
    ChartDef {
        when: Some(|n| n.udplite6),
        ..chart(
            "ipv6",
            "udpliteerrors",
            "udplite6",
            "IPv6 UDP Lite Errors",
            "events/s",
            6260,
            "ipv6 UDPlite errors",
            &[
                dim("RcvbufErrors").incremental(|n| n.udp_lite6_rcvbuf_errors.into()),
                dim("SndbufErrors")
                    .scale(-1, 1)
                    .incremental(|n| n.udp_lite6_sndbuf_errors.into()),
                dim("InErrors").incremental(|n| n.udp_lite6_in_errors.into()),
                dim("NoPorts").incremental(|n| n.udp_lite6_no_ports.into()),
                dim("InCsumErrors").incremental(|n| n.udp_lite6_in_csum_errors.into()),
            ],
        )
    },
    ChartDef {
        kind: ChartType::Area,
        ..chart(
            "ipv6",
            "mcast",
            "multicast6",
            "IPv6 Multicast Bandwidth",
            "kilobits/s",
            6100,
            "multicast bandwidth",
            &[
                dim("received")
                    .scale(8, 1000)
                    .incremental(|n| n.ip6_in_mcast_octets.into()),
                dim("sent")
                    .scale(-8, 1000)
                    .incremental(|n| n.ip6_out_mcast_octets.into()),
            ],
        )
    },
    ChartDef {
        kind: ChartType::Area,
        ..chart(
            "ipv6",
            "bcast",
            "broadcast6",
            "IPv6 Broadcast Bandwidth",
            "kilobits/s",
            6050,
            "broadcast bandwidth",
            &[
                dim("received")
                    .scale(8, 1000)
                    .incremental(|n| n.ip6_in_bcast_octets.into()),
                dim("sent")
                    .scale(-8, 1000)
                    .incremental(|n| n.ip6_out_bcast_octets.into()),
            ],
        )
    },
    chart(
        "ipv6",
        "mcastpkts",
        "multicast6",
        "IPv6 Multicast Packets",
        "packets/s",
        6105,
        "multicast packets",
        &[
            dim("received").incremental(|n| n.ip6_in_mcast_pkts.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|n| n.ip6_out_mcast_pkts.into()),
        ],
    ),
    chart(
        "ipv6",
        "icmp",
        "icmp6",
        "IPv6 ICMP Messages",
        "messages/s",
        6150,
        "icmp",
        &[
            dim("received").incremental(|n| n.icmp6_in_msgs.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_msgs.into()),
        ],
    ),
    chart(
        "ipv6",
        "icmpredir",
        "icmp6",
        "IPv6 ICMP Redirects",
        "redirects/s",
        6155,
        "icmp redirects",
        &[
            dim("received").incremental(|n| n.icmp6_in_redirects.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_redirects.into()),
        ],
    ),
    chart(
        "ipv6",
        "icmperrors",
        "icmp6",
        "IPv6 ICMP Errors",
        "errors/s",
        6160,
        "icmp errors",
        &[
            dim("InErrors").incremental(|n| n.icmp6_in_errors.into()),
            dim("OutErrors")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_errors.into()),
            dim("InCsumErrors").incremental(|n| n.icmp6_in_csum_errors.into()),
            dim("InDestUnreachs").incremental(|n| n.icmp6_in_dest_unreachs.into()),
            dim("InPktTooBigs").incremental(|n| n.icmp6_in_pkt_too_bigs.into()),
            dim("InTimeExcds").incremental(|n| n.icmp6_in_time_excds.into()),
            dim("InParmProblems").incremental(|n| n.icmp6_in_parm_problems.into()),
            dim("OutDestUnreachs")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_dest_unreachs.into()),
            dim("OutPktTooBigs")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_pkt_too_bigs.into()),
            dim("OutTimeExcds")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_time_excds.into()),
            dim("OutParmProblems")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_parm_problems.into()),
        ],
    ),
    chart(
        "ipv6",
        "icmpechos",
        "icmp6",
        "IPv6 ICMP Echo",
        "messages/s",
        6165,
        "icmp echos",
        &[
            dim("InEchos").incremental(|n| n.icmp6_in_echos.into()),
            dim("OutEchos")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_echos.into()),
            dim("InEchoReplies").incremental(|n| n.icmp6_in_echo_replies.into()),
            dim("OutEchoReplies")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_echo_replies.into()),
        ],
    ),
    chart(
        "ipv6",
        "groupmemb",
        "icmp6",
        "IPv6 ICMP Group Membership",
        "messages/s",
        6170,
        "icmp group membership",
        &[
            dim("InQueries").incremental(|n| n.icmp6_in_group_memb_queries.into()),
            dim("OutQueries")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_group_memb_queries.into()),
            dim("InResponses").incremental(|n| n.icmp6_in_group_memb_responses.into()),
            dim("OutResponses")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_group_memb_responses.into()),
            dim("InReductions").incremental(|n| n.icmp6_in_group_memb_reductions.into()),
            dim("OutReductions")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_group_memb_reductions.into()),
        ],
    ),
    chart(
        "ipv6",
        "icmprouter",
        "icmp6",
        "IPv6 Router Messages",
        "messages/s",
        6180,
        "icmp router",
        &[
            dim("InSolicits").incremental(|n| n.icmp6_in_router_solicits.into()),
            dim("OutSolicits")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_router_solicits.into()),
            dim("InAdvertisements").incremental(|n| n.icmp6_in_router_advertisements.into()),
            dim("OutAdvertisements")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_router_advertisements.into()),
        ],
    ),
    chart(
        "ipv6",
        "icmpneighbor",
        "icmp6",
        "IPv6 Neighbor Messages",
        "messages/s",
        6185,
        "icmp neighbor",
        &[
            dim("InSolicits").incremental(|n| n.icmp6_in_neighbor_solicits.into()),
            dim("OutSolicits")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_neighbor_solicits.into()),
            dim("InAdvertisements").incremental(|n| n.icmp6_in_neighbor_advertisements.into()),
            dim("OutAdvertisements")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_neighbor_advertisements.into()),
        ],
    ),
    chart(
        "ipv6",
        "icmpmldv2",
        "icmp6",
        "IPv6 ICMP MLDv2 Reports",
        "reports/s",
        6190,
        "icmp mldv2",
        &[
            dim("received").incremental(|n| n.icmp6_in_ml_dv2_reports.into()),
            dim("sent")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_ml_dv2_reports.into()),
        ],
    ),
    chart(
        "ipv6",
        "icmptypes",
        "icmp6",
        "IPv6 ICMP Types",
        "messages/s",
        6195,
        "icmp types",
        &[
            dim("InType1").incremental(|n| n.icmp6_in_type1.into()),
            dim("InType128").incremental(|n| n.icmp6_in_type128.into()),
            dim("InType129").incremental(|n| n.icmp6_in_type129.into()),
            dim("InType136").incremental(|n| n.icmp6_in_type136.into()),
            dim("OutType1")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_type1.into()),
            dim("OutType128")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_type128.into()),
            dim("OutType129")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_type129.into()),
            dim("OutType133")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_type133.into()),
            dim("OutType135")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_type135.into()),
            dim("OutType143")
                .scale(-1, 1)
                .incremental(|n| n.icmp6_out_type143.into()),
        ],
    ),
    chart(
        "ipv6",
        "ect",
        "packets",
        "IPv6 ECT Packets",
        "packets/s",
        6300,
        "ect",
        &[
            dim("InNoECTPkts").incremental(|n| n.ip6_in_no_ect_pkts.into()),
            dim("InECT1Pkts").incremental(|n| n.ip6_in_ect1_pkts.into()),
            dim("InECT0Pkts").incremental(|n| n.ip6_in_ect0_pkts.into()),
            dim("InCEPkts").incremental(|n| n.ip6_in_ce_pkts.into()),
        ],
    ),
];
