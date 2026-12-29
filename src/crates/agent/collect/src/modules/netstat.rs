// SPDX-License-Identifier: GPL-3.0-or-later
//! `/proc/net/netstat`, `/proc/net/snmp` and `/proc/net/snmp6`.

use nd_base::ChartType;

use crate::{
    ChartDef, Charts, Cx, Env, Failure, Instance, KeptFile, Key, Keys, Module, ModuleDef,
    Separators, Start, Switch, Toggle, dim, signed,
};

pub(super) const MODULE: ModuleDef =
    ModuleDef::proc("/proc/net/netstat", "netstat", Start::Module(start));

const SNMP_SECTION: &str = "plugin:proc:/proc/net/snmp";
const SNMP6_SECTION: &str = "plugin:proc:/proc/net/snmp6";
const WORDS: Separators = Separators::new(":");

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

/// The counters of the three files. A key that a kernel does not have stays zero.
#[derive(Default)]
struct Net {
    ip6_in_receives: u64,
    ip6_in_hdr_errors: u64,
    ip6_in_too_big_errors: u64,
    ip6_in_no_routes: u64,
    ip6_in_addr_errors: u64,
    ip6_in_unknown_protos: u64,
    ip6_in_truncated_pkts: u64,
    ip6_in_discards: u64,
    ip6_in_delivers: u64,
    ip6_out_forw_datagrams: u64,
    ip6_out_requests: u64,
    ip6_out_discards: u64,
    ip6_out_no_routes: u64,
    ip6_reasm_timeout: u64,
    ip6_reasm_reqds: u64,
    ip6_reasm_o_ks: u64,
    ip6_reasm_fails: u64,
    ip6_frag_o_ks: u64,
    ip6_frag_fails: u64,
    ip6_frag_creates: u64,
    ip6_in_mcast_pkts: u64,
    ip6_out_mcast_pkts: u64,
    ip6_in_octets: u64,
    ip6_out_octets: u64,
    ip6_in_mcast_octets: u64,
    ip6_out_mcast_octets: u64,
    ip6_in_bcast_octets: u64,
    ip6_out_bcast_octets: u64,
    ip6_in_no_ect_pkts: u64,
    ip6_in_ect1_pkts: u64,
    ip6_in_ect0_pkts: u64,
    ip6_in_ce_pkts: u64,
    icmp6_in_msgs: u64,
    icmp6_in_errors: u64,
    icmp6_out_msgs: u64,
    icmp6_out_errors: u64,
    icmp6_in_csum_errors: u64,
    icmp6_in_dest_unreachs: u64,
    icmp6_in_pkt_too_bigs: u64,
    icmp6_in_time_excds: u64,
    icmp6_in_parm_problems: u64,
    icmp6_in_echos: u64,
    icmp6_in_echo_replies: u64,
    icmp6_in_group_memb_queries: u64,
    icmp6_in_group_memb_responses: u64,
    icmp6_in_group_memb_reductions: u64,
    icmp6_in_router_solicits: u64,
    icmp6_in_router_advertisements: u64,
    icmp6_in_neighbor_solicits: u64,
    icmp6_in_neighbor_advertisements: u64,
    icmp6_in_redirects: u64,
    icmp6_in_ml_dv2_reports: u64,
    icmp6_out_dest_unreachs: u64,
    icmp6_out_pkt_too_bigs: u64,
    icmp6_out_time_excds: u64,
    icmp6_out_parm_problems: u64,
    icmp6_out_echos: u64,
    icmp6_out_echo_replies: u64,
    icmp6_out_group_memb_queries: u64,
    icmp6_out_group_memb_responses: u64,
    icmp6_out_group_memb_reductions: u64,
    icmp6_out_router_solicits: u64,
    icmp6_out_router_advertisements: u64,
    icmp6_out_neighbor_solicits: u64,
    icmp6_out_neighbor_advertisements: u64,
    icmp6_out_redirects: u64,
    icmp6_out_ml_dv2_reports: u64,
    icmp6_in_type1: u64,
    icmp6_in_type128: u64,
    icmp6_in_type129: u64,
    icmp6_in_type136: u64,
    icmp6_out_type1: u64,
    icmp6_out_type128: u64,
    icmp6_out_type129: u64,
    icmp6_out_type133: u64,
    icmp6_out_type135: u64,
    icmp6_out_type143: u64,
    udp6_in_datagrams: u64,
    udp6_no_ports: u64,
    udp6_in_errors: u64,
    udp6_out_datagrams: u64,
    udp6_rcvbuf_errors: u64,
    udp6_sndbuf_errors: u64,
    udp6_in_csum_errors: u64,
    udp6_ignored_multi: u64,
    udp_lite6_in_datagrams: u64,
    udp_lite6_no_ports: u64,
    udp_lite6_in_errors: u64,
    udp_lite6_out_datagrams: u64,
    udp_lite6_rcvbuf_errors: u64,
    udp_lite6_sndbuf_errors: u64,
    udp_lite6_in_csum_errors: u64,
    ipext_in_octets: u64,
    ipext_out_octets: u64,
    ipext_in_no_routes: u64,
    ipext_in_truncated_pkts: u64,
    ipext_in_csum_errors: u64,
    ipext_in_mcast_octets: u64,
    ipext_out_mcast_octets: u64,
    ipext_in_mcast_pkts: u64,
    ipext_out_mcast_pkts: u64,
    ipext_in_bcast_octets: u64,
    ipext_out_bcast_octets: u64,
    ipext_in_bcast_pkts: u64,
    ipext_out_bcast_pkts: u64,
    ipext_in_no_ect_pkts: u64,
    ipext_in_ect1_pkts: u64,
    ipext_in_ect0_pkts: u64,
    ipext_in_ce_pkts: u64,
    tcpext_tcpfack_reorder: u64,
    tcpext_tcpsack_reorder: u64,
    tcpext_tcp_reno_reorder: u64,
    tcpext_tcpts_reorder: u64,
    tcpext_syncookies_sent: u64,
    tcpext_syncookies_recv: u64,
    tcpext_syncookies_failed: u64,
    tcpext_tcpofo_queue: u64,
    tcpext_tcpofo_drop: u64,
    tcpext_tcpofo_merge: u64,
    tcpext_ofo_pruned: u64,
    tcpext_tcp_abort_on_data: u64,
    tcpext_tcp_abort_on_close: u64,
    tcpext_tcp_abort_on_memory: u64,
    tcpext_tcp_abort_on_timeout: u64,
    tcpext_tcp_abort_on_linger: u64,
    tcpext_tcp_abort_failed: u64,
    tcpext_tcp_memory_pressures: u64,
    tcpext_listen_overflows: u64,
    tcpext_listen_drops: u64,
    tcpext_tcp_req_q_full_drop: u64,
    tcpext_tcp_req_q_full_do_cookies: u64,
    tcpext_tcp_syn_retrans: u64,
    ip_in_receives: u64,
    ip_in_hdr_errors: u64,
    ip_in_addr_errors: u64,
    ip_forw_datagrams: u64,
    ip_in_unknown_protos: u64,
    ip_in_discards: u64,
    ip_in_delivers: u64,
    ip_out_requests: u64,
    ip_out_discards: u64,
    ip_out_no_routes: u64,
    ip_reasm_reqds: u64,
    ip_reasm_o_ks: u64,
    ip_reasm_fails: u64,
    ip_frag_o_ks: u64,
    ip_frag_fails: u64,
    ip_frag_creates: u64,
    icmp_in_msgs: u64,
    icmp_out_msgs: u64,
    icmp_in_errors: u64,
    icmp_out_errors: u64,
    icmp_in_csum_errors: u64,
    icmpmsg_in_echo_reps: u64,
    icmpmsg_out_echo_reps: u64,
    icmpmsg_in_dest_unreachs: u64,
    icmpmsg_out_dest_unreachs: u64,
    icmpmsg_in_redirects: u64,
    icmpmsg_out_redirects: u64,
    icmpmsg_in_echos: u64,
    icmpmsg_out_echos: u64,
    icmpmsg_in_router_advert: u64,
    icmpmsg_out_router_advert: u64,
    icmpmsg_in_router_select: u64,
    icmpmsg_out_router_select: u64,
    icmpmsg_in_time_excds: u64,
    icmpmsg_out_time_excds: u64,
    icmpmsg_in_parm_probs: u64,
    icmpmsg_out_parm_probs: u64,
    icmpmsg_in_timestamps: u64,
    icmpmsg_out_timestamps: u64,
    icmpmsg_in_timestamp_reps: u64,
    icmpmsg_out_timestamp_reps: u64,
    tcp_active_opens: u64,
    tcp_passive_opens: u64,
    tcp_attempt_fails: u64,
    tcp_estab_resets: u64,
    tcp_curr_estab: u64,
    tcp_in_segs: u64,
    tcp_out_segs: u64,
    tcp_retrans_segs: u64,
    tcp_in_errs: u64,
    tcp_out_rsts: u64,
    tcp_in_csum_errors: u64,
    udp_in_datagrams: u64,
    udp_no_ports: u64,
    udp_in_errors: u64,
    udp_out_datagrams: u64,
    udp_rcvbuf_errors: u64,
    udp_sndbuf_errors: u64,
    udp_in_csum_errors: u64,
    udp_ignored_multi: u64,
    udplite_in_datagrams: u64,
    udplite_no_ports: u64,
    udplite_in_errors: u64,
    udplite_out_datagrams: u64,
    udplite_rcvbuf_errors: u64,
    udplite_sndbuf_errors: u64,
    udplite_in_csum_errors: u64,
    udplite_ignored_multi: u64,
    /// Negative when there is no limit.
    max_conn: i64,
}

