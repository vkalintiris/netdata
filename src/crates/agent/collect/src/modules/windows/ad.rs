// SPDX-License-Identifier: GPL-3.0-or-later
//! Active Directory: the counters of a domain controller, all of the object `DirectoryServices`.

use nd_collect_framework::perf::{CounterType, Object, Query, Reader, Row};

use super::tables::counter_charts;
use super::{Collector, Env, ModuleDef, windows_module};
use crate::{ChartDef, Charts, Cx, Failure, Instance, Module, Value, dim};

pub(super) const MODULE: ModuleDef = windows_module::<ActiveDirectory>("PerflibAD");

/// The parts of the charts of directory operations: by whom each read, search and write was asked for.
const READS: [&str; 7] = [
    "DS % Reads from DRA",
    "DS % Reads from KCC",
    "DS % Reads from LSA",
    "DS % Reads from NSPI",
    "DS % Reads from NTDSAPI",
    "DS % Reads from SAM",
    "DS % Reads Other",
];
const SEARCHES: [&str; 8] = [
    "DS % Searches from DRA",
    "DS % Searches from KCC",
    "DS % Searches from LSA",
    "DS % Searches from NSPI",
    "DS % Searches from NTDSAPI",
    "DS % Searches from SAM",
    "DS % Searches from LDAP",
    "DS % Searches Other",
];
const WRITES: [&str; 8] = [
    "DS % Writes from DRA",
    "DS % Writes from KCC",
    "DS % Writes from LSA",
    "DS % Writes from NSPI",
    "DS % Writes from NTDSAPI",
    "DS % Writes from SAM",
    "DS % Writes from LDAP",
    "DS % Writes Other",
];
/// Windows gives the 64 bits of an update sequence number as two counters, the high one first.
const COMMITTED_USN: [&str; 2] = [
    "DRA Highest USN Committed (High part)",
    "DRA Highest USN Committed (Low part)",
];
const ISSUED_USN: [&str; 2] = [
    "DRA Highest USN Issued (High part)",
    "DRA Highest USN Issued (Low part)",
];
/// A fraction: the hits of the cache over the lookups in it.
const NAME_CACHE: &str = "DS Name Cache hit rate";

/// A chart that is computed from several counters, or from both numbers of one.
const fn computed(
    id: &'static str,
    context: &'static str,
    family: &'static str,
    priority: i32,
    units: &'static str,
    title: &'static str,
    dims: &'static [crate::Dim<Row>],
) -> ChartDef<Row> {
    ChartDef {
        type_id: "ad",
        id,
        context,
        family,
        priority,
        units,
        title,
        dims,
        ..ChartDef::LINE
    }
}

static COMPUTED: [ChartDef<Row>; 5] = [
    computed(
        "directory_operations_read",
        "ad.directory_operations",
        "database",
        21087,
        "operations/s",
        "AD directory operations",
        &[
            dim("read").incremental(|r: &Row| sum(r, &READS)),
            dim("write").incremental(|r: &Row| sum(r, &WRITES)),
            dim("search").incremental(|r: &Row| sum(r, &SEARCHES)),
        ],
    ),
    computed(
        "name_cache_lookups",
        "ad.name_cache_lookups",
        "database",
        21088,
        "lookups/s",
        "Name cache lookups",
        &[dim("lookups").incremental(|r: &Row| Value::or_gap(name_cache(r).map(|c| c.0)))],
    ),
    computed(
        "name_cache_hits",
        "ad.name_cache_hits",
        "database",
        21089,
        "hits/s",
        "Name cache hits",
        &[dim("hits").incremental(|r: &Row| Value::or_gap(name_cache(r).map(|c| c.1)))],
    ),
    computed(
        "replication_highest_usn_committed",
        "ad.replication_highest_usn_committed",
        "replication",
        21125,
        "usn/s",
        "Highest replication committed update sequence number",
        &[dim("committed").incremental(|r: &Row| whole(r, &COMMITTED_USN))],
    ),
    computed(
        "replication_highest_usn_issued",
        "ad.replication_highest_usn_issued",
        "replication",
        21126,
        "usn/s",
        "Highest replication issued update sequence number",
        &[dim("issued").incremental(|r: &Row| whole(r, &ISSUED_USN))],
    ),
];

