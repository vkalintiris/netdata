// SPDX-License-Identifier: GPL-3.0-or-later
//! What is read from the three files.

use crate::Key;

/// From each key of a file, the counter that keeps its value: one table for each section, or for the whole file.
macro_rules! counters {
    ($($table:ident { $($key:literal => $field:ident $($some:ident)?,)* })*) => {
        /// The counters of the three files. A key that a kernel does not have stays zero, or None for those marked `some`.
        #[derive(Default)]
        pub(super) struct Net {
            $($(pub(super) $field: counters!(@type $($some)?),)*)*
            /// Negative when there is no limit.
            pub(super) max_conn: i64,
            /// The files list UDP-Lite; Linux 7.1 removed it.
            pub(super) udplite: bool,
            pub(super) udplite6: bool,
        }

        $(pub(super) static $table: &[Key<Net>] =
            &[$(($key, |n, v| n.$field = counters!(@value v $($some)?)),)*];)*
    };
    (@type) => { u64 };
    (@type some) => { Option<u64> };
    (@value $v:ident) => { $v };
    (@value $v:ident some) => { Some($v) };
}

counters! {
    IP_EXT {
        "InOctets" => ipext_in_octets,
        "OutOctets" => ipext_out_octets,
        "InNoRoutes" => ipext_in_no_routes,
        "InTruncatedPkts" => ipext_in_truncated_pkts,
        "InCsumErrors" => ipext_in_csum_errors,
        "InMcastOctets" => ipext_in_mcast_octets,
        "OutMcastOctets" => ipext_out_mcast_octets,
        "InMcastPkts" => ipext_in_mcast_pkts,
        "OutMcastPkts" => ipext_out_mcast_pkts,
        "InBcastOctets" => ipext_in_bcast_octets,
        "OutBcastOctets" => ipext_out_bcast_octets,
        "InBcastPkts" => ipext_in_bcast_pkts,
        "OutBcastPkts" => ipext_out_bcast_pkts,
        "InNoECTPkts" => ipext_in_no_ect_pkts,
        "InECT1Pkts" => ipext_in_ect1_pkts,
        "InECT0Pkts" => ipext_in_ect0_pkts,
        "InCEPkts" => ipext_in_ce_pkts,
    }

    TCP_EXT {
        "TCPFACKReorder" => tcpext_tcpfack_reorder some,
        "TCPSACKReorder" => tcpext_tcpsack_reorder,
        "TCPRenoReorder" => tcpext_tcp_reno_reorder,
        "TCPTSReorder" => tcpext_tcpts_reorder,
        "SyncookiesSent" => tcpext_syncookies_sent,
        "SyncookiesRecv" => tcpext_syncookies_recv,
        "SyncookiesFailed" => tcpext_syncookies_failed,
        "TCPOFOQueue" => tcpext_tcpofo_queue,
        "TCPOFODrop" => tcpext_tcpofo_drop,
        "TCPOFOMerge" => tcpext_tcpofo_merge,
        "OfoPruned" => tcpext_ofo_pruned,
        "TCPAbortOnData" => tcpext_tcp_abort_on_data,
        "TCPAbortOnClose" => tcpext_tcp_abort_on_close,
        "TCPAbortOnMemory" => tcpext_tcp_abort_on_memory,
        "TCPAbortOnTimeout" => tcpext_tcp_abort_on_timeout,
        "TCPAbortOnLinger" => tcpext_tcp_abort_on_linger,
        "TCPAbortFailed" => tcpext_tcp_abort_failed,
        "TCPMemoryPressures" => tcpext_tcp_memory_pressures,
        "ListenOverflows" => tcpext_listen_overflows,
        "ListenDrops" => tcpext_listen_drops,
        "TCPReqQFullDrop" => tcpext_tcp_req_q_full_drop,
        "TCPReqQFullDoCookies" => tcpext_tcp_req_q_full_do_cookies,
        "TCPSynRetrans" => tcpext_tcp_syn_retrans,
    }

    IP {
        "InReceives" => ip_in_receives,
        "InHdrErrors" => ip_in_hdr_errors,
        "InAddrErrors" => ip_in_addr_errors,
        "ForwDatagrams" => ip_forw_datagrams,
        "InUnknownProtos" => ip_in_unknown_protos,
        "InDiscards" => ip_in_discards,
        "InDelivers" => ip_in_delivers,
        "OutRequests" => ip_out_requests,
        "OutDiscards" => ip_out_discards,
        "OutNoRoutes" => ip_out_no_routes,
        "ReasmReqds" => ip_reasm_reqds,
        "ReasmOKs" => ip_reasm_o_ks,
        "ReasmFails" => ip_reasm_fails,
        "FragOKs" => ip_frag_o_ks,
        "FragFails" => ip_frag_fails,
        "FragCreates" => ip_frag_creates,
    }

    ICMP {
        "InMsgs" => icmp_in_msgs,
        "OutMsgs" => icmp_out_msgs,
        "InErrors" => icmp_in_errors,
        "OutErrors" => icmp_out_errors,
        "InCsumErrors" => icmp_in_csum_errors,
    }

    ICMP_MSG {
        "InType0" => icmpmsg_in_echo_reps,
        "OutType0" => icmpmsg_out_echo_reps,
        "InType3" => icmpmsg_in_dest_unreachs,
        "OutType3" => icmpmsg_out_dest_unreachs,
        "InType5" => icmpmsg_in_redirects,
        "OutType5" => icmpmsg_out_redirects,
        "InType8" => icmpmsg_in_echos,
        "OutType8" => icmpmsg_out_echos,
        "InType9" => icmpmsg_in_router_advert,
        "OutType9" => icmpmsg_out_router_advert,
        "InType10" => icmpmsg_in_router_select,
        "OutType10" => icmpmsg_out_router_select,
        "InType11" => icmpmsg_in_time_excds,
        "OutType11" => icmpmsg_out_time_excds,
        "InType12" => icmpmsg_in_parm_probs,
        "OutType12" => icmpmsg_out_parm_probs,
        "InType13" => icmpmsg_in_timestamps,
        "OutType13" => icmpmsg_out_timestamps,
        "InType14" => icmpmsg_in_timestamp_reps,
        "OutType14" => icmpmsg_out_timestamp_reps,
    }

    TCP {
        "ActiveOpens" => tcp_active_opens,
        "PassiveOpens" => tcp_passive_opens,
        "AttemptFails" => tcp_attempt_fails,
        "EstabResets" => tcp_estab_resets,
        "CurrEstab" => tcp_curr_estab,
        "InSegs" => tcp_in_segs,
        "OutSegs" => tcp_out_segs,
        "RetransSegs" => tcp_retrans_segs,
        "InErrs" => tcp_in_errs,
        "OutRsts" => tcp_out_rsts,
        "InCsumErrors" => tcp_in_csum_errors,
    }

    UDP {
        "InDatagrams" => udp_in_datagrams,
        "NoPorts" => udp_no_ports,
        "InErrors" => udp_in_errors,
        "OutDatagrams" => udp_out_datagrams,
        "RcvbufErrors" => udp_rcvbuf_errors,
        "SndbufErrors" => udp_sndbuf_errors,
        "InCsumErrors" => udp_in_csum_errors,
        "IgnoredMulti" => udp_ignored_multi some,
    }

    UDP_LITE {
        "InDatagrams" => udplite_in_datagrams,
        "NoPorts" => udplite_no_ports,
        "InErrors" => udplite_in_errors,
        "OutDatagrams" => udplite_out_datagrams,
        "RcvbufErrors" => udplite_rcvbuf_errors,
        "SndbufErrors" => udplite_sndbuf_errors,
        "InCsumErrors" => udplite_in_csum_errors,
        "IgnoredMulti" => udplite_ignored_multi some,
    }

    SNMP6 {
        "Ip6InReceives" => ip6_in_receives,
        "Ip6InHdrErrors" => ip6_in_hdr_errors,
        "Ip6InTooBigErrors" => ip6_in_too_big_errors,
        "Ip6InNoRoutes" => ip6_in_no_routes,
        "Ip6InAddrErrors" => ip6_in_addr_errors,
        "Ip6InUnknownProtos" => ip6_in_unknown_protos,
        "Ip6InTruncatedPkts" => ip6_in_truncated_pkts,
        "Ip6InDiscards" => ip6_in_discards,
        "Ip6InDelivers" => ip6_in_delivers,
        "Ip6OutForwDatagrams" => ip6_out_forw_datagrams,
        "Ip6OutRequests" => ip6_out_requests,
        "Ip6OutDiscards" => ip6_out_discards,
        "Ip6OutNoRoutes" => ip6_out_no_routes,
        "Ip6ReasmTimeout" => ip6_reasm_timeout,
        "Ip6ReasmReqds" => ip6_reasm_reqds,
        "Ip6ReasmOKs" => ip6_reasm_o_ks,
        "Ip6ReasmFails" => ip6_reasm_fails,
        "Ip6FragOKs" => ip6_frag_o_ks,
        "Ip6FragFails" => ip6_frag_fails,
        "Ip6FragCreates" => ip6_frag_creates,
        "Ip6InMcastPkts" => ip6_in_mcast_pkts,
        "Ip6OutMcastPkts" => ip6_out_mcast_pkts,
        "Ip6InOctets" => ip6_in_octets,
        "Ip6OutOctets" => ip6_out_octets,
        "Ip6InMcastOctets" => ip6_in_mcast_octets,
        "Ip6OutMcastOctets" => ip6_out_mcast_octets,
        "Ip6InBcastOctets" => ip6_in_bcast_octets,
        "Ip6OutBcastOctets" => ip6_out_bcast_octets,
        "Ip6InNoECTPkts" => ip6_in_no_ect_pkts,
        "Ip6InECT1Pkts" => ip6_in_ect1_pkts,
        "Ip6InECT0Pkts" => ip6_in_ect0_pkts,
        "Ip6InCEPkts" => ip6_in_ce_pkts,
        "Icmp6InMsgs" => icmp6_in_msgs,
        "Icmp6InErrors" => icmp6_in_errors,
        "Icmp6OutMsgs" => icmp6_out_msgs,
        "Icmp6OutErrors" => icmp6_out_errors,
        "Icmp6InCsumErrors" => icmp6_in_csum_errors,
        "Icmp6InDestUnreachs" => icmp6_in_dest_unreachs,
        "Icmp6InPktTooBigs" => icmp6_in_pkt_too_bigs,
        "Icmp6InTimeExcds" => icmp6_in_time_excds,
        "Icmp6InParmProblems" => icmp6_in_parm_problems,
        "Icmp6InEchos" => icmp6_in_echos,
        "Icmp6InEchoReplies" => icmp6_in_echo_replies,
        "Icmp6InGroupMembQueries" => icmp6_in_group_memb_queries,
        "Icmp6InGroupMembResponses" => icmp6_in_group_memb_responses,
        "Icmp6InGroupMembReductions" => icmp6_in_group_memb_reductions,
        "Icmp6InRouterSolicits" => icmp6_in_router_solicits,
        "Icmp6InRouterAdvertisements" => icmp6_in_router_advertisements,
        "Icmp6InNeighborSolicits" => icmp6_in_neighbor_solicits,
        "Icmp6InNeighborAdvertisements" => icmp6_in_neighbor_advertisements,
        "Icmp6InRedirects" => icmp6_in_redirects,
        "Icmp6InMLDv2Reports" => icmp6_in_ml_dv2_reports,
        "Icmp6OutDestUnreachs" => icmp6_out_dest_unreachs,
        "Icmp6OutPktTooBigs" => icmp6_out_pkt_too_bigs,
        "Icmp6OutTimeExcds" => icmp6_out_time_excds,
        "Icmp6OutParmProblems" => icmp6_out_parm_problems,
        "Icmp6OutEchos" => icmp6_out_echos,
        "Icmp6OutEchoReplies" => icmp6_out_echo_replies,
        "Icmp6OutGroupMembQueries" => icmp6_out_group_memb_queries,
        "Icmp6OutGroupMembResponses" => icmp6_out_group_memb_responses,
        "Icmp6OutGroupMembReductions" => icmp6_out_group_memb_reductions,
        "Icmp6OutRouterSolicits" => icmp6_out_router_solicits,
        "Icmp6OutRouterAdvertisements" => icmp6_out_router_advertisements,
        "Icmp6OutNeighborSolicits" => icmp6_out_neighbor_solicits,
        "Icmp6OutNeighborAdvertisements" => icmp6_out_neighbor_advertisements,
        "Icmp6OutRedirects" => icmp6_out_redirects,
        "Icmp6OutMLDv2Reports" => icmp6_out_ml_dv2_reports,
        "Icmp6InType1" => icmp6_in_type1,
        "Icmp6InType128" => icmp6_in_type128,
        "Icmp6InType129" => icmp6_in_type129,
        "Icmp6InType136" => icmp6_in_type136,
        "Icmp6OutType1" => icmp6_out_type1,
        "Icmp6OutType128" => icmp6_out_type128,
        "Icmp6OutType129" => icmp6_out_type129,
        "Icmp6OutType133" => icmp6_out_type133,
        "Icmp6OutType135" => icmp6_out_type135,
        "Icmp6OutType143" => icmp6_out_type143,
        "Udp6InDatagrams" => udp6_in_datagrams,
        "Udp6NoPorts" => udp6_no_ports,
        "Udp6InErrors" => udp6_in_errors,
        "Udp6OutDatagrams" => udp6_out_datagrams,
        "Udp6RcvbufErrors" => udp6_rcvbuf_errors,
        "Udp6SndbufErrors" => udp6_sndbuf_errors,
        "Udp6InCsumErrors" => udp6_in_csum_errors,
        "Udp6IgnoredMulti" => udp6_ignored_multi some,
        "UdpLite6InDatagrams" => udp_lite6_in_datagrams,
        "UdpLite6NoPorts" => udp_lite6_no_ports,
        "UdpLite6InErrors" => udp_lite6_in_errors,
        "UdpLite6OutDatagrams" => udp_lite6_out_datagrams,
        "UdpLite6RcvbufErrors" => udp_lite6_rcvbuf_errors,
        "UdpLite6SndbufErrors" => udp_lite6_sndbuf_errors,
        "UdpLite6InCsumErrors" => udp_lite6_in_csum_errors,
    }
}