static IP_EXT: &[Key<Net>] = &[
    ("InOctets", |n, v| n.ipext_in_octets = v),
    ("OutOctets", |n, v| n.ipext_out_octets = v),
    ("InNoRoutes", |n, v| n.ipext_in_no_routes = v),
    ("InTruncatedPkts", |n, v| n.ipext_in_truncated_pkts = v),
    ("InCsumErrors", |n, v| n.ipext_in_csum_errors = v),
    ("InMcastOctets", |n, v| n.ipext_in_mcast_octets = v),
    ("OutMcastOctets", |n, v| n.ipext_out_mcast_octets = v),
    ("InMcastPkts", |n, v| n.ipext_in_mcast_pkts = v),
    ("OutMcastPkts", |n, v| n.ipext_out_mcast_pkts = v),
    ("InBcastOctets", |n, v| n.ipext_in_bcast_octets = v),
    ("OutBcastOctets", |n, v| n.ipext_out_bcast_octets = v),
    ("InBcastPkts", |n, v| n.ipext_in_bcast_pkts = v),
    ("OutBcastPkts", |n, v| n.ipext_out_bcast_pkts = v),
    ("InNoECTPkts", |n, v| n.ipext_in_no_ect_pkts = v),
    ("InECT1Pkts", |n, v| n.ipext_in_ect1_pkts = v),
    ("InECT0Pkts", |n, v| n.ipext_in_ect0_pkts = v),
    ("InCEPkts", |n, v| n.ipext_in_ce_pkts = v),
];