/// A gap when one of the parts cannot be read.
fn sum(row: &Row, parts: &[&str]) -> Value {
    let numbers = parts.iter().map(|part| Some(row.sample(part)?.value));
    Value::or_gap(numbers.sum::<Option<u64>>())
}

fn whole(row: &Row, [high, low]: &[&str; 2]) -> Value {
    let number = || Some((row.sample(high)?.value << 32) | row.sample(low)?.value);
    Value::or_gap(number())
}

/// Lookups and hits. None when the counter is not a fraction, as then its numbers mean something else.
fn name_cache(row: &Row) -> Option<(u64, u64)> {
    let sample = row.sample(NAME_CACHE)?;
    let fractions = [
        CounterType::RAW_FRACTION,
        CounterType::LARGE_RAW_FRACTION,
        CounterType::SAMPLE_FRACTION,
    ];
    let base = sample.base.filter(|_| fractions.contains(&sample.kind))?;
    Some((base, sample.value))
}

/// The number of all counters: those of [`PLAIN`] and those of [`COMPUTED`].
const COUNTERS: usize = PLAIN_COUNTERS.len()
    + READS.len()
    + SEARCHES.len()
    + WRITES.len()
    + COMMITTED_USN.len()
    + ISSUED_USN.len()
    + 1;

static OBJECT: Object = Object {
    name: "DirectoryServices",
    counters: &counters(&[
        PLAIN_COUNTERS,
        &READS,
        &SEARCHES,
        &WRITES,
        &COMMITTED_USN,
        &ISSUED_USN,
        &[NAME_CACHE],
    ]),
};