static TCP_EXT: &[Key<Net>] = &[
    ("TCPFACKReorder", |n, v| n.tcpext_tcpfack_reorder = v),
    ("TCPSACKReorder", |n, v| n.tcpext_tcpsack_reorder = v),
    ("TCPRenoReorder", |n, v| n.tcpext_tcp_reno_reorder = v),
    ("TCPTSReorder", |n, v| n.tcpext_tcpts_reorder = v),
    ("SyncookiesSent", |n, v| n.tcpext_syncookies_sent = v),
    ("SyncookiesRecv", |n, v| n.tcpext_syncookies_recv = v),
    ("SyncookiesFailed", |n, v| n.tcpext_syncookies_failed = v),
    ("TCPOFOQueue", |n, v| n.tcpext_tcpofo_queue = v),
    ("TCPOFODrop", |n, v| n.tcpext_tcpofo_drop = v),
    ("TCPOFOMerge", |n, v| n.tcpext_tcpofo_merge = v),
    ("OfoPruned", |n, v| n.tcpext_ofo_pruned = v),
    ("TCPAbortOnData", |n, v| n.tcpext_tcp_abort_on_data = v),
    ("TCPAbortOnClose", |n, v| n.tcpext_tcp_abort_on_close = v),
    ("TCPAbortOnMemory", |n, v| n.tcpext_tcp_abort_on_memory = v),
    ("TCPAbortOnTimeout", |n, v| {
        n.tcpext_tcp_abort_on_timeout = v
    }),
    ("TCPAbortOnLinger", |n, v| n.tcpext_tcp_abort_on_linger = v),
    ("TCPAbortFailed", |n, v| n.tcpext_tcp_abort_failed = v),
    ("TCPMemoryPressures", |n, v| {
        n.tcpext_tcp_memory_pressures = v
    }),
    ("ListenOverflows", |n, v| n.tcpext_listen_overflows = v),
    ("ListenDrops", |n, v| n.tcpext_listen_drops = v),
    ("TCPReqQFullDrop", |n, v| n.tcpext_tcp_req_q_full_drop = v),
    ("TCPReqQFullDoCookies", |n, v| {
        n.tcpext_tcp_req_q_full_do_cookies = v
    }),
    ("TCPSynRetrans", |n, v| n.tcpext_tcp_syn_retrans = v),
];

static IP: &[Key<Net>] = &[
    ("InReceives", |n, v| n.ip_in_receives = v),
    ("InHdrErrors", |n, v| n.ip_in_hdr_errors = v),
    ("InAddrErrors", |n, v| n.ip_in_addr_errors = v),
    ("ForwDatagrams", |n, v| n.ip_forw_datagrams = v),
    ("InUnknownProtos", |n, v| n.ip_in_unknown_protos = v),
    ("InDiscards", |n, v| n.ip_in_discards = v),
    ("InDelivers", |n, v| n.ip_in_delivers = v),
    ("OutRequests", |n, v| n.ip_out_requests = v),
    ("OutDiscards", |n, v| n.ip_out_discards = v),
    ("OutNoRoutes", |n, v| n.ip_out_no_routes = v),
    ("ReasmReqds", |n, v| n.ip_reasm_reqds = v),
    ("ReasmOKs", |n, v| n.ip_reasm_o_ks = v),
    ("ReasmFails", |n, v| n.ip_reasm_fails = v),
    ("FragOKs", |n, v| n.ip_frag_o_ks = v),
    ("FragFails", |n, v| n.ip_frag_fails = v),
    ("FragCreates", |n, v| n.ip_frag_creates = v),
];

static ICMP: &[Key<Net>] = &[
    ("InMsgs", |n, v| n.icmp_in_msgs = v),
    ("OutMsgs", |n, v| n.icmp_out_msgs = v),
    ("InErrors", |n, v| n.icmp_in_errors = v),
    ("OutErrors", |n, v| n.icmp_out_errors = v),
    ("InCsumErrors", |n, v| n.icmp_in_csum_errors = v),
];

static ICMP_MSG: &[Key<Net>] = &[
    ("InType0", |n, v| n.icmpmsg_in_echo_reps = v),
    ("OutType0", |n, v| n.icmpmsg_out_echo_reps = v),
    ("InType3", |n, v| n.icmpmsg_in_dest_unreachs = v),
    ("OutType3", |n, v| n.icmpmsg_out_dest_unreachs = v),
    ("InType5", |n, v| n.icmpmsg_in_redirects = v),
    ("OutType5", |n, v| n.icmpmsg_out_redirects = v),
    ("InType8", |n, v| n.icmpmsg_in_echos = v),
    ("OutType8", |n, v| n.icmpmsg_out_echos = v),
    ("InType9", |n, v| n.icmpmsg_in_router_advert = v),
    ("OutType9", |n, v| n.icmpmsg_out_router_advert = v),
    ("InType10", |n, v| n.icmpmsg_in_router_select = v),
    ("OutType10", |n, v| n.icmpmsg_out_router_select = v),
    ("InType11", |n, v| n.icmpmsg_in_time_excds = v),
    ("OutType11", |n, v| n.icmpmsg_out_time_excds = v),
    ("InType12", |n, v| n.icmpmsg_in_parm_probs = v),
    ("OutType12", |n, v| n.icmpmsg_out_parm_probs = v),
    ("InType13", |n, v| n.icmpmsg_in_timestamps = v),
    ("OutType13", |n, v| n.icmpmsg_out_timestamps = v),
    ("InType14", |n, v| n.icmpmsg_in_timestamp_reps = v),
    ("OutType14", |n, v| n.icmpmsg_out_timestamp_reps = v),
];