/// One list of several.
const fn counters(parts: &[&[&'static str]]) -> [&'static str; COUNTERS] {
    let mut all = [""; COUNTERS];
    let (mut at, mut part) = (0, 0);
    while part < parts.len() {
        let mut of_part = 0;
        while of_part < parts[part].len() {
            all[at] = parts[part][of_part];
            (at, of_part) = (at + 1, of_part + 1);
        }
        part += 1;
    }
    all
}

// The charts that draw counters as they are.
counter_charts! {
    type_id: "ad", contexts: "ad.", rates: Row::raw, gauges: Row::raw,
    static PLAIN, PLAIN_COUNTERS;
    rate "address_book_ambiguous_name_resolution", "address_book", 21110, "operations/s", "Address book ambiguous name resolution":
        "ambiguous_name_resolution" = "AB ANR/sec";
    rate "address_book_browse", "address_book", 21111, "operations/s", "Address book browse operations":
        "browse" = "AB Browses/sec";
    rate "address_book_find", "address_book", 21112, "operations/s", "Address book matches":
        "find" = "AB Matches/sec";
    rate "address_book_property_read", "address_book", 21113, "operations/s", "Address book property reads":
        "property_read" = "AB Property Reads/sec";
    rate "address_book_search", "address_book", 21114, "operations/s", "Address book searches":
        "search" = "AB Searches/sec";
    rate "address_book_proxy_search", "address_book", 21115, "operations/s", "Address book proxy searches":
        "proxy_search" = "AB Proxy Lookups/sec";
    gauge "address_book_client_sessions", "address_book", 21116, "sessions", "Address book client sessions":
        "sessions" = "AB Client Sessions";
    gauge "approximate_highest_dnt", "database", 21117, "dnt", "Approximate highest distinguished name tag":
        "dnt" = "Approximate highest DNT";
    rate "searches_base", "search", 21122, "searches/s", "Directory base searches":
        "base" = "Base searches/sec";
    rate "searches_subtree", "search", 21123, "searches/s", "Directory subtree searches":
        "subtree" = "Subtree searches/sec";
    rate "searches_one_level", "search", 21124, "searches/s", "Directory one-level searches":
        "one_level" = "Onelevel searches/sec";
    rate "dra_replication_properties_updated", "replication", 21092, "properties/s", "DRA replication properties updated":
        "inbound" = "DRA Inbound Properties Applied/sec";
    rate "dra_replication_properties_filtered", "replication", 21093, "properties/s", "DRA replication properties filtered":
        "inbound" = "DRA Inbound Properties Filtered/sec";
    area "dra_replication_intersite_compressed_traffic", "replication", 21091, "bytes/s", "DRA replication compressed traffic between sites":
        "inbound" = "DRA Inbound Bytes Compressed (Between Sites, After Compression)/sec",
        "outbound" = "DRA Outbound Bytes Compressed (Between Sites, After Compression)/sec" * -1 / 1;
    area "dra_replication_intrasite_uncompressed_traffic", "replication", 21090, "bytes/s", "DRA replication uncompressed traffic within site":
        "inbound" = "DRA Inbound Bytes Not Compressed (Within Site)/sec",
        "outbound" = "DRA Outbound Bytes Not Compressed (Within Site)/sec" * -1 / 1;
    gauge "replication_inbound_sync_objects_remaining", "replication", 21127, "objects", "Replication inbound sync objects remaining":
        "remaining" = "DRA Inbound Full Sync Objects Remaining";
    gauge "replication_inbound_link_value_updates_remaining", "replication", 21128, "updates", "Replication inbound link value updates remaining":
        "remaining" = "DRA Inbound Link Value Updates Remaining in Packet";
    rate "replication_inbound_objects_updated", "replication", 21129, "objects/s", "Replication inbound objects updated":
        "updated" = "DRA Inbound Objects Applied/sec";
    rate "replication_inbound_objects_filtered", "replication", 21130, "objects/s", "Replication inbound objects filtered":
        "filtered" = "DRA Inbound Objects Filtered/sec";
    gauge "dra_replication_pending_syncs", "replication", 21094, "syncs", "DRA replication pending syncs":
        "pending" = "DRA Pending Replication Synchronizations";
    rate "dra_replication_sync_requests", "replication", 21095, "requests/s", "DRA replication sync requests":
        "request" = "DRA Sync Requests Made";
    gauge "replication_pending_operations", "replication", 21131, "operations", "Replication pending operations":
        "pending" = "DRA Pending Replication Operations";
    rate "replication_sync_requests_success", "replication", 21132, "requests/s", "Replication sync requests successful":
        "success" = "DRA Sync Requests Successful";
    rate "replication_sync_requests_schema_mismatch_failure", "replication", 21133, "requests/s", "Replication sync requests failed due to schema mismatch":
        "failure" = "DRA Sync Failures on Schema Mismatch";
    rate "name_translations_client", "directory", 21134, "translations/s", "Client name translations":
        "client" = "DS Client Name Translations/sec";
    rate "name_translations_server", "directory", 21135, "translations/s", "Server name translations":
        "server" = "DS Server Name Translations/sec";
    gauge "change_monitors_registered", "directory", 21136, "monitors", "Registered change monitors":
        "registered" = "DS Monitor List Size";
    gauge "change_monitor_updates_pending", "directory", 21137, "updates", "Pending change monitor updates":
        "pending" = "DS Notify Queue Size";
    rate "directory_search_suboperations", "search", 21138, "operations/s", "Directory search suboperations":
        "suboperations" = "DS Search sub-operations/sec";
    rate "security_descriptor_propagation_events", "directory", 21139, "events/s", "Security descriptor propagation events":
        "events" = "DS Security Descriptor sub-operations/sec";
    gauge "security_descriptor_propagation_events_queued", "directory", 21140, "events", "Security descriptor propagation events queued":
        "queued" = "DS Security Descriptor Propagations Events";
    gauge "security_descriptor_propagation_access_wait", "directory", 21141, "seconds", "Security descriptor propagation access wait":
        "wait" = "DS Security Descriptor Propagator Average Exclusion Time";
    gauge "security_descriptor_propagation_items_queued", "directory", 21142, "items", "Security descriptor propagation items queued":
        "queued" = "DS Security Descriptor Propagator Runtime Queue";
    gauge "ds_threads", "threads", 21096, "threads", "Directory Service threads":
        "thread" = "DS Threads in Use";
    gauge "ldap_last_bind_time", "bind", 21097, "seconds", "LDAP last successful bind time":
        "last_bind" = "LDAP Bind Time" * 1 / 1000;
    rate "binds_digest", "bind", 21098, "binds/s", "Digest binds":
        "digest" = "Digest Binds/sec";
    rate "binds_ds_client", "bind", 21099, "binds/s", "DS client binds":
        "ds_client" = "DS Client Binds/sec";
    rate "binds_ds_server", "bind", 21100, "binds/s", "DS server binds":
        "ds_server" = "DS Server Binds/sec";
    rate "binds_external", "bind", 21101, "binds/s", "External binds":
        "external" = "External Binds/sec";
    rate "binds_fast", "bind", 21102, "binds/s", "Fast binds":
        "fast" = "Fast Binds/sec";
    rate "binds_negotiate", "bind", 21103, "binds/s", "Negotiated binds":
        "negotiate" = "Negotiated Binds/sec";
    rate "binds_ntlm", "bind", 21104, "binds/s", "NTLM binds":
        "ntlm" = "NTLM Binds/sec";
    rate "binds_simple", "bind", 21105, "binds/s", "Simple binds":
        "simple" = "Simple Binds/sec";
    rate "binds_ldap", "bind", 21106, "binds/s", "LDAP successful binds":
        "ldap" = "LDAP Successful Binds/sec";
    rate "ldap_searches", "ldap", 21107, "searches/s", "LDAP client search operations":
        "searches" = "LDAP Searches/sec";
    rate "ldap_closed_connections", "ldap", 21143, "connections/s", "LDAP closed connections":
        "closed" = "LDAP Closed Connections/sec";
    rate "ldap_opened_connections_ldap", "ldap", 21144, "connections/s", "LDAP opened connections":
        "ldap" = "LDAP New Connections/sec";
    rate "ldap_opened_connections_ldaps", "ldap", 21145, "connections/s", "LDAPS opened connections":
        "ldaps" = "LDAP New SSL Connections/sec";
    gauge "ldap_active_threads", "threads", 21146, "threads", "LDAP active threads":
        "active" = "LDAP Active Threads";
    rate "ldap_udp_operations", "ldap", 21147, "operations/s", "LDAP UDP operations":
        "udp" = "LDAP UDP operations/sec";
    rate "ldap_writes", "ldap", 21148, "writes/s", "LDAP writes":
        "writes" = "LDAP Writes/sec";
    gauge "ldap_client_sessions", "ldap", 21149, "sessions", "LDAP client sessions":
        "sessions" = "LDAP Client Sessions";
    rate "link_values_cleaned", "cleanup", 21150, "values/s", "Link values cleaned":
        "cleaned" = "Link Values Cleaned/sec";
    rate "phantom_objects_cleaned", "cleanup", 21151, "objects/s", "Phantom objects cleaned":
        "cleaned" = "Phantoms Cleaned/sec";
    rate "phantom_objects_visited", "cleanup", 21152, "objects/s", "Phantom objects visited":
        "visited" = "Phantoms Visited/sec";
    rate "tombstoned_objects_collected", "cleanup", 21153, "objects/s", "Tombstoned objects collected":
        "collected" = "Tombstones Garbage Collected/sec";
    rate "tombstoned_objects_visited", "cleanup", 21154, "objects/s", "Tombstoned objects visited":
        "visited" = "Tombstones Visited/sec";
    rate "sam_group_membership_evaluations", "sam", 21155, "evaluations/s", "SAM group membership evaluations":
        "global" = "SAM Global Group Membership Evaluations/sec",
        "domain_local" = "SAM Domain Local Group Membership Evaluations/sec",
        "universal" = "SAM Universal Group Membership Evaluations/sec";
    rate "sam_group_membership_global_catalog_evaluations", "sam", 21156, "evaluations/s", "SAM group membership global catalog evaluations":
        "global_catalog" = "SAM GC Evaluations/sec";
    rate "sam_group_membership_evaluations_nontransitive", "sam", 21157, "evaluations/s", "SAM non-transitive membership evaluations":
        "nontransitive" = "SAM Non-Transitive Membership Evaluations/sec";
    rate "sam_group_membership_evaluations_transitive", "sam", 21158, "evaluations/s", "SAM transitive membership evaluations":
        "transitive" = "SAM Transitive Membership Evaluations/sec";
    gauge "sam_group_evaluation_latency", "sam", 21159, "latency", "SAM group evaluation latency":
        "account_group" = "SAM Account Group Evaluation Latency",
        "resource_group" = "SAM Resource Group Evaluation Latency";
    rate "sam_computer_creation_requests", "sam", 21160, "requests/s", "SAM computer creation requests":
        "request" = "SAM Machine Creation Attempts/sec";
    rate "sam_computer_creation_successful_requests", "sam", 21161, "requests/s", "SAM successful computer creation requests":
        "success" = "SAM Successful Computer Creations/sec: Includes all requests";
    rate "sam_user_creation_requests", "sam", 21162, "requests/s", "SAM user creation requests":
        "request" = "SAM User Creation Attempts/sec";
    rate "sam_user_creation_successful_requests", "sam", 21163, "requests/s", "SAM successful user creation requests":
        "success" = "SAM Successful User Creations/sec";
    rate "sam_query_display_requests", "sam", 21164, "requests/s", "SAM query display requests":
        "query" = "SAM Display Information Queries/sec";
    rate "sam_enumerations", "sam", 21165, "enumerations/s", "SAM enumerations":
        "enumeration" = "SAM Enumerations/sec";
    rate "sam_membership_changes", "sam", 21166, "changes/s", "SAM membership changes":
        "change" = "SAM Membership Changes/sec";
    rate "sam_password_changes", "sam", 21167, "changes/s", "SAM password changes":
        "change" = "SAM Password Changes/sec";
    gauge "atq_outstanding_requests", "queue", 21109, "requests", "Outstanding requests":
        "outstanding" = "ATQ Outstanding Queued Requests";
    gauge "atq_estimated_delay", "queue", 21118, "seconds", "Estimated queue delay":
        "delay" = "ATQ Estimated Queue Delay" * 1 / 1000;
    gauge "atq_average_request_latency", "queue", 21108, "seconds", "Average request processing time":
        "time" = "ATQ Request Latency" * 1 / 1000;
    gauge "atq_current_threads_ldap", "threads", 21119, "threads", "Current ATQ LDAP threads":
        "ldap" = "ATQ Threads LDAP";
    gauge "atq_current_threads_other", "threads", 21120, "threads", "Current ATQ other threads":
        "other" = "ATQ Threads Other";
    gauge "atq_current_threads_total", "threads", 21121, "threads", "Current ATQ total threads":
        "total" = "ATQ Threads Total";
    rate "database_operations", "database", 21086, "operations/s", "AD database operations":
        "add" = "Database adds/sec",
        "delete" = "Database deletes/sec",
        "modify" = "Database modifys/sec",
        "recycle" = "Database recycles/sec";
    rate "directory_reads", "directory", 21168, "reads/s", "Directory reads":
        "read" = "DS Directory Reads/sec";
    rate "directory_searches", "directory", 21169, "searches/s", "Directory searches":
        "search" = "DS Directory Searches/sec";
    rate "directory_writes", "directory", 21170, "writes/s", "Directory writes":
        "write" = "DS Directory Writes/sec";
    gauge "replication_inbound_object_updates_remaining", "replication", 21171, "updates", "Replication inbound object updates remaining":
        "remaining" = "DRA Inbound Object Updates Remaining in Packet";
    rate "replication_inbound_values_dns_only", "replication", 21172, "values/s", "DRA replication inbound values DNs only":
        "dns_only" = "DRA Inbound Values (DNs only)/sec";
    rate "replication_inbound_values_total", "replication", 21173, "values/s", "DRA replication inbound values total":
        "total" = "DRA Inbound Values Total/sec";
    rate "replication_outbound_objects_filtered", "replication", 21174, "objects/s", "Replication outbound objects filtered":
        "filtered" = "DRA Outbound Objects Filtered/sec";
    rate "replication_outbound_objects", "replication", 21175, "objects/s", "Replication outbound objects":
        "objects" = "DRA Outbound Objects/sec";
    rate "replication_outbound_properties", "replication", 21176, "properties/s", "Replication outbound properties":
        "properties" = "DRA Outbound Properties/sec";
    rate "replication_outbound_values_dns_only", "replication", 21177, "values/s", "DRA replication outbound values DNs only":
        "dns_only" = "DRA Outbound Values (DNs only)/sec";
    rate "replication_outbound_values_total", "replication", 21178, "values/s", "DRA replication outbound values total":
        "total" = "DRA Outbound Values Total/sec";
    gauge "replication_threads_getting_nc_changes", "replication", 21179, "threads", "DRA threads getting NC changes":
        "threads" = "DRA Threads Getting NC Changes";
    gauge "replication_threads_getting_nc_changes_holding_semaphore", "replication", 21180, "threads", "DRA threads getting NC changes holding semaphore":
        "threads" = "DRA Threads Getting NC Changes Holding Semaphore";
    rate "transitive_operations", "database", 21181, "operations/s", "Transitive operations":
        "operations" = "Transitive operations/sec";
    rate "transitive_suboperations", "database", 21182, "suboperations/s", "Transitive suboperations":
        "suboperations" = "Transitive suboperations/sec";
    rate "replication_inbound_bytes_total", "replication", 21183, "bytes/s", "DRA replication inbound bytes total":
        "inbound" = "DRA Inbound Bytes Total/sec";
    rate "replication_outbound_bytes_total", "replication", 21184, "bytes/s", "DRA replication outbound bytes total":
        "outbound" = "DRA Outbound Bytes Total/sec";
}

struct ActiveDirectory {
    query: Query,
    reader: Reader,
    plain: Charts<Row>,
    computed: Charts<Row>,
}

impl Collector for ActiveDirectory {
    const EVERY: u32 = 10;

    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Self {
            query: env.shared().perflib.query(&[&OBJECT]),
            reader: Reader::new(&OBJECT),
            plain: env.table(PLAIN).charts(Instance::default()),
            computed: env.table(&COMPUTED).charts(Instance::default()),
        }))
    }
}