static TCP: &[Key<Net>] = &[
    ("ActiveOpens", |n, v| n.tcp_active_opens = v),
    ("PassiveOpens", |n, v| n.tcp_passive_opens = v),
    ("AttemptFails", |n, v| n.tcp_attempt_fails = v),
    ("EstabResets", |n, v| n.tcp_estab_resets = v),
    ("CurrEstab", |n, v| n.tcp_curr_estab = v),
    ("InSegs", |n, v| n.tcp_in_segs = v),
    ("OutSegs", |n, v| n.tcp_out_segs = v),
    ("RetransSegs", |n, v| n.tcp_retrans_segs = v),
    ("InErrs", |n, v| n.tcp_in_errs = v),
    ("OutRsts", |n, v| n.tcp_out_rsts = v),
    ("InCsumErrors", |n, v| n.tcp_in_csum_errors = v),
];

static UDP: &[Key<Net>] = &[
    ("InDatagrams", |n, v| n.udp_in_datagrams = v),
    ("NoPorts", |n, v| n.udp_no_ports = v),
    ("InErrors", |n, v| n.udp_in_errors = v),
    ("OutDatagrams", |n, v| n.udp_out_datagrams = v),
    ("RcvbufErrors", |n, v| n.udp_rcvbuf_errors = v),
    ("SndbufErrors", |n, v| n.udp_sndbuf_errors = v),
    ("InCsumErrors", |n, v| n.udp_in_csum_errors = v),
    ("IgnoredMulti", |n, v| n.udp_ignored_multi = v),
];

static UDP_LITE: &[Key<Net>] = &[
    ("InDatagrams", |n, v| n.udplite_in_datagrams = v),
    ("NoPorts", |n, v| n.udplite_no_ports = v),
    ("InErrors", |n, v| n.udplite_in_errors = v),
    ("OutDatagrams", |n, v| n.udplite_out_datagrams = v),
    ("RcvbufErrors", |n, v| n.udplite_rcvbuf_errors = v),
    ("SndbufErrors", |n, v| n.udplite_sndbuf_errors = v),
    ("InCsumErrors", |n, v| n.udplite_in_csum_errors = v),
    ("IgnoredMulti", |n, v| n.udplite_ignored_multi = v),
];

static SNMP6: &[Key<Net>] = &[
    ("Ip6InReceives", |n, v| n.ip6_in_receives = v),
    ("Ip6InHdrErrors", |n, v| n.ip6_in_hdr_errors = v),
    ("Ip6InTooBigErrors", |n, v| n.ip6_in_too_big_errors = v),
    ("Ip6InNoRoutes", |n, v| n.ip6_in_no_routes = v),
    ("Ip6InAddrErrors", |n, v| n.ip6_in_addr_errors = v),
    ("Ip6InUnknownProtos", |n, v| n.ip6_in_unknown_protos = v),
    ("Ip6InTruncatedPkts", |n, v| n.ip6_in_truncated_pkts = v),
    ("Ip6InDiscards", |n, v| n.ip6_in_discards = v),
    ("Ip6InDelivers", |n, v| n.ip6_in_delivers = v),
    ("Ip6OutForwDatagrams", |n, v| n.ip6_out_forw_datagrams = v),
    ("Ip6OutRequests", |n, v| n.ip6_out_requests = v),
    ("Ip6OutDiscards", |n, v| n.ip6_out_discards = v),
    ("Ip6OutNoRoutes", |n, v| n.ip6_out_no_routes = v),
    ("Ip6ReasmTimeout", |n, v| n.ip6_reasm_timeout = v),
    ("Ip6ReasmReqds", |n, v| n.ip6_reasm_reqds = v),
    ("Ip6ReasmOKs", |n, v| n.ip6_reasm_o_ks = v),
    ("Ip6ReasmFails", |n, v| n.ip6_reasm_fails = v),
    ("Ip6FragOKs", |n, v| n.ip6_frag_o_ks = v),
    ("Ip6FragFails", |n, v| n.ip6_frag_fails = v),
    ("Ip6FragCreates", |n, v| n.ip6_frag_creates = v),
    ("Ip6InMcastPkts", |n, v| n.ip6_in_mcast_pkts = v),
    ("Ip6OutMcastPkts", |n, v| n.ip6_out_mcast_pkts = v),
    ("Ip6InOctets", |n, v| n.ip6_in_octets = v),
    ("Ip6OutOctets", |n, v| n.ip6_out_octets = v),
    ("Ip6InMcastOctets", |n, v| n.ip6_in_mcast_octets = v),
    ("Ip6OutMcastOctets", |n, v| n.ip6_out_mcast_octets = v),
    ("Ip6InBcastOctets", |n, v| n.ip6_in_bcast_octets = v),
    ("Ip6OutBcastOctets", |n, v| n.ip6_out_bcast_octets = v),
    ("Ip6InNoECTPkts", |n, v| n.ip6_in_no_ect_pkts = v),
    ("Ip6InECT1Pkts", |n, v| n.ip6_in_ect1_pkts = v),
    ("Ip6InECT0Pkts", |n, v| n.ip6_in_ect0_pkts = v),
    ("Ip6InCEPkts", |n, v| n.ip6_in_ce_pkts = v),
    ("Icmp6InMsgs", |n, v| n.icmp6_in_msgs = v),
    ("Icmp6InErrors", |n, v| n.icmp6_in_errors = v),
    ("Icmp6OutMsgs", |n, v| n.icmp6_out_msgs = v),
    ("Icmp6OutErrors", |n, v| n.icmp6_out_errors = v),
    ("Icmp6InCsumErrors", |n, v| n.icmp6_in_csum_errors = v),
    ("Icmp6InDestUnreachs", |n, v| n.icmp6_in_dest_unreachs = v),
    ("Icmp6InPktTooBigs", |n, v| n.icmp6_in_pkt_too_bigs = v),
    ("Icmp6InTimeExcds", |n, v| n.icmp6_in_time_excds = v),
    ("Icmp6InParmProblems", |n, v| n.icmp6_in_parm_problems = v),
    ("Icmp6InEchos", |n, v| n.icmp6_in_echos = v),
    ("Icmp6InEchoReplies", |n, v| n.icmp6_in_echo_replies = v),
    ("Icmp6InGroupMembQueries", |n, v| {
        n.icmp6_in_group_memb_queries = v
    }),
    ("Icmp6InGroupMembResponses", |n, v| {
        n.icmp6_in_group_memb_responses = v
    }),
    ("Icmp6InGroupMembReductions", |n, v| {
        n.icmp6_in_group_memb_reductions = v
    }),
    ("Icmp6InRouterSolicits", |n, v| {
        n.icmp6_in_router_solicits = v
    }),
    ("Icmp6InRouterAdvertisements", |n, v| {
        n.icmp6_in_router_advertisements = v
    }),
    ("Icmp6InNeighborSolicits", |n, v| {
        n.icmp6_in_neighbor_solicits = v
    }),
    ("Icmp6InNeighborAdvertisements", |n, v| {
        n.icmp6_in_neighbor_advertisements = v
    }),
    ("Icmp6InRedirects", |n, v| n.icmp6_in_redirects = v),
    ("Icmp6InMLDv2Reports", |n, v| n.icmp6_in_ml_dv2_reports = v),
    ("Icmp6OutDestUnreachs", |n, v| n.icmp6_out_dest_unreachs = v),
    ("Icmp6OutPktTooBigs", |n, v| n.icmp6_out_pkt_too_bigs = v),
    ("Icmp6OutTimeExcds", |n, v| n.icmp6_out_time_excds = v),
    ("Icmp6OutParmProblems", |n, v| n.icmp6_out_parm_problems = v),
    ("Icmp6OutEchos", |n, v| n.icmp6_out_echos = v),
    ("Icmp6OutEchoReplies", |n, v| n.icmp6_out_echo_replies = v),
    ("Icmp6OutGroupMembQueries", |n, v| {
        n.icmp6_out_group_memb_queries = v
    }),
    ("Icmp6OutGroupMembResponses", |n, v| {
        n.icmp6_out_group_memb_responses = v
    }),
    ("Icmp6OutGroupMembReductions", |n, v| {
        n.icmp6_out_group_memb_reductions = v
    }),
    ("Icmp6OutRouterSolicits", |n, v| {
        n.icmp6_out_router_solicits = v
    }),
    ("Icmp6OutRouterAdvertisements", |n, v| {
        n.icmp6_out_router_advertisements = v
    }),
    ("Icmp6OutNeighborSolicits", |n, v| {
        n.icmp6_out_neighbor_solicits = v
    }),
    ("Icmp6OutNeighborAdvertisements", |n, v| {
        n.icmp6_out_neighbor_advertisements = v
    }),
    ("Icmp6OutRedirects", |n, v| n.icmp6_out_redirects = v),
    ("Icmp6OutMLDv2Reports", |n, v| {
        n.icmp6_out_ml_dv2_reports = v
    }),
    ("Icmp6InType1", |n, v| n.icmp6_in_type1 = v),
    ("Icmp6InType128", |n, v| n.icmp6_in_type128 = v),
    ("Icmp6InType129", |n, v| n.icmp6_in_type129 = v),
    ("Icmp6InType136", |n, v| n.icmp6_in_type136 = v),
    ("Icmp6OutType1", |n, v| n.icmp6_out_type1 = v),
    ("Icmp6OutType128", |n, v| n.icmp6_out_type128 = v),
    ("Icmp6OutType129", |n, v| n.icmp6_out_type129 = v),
    ("Icmp6OutType133", |n, v| n.icmp6_out_type133 = v),
    ("Icmp6OutType135", |n, v| n.icmp6_out_type135 = v),
    ("Icmp6OutType143", |n, v| n.icmp6_out_type143 = v),
    ("Udp6InDatagrams", |n, v| n.udp6_in_datagrams = v),
    ("Udp6NoPorts", |n, v| n.udp6_no_ports = v),
    ("Udp6InErrors", |n, v| n.udp6_in_errors = v),
    ("Udp6OutDatagrams", |n, v| n.udp6_out_datagrams = v),
    ("Udp6RcvbufErrors", |n, v| n.udp6_rcvbuf_errors = v),
    ("Udp6SndbufErrors", |n, v| n.udp6_sndbuf_errors = v),
    ("Udp6InCsumErrors", |n, v| n.udp6_in_csum_errors = v),
    ("Udp6IgnoredMulti", |n, v| n.udp6_ignored_multi = v),
    ("UdpLite6InDatagrams", |n, v| n.udp_lite6_in_datagrams = v),
    ("UdpLite6NoPorts", |n, v| n.udp_lite6_no_ports = v),
    ("UdpLite6InErrors", |n, v| n.udp_lite6_in_errors = v),
    ("UdpLite6OutDatagrams", |n, v| n.udp_lite6_out_datagrams = v),
    ("UdpLite6RcvbufErrors", |n, v| n.udp_lite6_rcvbuf_errors = v),
    ("UdpLite6SndbufErrors", |n, v| n.udp_lite6_sndbuf_errors = v),
    ("UdpLite6InCsumErrors", |n, v| {
        n.udp_lite6_in_csum_errors = v
    }),
];