impl Module for ActiveDirectory {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        let snapshot = self.query.read(cx.tick.uptime)?;
        // without the object, or its instance, the charts stay and get a gap
        let Some(ntds) = self.reader.read(&snapshot)?.and_then(directory) else {
            return Ok(());
        };
        if ntds.is_new() {
            self.plain.restart_rates();
            self.computed.restart_rates();
        }
        self.plain.update(cx, ntds);
        self.computed.update(cx, ntds);
        Ok(())
    }
}

/// The instance `NTDS`, or the only one whatever its name.
fn directory(rows: &[Row]) -> Option<&Row> {
    let ntds = rows
        .iter()
        .find(|row| row.name().eq_ignore_ascii_case("NTDS"));
    ntds.or(match rows {
        [only] => Some(only),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use nd_collect_framework::Recorded;
    use nd_collect_framework::perf::FakeObject;

    use super::*;
    use crate::modules::windows::Rig;

    /// A `DirectoryServices` with these instances. In each, the counter at place `n` of [`OBJECT`] reads `base + n`, and the
    /// name cache had 1000 lookups.
    fn object(instances: &[(&str, u64)]) -> FakeObject {
        let mut object = FakeObject::new(OBJECT.name);
        for name in OBJECT.counters {
            object = if *name == NAME_CACHE {
                let object = object.counter(name, CounterType::RAW_FRACTION);
                object.counter("cache lookups", CounterType::RAW_BASE)
            } else {
                object.counters(&[name])
            };
        }
        for (instance, base) in instances {
            let mut values = Vec::new();
            for (n, name) in OBJECT.counters.iter().enumerate() {
                values.push(base + n as u64);
                if *name == NAME_CACHE {
                    values.push(1000);
                }
            }
            object = object.instance(instance, &values);
        }
        object
    }

    /// What the counter at this place reads in the instance that has `base` 0.
    fn place(counter: &str) -> i64 {
        OBJECT.counters.iter().position(|c| *c == counter).unwrap() as i64
    }

    fn chart(rig: &Rig, id: &str) -> Recorded {
        rig.recorder.chart(&format!("ad.{id}")).unwrap()
    }

    #[test]
    fn every_chart_of_the_tables_is_made_at_the_first_tick() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        rig.setup.shared.machine.set([object(&[("NTDS", 0)])]);
        rig.collect().unwrap();

        let charts = rig.recorder.charts();
        assert_eq!(charts.len(), PLAIN.len() + COMPUTED.len());
        // the places of C, one for each chart
        let mut priorities: Vec<_> = charts.values().map(|chart| chart.priority).collect();
        priorities.sort_unstable();
        assert_eq!(priorities, (21086..=21184).collect::<Vec<_>>());
        for (id, chart) in &charts {
            assert_eq!(chart.module, "PerflibAD", "{id}");
            assert!(chart.dimensions.iter().all(|d| d.value.is_some()), "{id}");
        }

        let traffic = chart(&rig, "dra_replication_intersite_compressed_traffic");
        assert_eq!(traffic.dimension("outbound").unwrap().multiplier, -1);
        let bind = chart(&rig, "ldap_last_bind_time");
        assert_eq!(bind.dimension("last_bind").unwrap().divisor, 1000);
    }

    #[test]
    fn computed_charts_take_their_numbers_from_several_counters() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        rig.setup.shared.machine.set([object(&[("NTDS", 0)])]);
        rig.collect().unwrap();

        let operations = chart(&rig, "directory_operations_read");
        assert_eq!(operations.context, "ad.directory_operations");
        let sum = |parts: &[&str]| Some(parts.iter().map(|part| place(part)).sum());
        assert_eq!(operations.value("read"), sum(&READS));
        assert_eq!(operations.value("write"), sum(&WRITES));
        assert_eq!(operations.value("search"), sum(&SEARCHES));

        assert_eq!(
            chart(&rig, "name_cache_lookups").value("lookups"),
            Some(1000)
        );
        let hits = chart(&rig, "name_cache_hits").value("hits");
        assert_eq!(hits, Some(place(NAME_CACHE)));

        let [high, low] = COMMITTED_USN;
        let usn = chart(&rig, "replication_highest_usn_committed").value("committed");
        assert_eq!(usn, Some((place(high) << 32) | place(low)));
    }

    #[test]
    fn the_instance_is_ntds_or_the_only_one() {
        let sessions = |instances: &[(&str, u64)]| {
            let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
            rig.setup.shared.machine.set([object(instances)]);
            rig.collect().unwrap();
            let chart = rig.recorder.chart("ad.ldap_client_sessions")?;
            chart.value("sessions")
        };
        let own = place("LDAP Client Sessions");
        assert_eq!(sessions(&[("other", 5000), ("ntds", 0)]), Some(own));
        assert_eq!(sessions(&[("other", 5000)]), Some(5000 + own));
        assert_eq!(sessions(&[("one", 0), ("two", 0)]), None);
    }

    #[test]
    fn a_stopped_service_gives_a_gap_and_no_rate_when_it_is_back() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        // a machine that is no domain controller
        rig.collect().unwrap();
        assert!(rig.recorder.live().is_empty());

        rig.setup.shared.machine.set([object(&[("NTDS", 100)])]);
        // names are read again at most once a minute
        rig.after(60).unwrap();
        let before = chart(&rig, "directory_reads");

        rig.setup.shared.machine.set([]);
        rig.after(10).unwrap();
        let gone = chart(&rig, "directory_reads");
        assert_eq!((gone.updates, gone.obsolete), (before.updates, false));

        rig.setup.shared.machine.set([object(&[("NTDS", 0)])]);
        rig.after(10).unwrap();
        let back = chart(&rig, "directory_reads");
        assert_eq!(back.updates, before.updates + 1);
        assert_eq!(back.restarts, before.restarts + 1);
    }

    #[test]
    fn a_counter_that_windows_lacks_is_a_gap_only_where_it_counts() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        // one part of a sum, one half of a number, and a counter that is whole
        let names = ["DS % Reads from LSA", ISSUED_USN[1], "DS Threads in Use"];
        let ntds = FakeObject::new(OBJECT.name).counters(&names);
        rig.setup
            .shared
            .machine
            .set([ntds.instance("NTDS", &[1, 2, 3])]);
        rig.collect().unwrap();
        // neither the sum nor the number of 64 bits is there without all its parts
        assert_eq!(rig.recorder.live(), ["ad.ds_threads"]);
    }
}