static NETSTAT_CHARTS: [ChartDef<Net>; 13] = [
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
                .incremental(|n| n.tcpext_tcpfack_reorder.into()),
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

static SNMP_CHARTS: [ChartDef<Net>; 16] = [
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
            dim("IgnoredMulti").incremental(|n| n.udp_ignored_multi.into()),
        ],
    ),
    chart(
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
    ),
    chart(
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
            dim("IgnoredMulti").incremental(|n| n.udplite_ignored_multi.into()),
        ],
    ),
];

static SNMP6_CHARTS: [ChartDef<Net>; 22] = [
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
            dim("IgnoredMulti").incremental(|n| n.udp6_ignored_multi.into()),
        ],
    ),
    chart(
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
    ),
    chart(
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
    ),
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

/// The sections of a file of pairs of lines, with the keys that are read from each.
type Sections = [(&'static str, Keys<Net>)];

/// A line of names and a line of values, both starting with the name of the section.
fn read_pairs(sections: &mut Sections, net: &mut Net, text: &str) {
    let mut lines = text.lines();
    while let Some(header) = lines.next() {
        let mut names = WORDS.words(header);
        let Some(section) = names.next() else {
            continue;
        };
        let Some((_, keys)) = sections.iter_mut().find(|(name, _)| *name == section) else {
            continue;
        };
        let Some(line) = lines.next() else {
            break;
        };
        let mut values = WORDS.words(line);
        if values.next() != Some(section) {
            tracing::error!("the line of values of {section} is missing");
            continue;
        }
        if section == "Tcp"
            && let Some((_, value)) = names
                .clone()
                .zip(values.clone())
                .find(|(name, _)| *name == "MaxConn")
        {
            net.max_conn = signed(value);
        }
        keys.read(net, names.zip(values));
    }
}

struct Netstat {
    netstat: KeptFile,
    snmp: KeptFile,
    /// Not there without IPv6.
    snmp6: Option<KeptFile>,
    ext: [(&'static str, Keys<Net>); 2],
    mib: [(&'static str, Keys<Net>); 6],
    mib6: Keys<Net>,
    net: Net,
    charts: [Charts<Net>; 2],
    charts6: Charts<Net>,
    max_connections: Option<i64>,
}

fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
    let of = |own_section| {
        env.setup.env(&ModuleDef {
            own_section,
            ..MODULE
        })
    };
    let (snmp, snmp6) = (of(SNMP_SECTION), of(SNMP6_SECTION));
    let ext_charts = env.table(&NETSTAT_CHARTS).charts(Instance::default());
    let mib_charts = snmp.table(&SNMP_CHARTS).charts(Instance::default());
    let charts6 = snmp6.table(&SNMP6_CHARTS).charts(Instance::default());
    let netstat = KeptFile::open(env.path("filename to monitor", "/proc/net/netstat"))?;
    let mib = KeptFile::open(snmp.path("filename to monitor", "/proc/net/snmp"))?;
    let mib6 = KeptFile::open(snmp6.path("filename to monitor", "/proc/net/snmp6")).ok();
    Ok(Box::new(Netstat {
        netstat,
        snmp: mib,
        snmp6: mib6,
        ext: [("IpExt", Keys::new(IP_EXT)), ("TcpExt", Keys::new(TCP_EXT))],
        mib: [
            ("Ip", Keys::new(IP)),
            ("Icmp", Keys::new(ICMP)),
            ("IcmpMsg", Keys::new(ICMP_MSG)),
            ("Tcp", Keys::new(TCP)),
            ("Udp", Keys::new(UDP)),
            ("UdpLite", Keys::new(UDP_LITE)),
        ],
        mib6: Keys::new(SNMP6),
        net: Net::default(),
        charts: [ext_charts, mib_charts],
        charts6,
        max_connections: None,
    }))
}

impl Module for Netstat {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let net = &mut self.net;
        read_pairs(&mut self.ext, net, self.netstat.read()?);
        read_pairs(&mut self.mib, net, self.snmp.read()?);
        for charts in &mut self.charts {
            charts.update(cx, net);
        }
        if self.max_connections.replace(net.max_conn) != Some(net.max_conn) {
            cx.sink
                .host_variable("tcp_max_connections", net.max_conn as f64);
        }
        if let Some(file) = &mut self.snmp6 {
            self.mib6.read_lines(net, file.read()?, &WORDS);
            self.charts6.update(cx, net);
        }
        Ok(())
    }
}
