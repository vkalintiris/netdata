//! The expected bytes and texts come from a C++ program that links `src/aclk/schema-wrappers` with the code protoc
//! 3.21.12 generates, feeds the wrappers the values below (the clock fixed for the two messages that read it),
//! and prints what they return. Non-UTF-8 texts are in there on purpose: C sends them as they are.

use super::*;

const AGENT_CONN: &str = "0a07636c61696d2d311001188180f9c0c1c482032001320b0880e2cfaa06108094ef3a8a010b0a0570726f746f100118018a01040a026d6c8a010c0a0278ff10ffffffff0f1801";
const AGENT_CONN_LWT_EMPTY: &str = "18ffffffffffffffffff0120023200";
const NODE_CONN: &str = "0a07636c61696d2d3112066e6f64652d31180120012805320b0880e2cfaa06108094ef3a48ffffffffffffffffff01520b0a0570726f746f1001180152040a026d6c520c0a0278ff10ffffffff0f1801";
const NODE_CONN_EMPTY: &str = "320b0880e2cfaa06108094ef3a";
const CREATION: &str = "0a07636c61696d2d311206677569642d311a07686f7374c3a9fe3003";
const CREATION_EMPTY: &str = "";
const NODE_INFO: &str = "0a07636c61696d2d3112620a046e616d6512026f731a036f736e22036f73762a026b6e32026b763a046172636840404a02636652036d656d5a046469736b620276316a0272637202747a7a02767482010263748a010263699a01026d67aa01080a046f6e6c791200b2010208011a0c0881e2cfaa0610988cebdc032a06677569642d3130013a066e6f64652d31420210014a0d0a0b0a056167656e7410011801520a0a080a04696e73741002";
const NODE_INFO_EMPTY: &str = "1203b201001a004200";
const NODE_INFO_EMPTY_LABEL: &str = "120aaa01040a001200b201001a004200";
const COLLECTORS: &str =
    "0a07636c61696d2d3112066e6f64652d311a0b0a036d6f641204706c75671a001a040a026dff";
const COLLECTORS_EMPTY: &str = "";
const MANIFEST: &str = "0a07636c61696d2d3112066e6f64652d311a05080510f02e523e0a260a026631120468656c701a01611a01621a03630a6420072803320b0102030405060708090a0b0a0220640a100a0266ff206428ffffffff0f3202020b";
const MANIFEST_EMPTY: &str = "1a005200";
const ALARM_ENTRY: &str = "0a046e6f64651205636c61696d1a05636861727422046e616d654080e2cfaa064a046861736850e0c7ffffffffffffff015a02747a6204657865636a037372637203636d64780a8001ffffffff0f8801069801ffffffffffffffffff01a00102a80103b00101ba01027673c201036f7673c9010000000000000080d101000000000000f87fd80101e20104696e666fea0103637478f00109fa0103746964820205636e616d658a020473756dff90020b";
const ALARM_ENTRY_EMPTY: &str = "";
const ALARM_ENTRY_VALUES: &str = "880101900101c901000000000000f83fd1019a9999999999b93f";
const SNAPSHOT: &str = "0a046e6f64651205636c61696d2002280230013ab0010a046e6f64651205636c61696d1a05636861727422046e616d654080e2cfaa064a046861736850e0c7ffffffffffffff015a02747a6204657865636a037372637203636d64780a8001ffffffff0f8801069801ffffffffffffffffff01a00102a80103b00101ba01027673c201036f7673c9010000000000000080d101000000000000f87fd80101e20104696e666fea0103637478f00109fa0103746964820205636e616d658a020473756dff90020b3a1a880101900101c901000000000000f83fd1019a9999999999b93f420475756964";
const SNAPSHOT_EMPTY: &str = "0a046e6f64651205636c61696d20023001420475756964";
const ALARM_CONFIG: &str = "0a046861736812bd010a026630120266311a026632220266332a026634320266353a026636420266374a026638520266395a036631306a0366313172036631327a036631338201036631348a01036631359201036631369a0103663137a20103663138aa0103663139b20103663230ba0103663231c20103663232ca0103663233d20103663234da0103663235e001a8fbffffffffffffff01e801ffffffffffffffffff01f20103663236fa010366323782020366323888020a9202036632399a0203663330";
const ALARM_CONFIG_EMPTY: &str = "1200";
const CTX_SNAPSHOT: &str = "0a2c0a036374781080e2cfaa06186420c801280132075469746c6520ff38a84642046c696e654a0125520366616d0a001205636c61696d1a046e6f64652006";
const CTX_SNAPSHOT_EMPTY: &str = "";
const CTX_UPDATED: &str = "0a2c0a036374781080e2cfaa06186420c801280132075469746c6520ff38a84642046c696e654a0125520366616d0a001205636c61696d1a046e6f646520ffffffffffffffffff01288080f9c0c1c48203";
const CTX_UPDATED_EMPTY: &str = "";

fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

#[track_caller]
fn same(encoded: Vec<u8>, expected: &str) {
    assert_eq!(hex(&encoded), expected);
}

const NOW: Timeval = Timeval {
    sec: 1_700_000_000,
    usec: 123_456,
};

fn capabilities() -> Vec<Capability<'static>> {
    let c = |name, version, enabled| Capability {
        name,
        version,
        enabled,
    };
    vec![c("proto", 1, true), c("ml", 0, false)]
}

/// The C list has a third name that is not UTF-8, which `Capability` cannot hold: it is cut out of the C bytes.
#[track_caller]
fn same_without_raw_capability(encoded: Vec<u8>, expected: &str, tag: &str) {
    let raw = format!("{tag}0c0a0278ff10ffffffff0f1801");
    assert!(expected.contains(&raw));
    assert_eq!(hex(&encoded), expected.replace(&raw, ""));
}

#[test]
fn agent_connection() {
    let capabilities = capabilities();
    let update = AgentConnectionUpdate {
        claim_id: b"claim-1",
        reachable: true,
        session_id: 1_700_000_000_000_001,
        lwt: false,
        updated_at: NOW,
        capabilities: &capabilities,
    };
    same_without_raw_capability(update.encode(), AGENT_CONN, "8a01");
    let will = AgentConnectionUpdate {
        lwt: true,
        session_id: -1,
        ..Default::default()
    };
    same(will.encode(), AGENT_CONN_LWT_EMPTY);
}

#[test]
fn node_connection_and_creation() {
    let capabilities = capabilities();
    let connection = NodeInstanceConnection {
        claim_id: b"claim-1",
        node_id: b"node-1",
        live: true,
        queryable: true,
        session_id: 5,
        hops: -1,
        updated_at: NOW,
        capabilities: &capabilities,
    };
    same_without_raw_capability(connection.encode(), NODE_CONN, "52");
    let empty = NodeInstanceConnection {
        updated_at: NOW,
        ..Default::default()
    };
    same(empty.encode(), NODE_CONN_EMPTY);

    let creation = CreateNodeInstance {
        claim_id: b"claim-1",
        machine_guid: b"guid-1",
        hostname: b"host\xc3\xa9\xfe",
        hops: 3,
    };
    same(creation.encode(), CREATION);
    same(CreateNodeInstance::default().encode(), CREATION_EMPTY);
}

#[test]
fn node_info() {
    let agent = [Capability {
        name: "agent",
        version: 1,
        enabled: true,
    }];
    let instance = [Capability {
        name: "inst",
        version: 2,
        enabled: false,
    }];
    let info = UpdateNodeInfo {
        node_id: b"node-1",
        claim_id: b"claim-1",
        data: NodeInfo {
            name: b"name",
            os: b"os",
            os_name: b"osn",
            os_version: b"osv",
            kernel_name: b"kn",
            kernel_version: b"kv",
            architecture: b"arch",
            cpus: 64,
            cpu_frequency: b"cf",
            memory: b"mem",
            disk_space: b"disk",
            version: b"v1",
            release_channel: b"rc",
            timezone: b"tz",
            virtualization_type: b"vt",
            container_type: b"ct",
            custom_info: b"ci",
            machine_guid: b"mg",
            host_labels: &[(b"only", b""), (b"only", b"second")],
            ml_info: MachineLearningInfo {
                ml_capable: true,
                ml_enabled: false,
            },
        },
        updated_at: Timeval {
            sec: 1_700_000_001,
            usec: 999_999,
        },
        machine_guid: b"guid-1",
        child: true,
        ml_info: MachineLearningInfo {
            ml_capable: false,
            ml_enabled: true,
        },
        node_capabilities: &agent,
        node_instance_capabilities: &instance,
    };
    same(info.encode(), NODE_INFO);
    same(UpdateNodeInfo::default().encode(), NODE_INFO_EMPTY);
    let empty_label = UpdateNodeInfo {
        data: NodeInfo {
            host_labels: &[(b"", b"")],
            ..Default::default()
        },
        ..Default::default()
    };
    same(empty_label.encode(), NODE_INFO_EMPTY_LABEL);
}

#[test]
fn collectors() {
    let list: [(&[u8], &[u8]); 3] = [(b"plug", b"mod"), (b"", b""), (b"", b"m\xff")];
    let list = list.map(|(plugin, module)| Collector { plugin, module });
    let message = UpdateNodeCollectors {
        claim_id: b"claim-1",
        node_id: b"node-1",
        collectors: &list,
    };
    same(message.encode(), COLLECTORS);
    same(UpdateNodeCollectors::default().encode(), COLLECTORS_EMPTY);
}

#[test]
fn manifest() {
    let functions = [
        Function {
            name: b"f1",
            help: b"help",
            tags: b" a  b\tc\nd \t",
            access: 0x7ff,
            priority: 7,
            version: 3,
        },
        Function::default(),
        Function {
            name: b"f\xff",
            help: b"",
            tags: b"   ",
            access: 0xffff_f800 | 0x402,
            priority: -5,
            version: u32::MAX,
        },
    ];
    let message = UpdateNodeInstanceManifest {
        node_id: b"node-1",
        claim_id: b"claim-1",
        updated_at: Timeval { sec: 5, usec: 6 },
        functions: &functions,
    };
    same(message.encode(), MANIFEST);
    same(
        UpdateNodeInstanceManifest::default().encode(),
        MANIFEST_EMPTY,
    );
}

fn entry() -> AlarmLogEntry<'static> {
    AlarmLogEntry {
        node_id: b"node",
        claim_id: b"claim",
        chart: b"chart",
        name: b"name",
        when: 1_700_000_000,
        config_hash: b"hash",
        utc_offset: -7200,
        timezone: b"tz",
        exec_path: b"exec",
        conf_source: b"src",
        command: b"cmd",
        duration: 10,
        non_clear_duration: u32::MAX,
        status: AlarmStatus::Critical,
        old_status: AlarmStatus::Null,
        delay: u64::MAX,
        delay_up_to_timestamp: 2,
        last_repeat: 3,
        silenced: true,
        value_string: b"vs",
        old_value_string: b"ovs",
        value: -0.0,
        old_value: f64::from_bits(0x7ff8_0000_0000_0000),
        updated: true,
        rendered_info: b"info",
        chart_context: b"ctx",
        chart_name: b"cname",
        event_id: 9,
        version: 11,
        transition_id: b"tid",
        summary: b"sum\xff",
    }
}

#[test]
fn alarm_entries_and_snapshots() {
    same(entry().encode(), ALARM_ENTRY);
    same(AlarmLogEntry::default().encode(), ALARM_ENTRY_EMPTY);
    let values = AlarmLogEntry {
        value: 1.5,
        old_value: 0.1,
        status: AlarmStatus::Unknown,
        // C turns a status it does not know into "unknown".
        old_status: AlarmStatus::Unknown,
        ..Default::default()
    };
    same(values.encode(), ALARM_ENTRY_VALUES);

    let mut snapshot = AlarmSnapshot::new(b"node", b"claim", b"uuid", 2, 1);
    same(snapshot.clone().encode(), SNAPSHOT_EMPTY);
    snapshot.add(&entry());
    snapshot.add(&values);
    same(snapshot.encode(), SNAPSHOT);
}

#[test]
fn alarm_configuration() {
    let t: Vec<String> = (0..31).map(|i| format!("f{i}")).collect();
    let f = |i: usize| t[i].as_bytes();
    let message = ProvideAlarmConfiguration {
        config_hash: b"hash",
        config: AlarmConfiguration {
            alarm: f(0),
            tmpl: f(1),
            on_chart: f(2),
            classification: f(3),
            r#type: f(4),
            component: f(5),
            os: f(6),
            hosts: f(7),
            plugin: f(8),
            module: f(9),
            charts: f(10),
            lookup: f(11),
            every: f(12),
            units: f(13),
            green: f(14),
            red: f(15),
            calculation_expr: f(16),
            warning_expr: f(17),
            critical_expr: f(18),
            recipient: f(19),
            exec: f(20),
            delay: f(21),
            repeat: f(22),
            info: f(23),
            options: f(24),
            host_labels: f(25),
            p_db_lookup_after: -600,
            p_db_lookup_before: -1,
            p_db_lookup_dimensions: f(26),
            p_db_lookup_method: f(27),
            p_db_lookup_options: f(28),
            p_update_every: 10,
            chart_labels: f(29),
            summary: f(30),
        },
    };
    same(message.encode(), ALARM_CONFIG);
    same(
        ProvideAlarmConfiguration::default().encode(),
        ALARM_CONFIG_EMPTY,
    );
}

#[test]
fn contexts() {
    let full = ContextUpdated {
        id: b"ctx",
        version: 1_700_000_000,
        first_entry: 100,
        last_entry: 200,
        deleted: true,
        title: b"Title \xff",
        priority: 9000,
        chart_type: b"line",
        units: b"%",
        family: b"fam",
    };
    let empty = ContextUpdated::default();

    let mut snapshot = ContextsSnapshot::new(b"claim", b"node", 5);
    snapshot.add(&full);
    snapshot.add(&empty);
    snapshot.set_version(6);
    same(snapshot.encode(), CTX_SNAPSHOT);
    same(
        ContextsSnapshot::new(b"", b"", 0).encode(),
        CTX_SNAPSHOT_EMPTY,
    );

    let mut updated = ContextsUpdated::new(b"claim", b"node", 1, 1_700_000_000_000_000);
    updated.add(&full);
    updated.add(&empty);
    updated.set_version_hash(u64::MAX);
    same(updated.encode(), CTX_UPDATED);
    same(
        ContextsUpdated::new(b"", b"", 0, 0).encode(),
        CTX_UPDATED_EMPTY,
    );
}

/// The result of the parser of `kind`, in the form the C++ program prints it: a text is `s` and its bytes.
fn parse(kind: &str, data: &[u8]) -> String {
    let s = |t: &str| format!("s{}", hex(t.as_bytes()));
    let parsed = match kind {
        "cni" => CreateNodeInstanceResult::decode(data)
            .map(|m| format!("{} {}", s(&m.node_id), s(&m.machine_guid))),
        "sas" => StartAlarmStreaming::decode(data)
            .map(|m| format!("{} {} {}", s(&m.node_id), m.version, u8::from(m.resets))),
        "sac" => SendAlarmCheckpoint::decode(data)
            .map(|m| format!("{} {} {}", s(&m.node_id), s(&m.claim_id), m.version)),
        "ssn" => SendAlarmSnapshot::decode(data).map(|m| {
            let (node, claim) = (s(&m.node_id), s(&m.claim_id));
            format!("{node} {claim} {}", s(&m.snapshot_uuid))
        }),
        "scf" => SendAlarmConfiguration::decode(data).map(|m| s(&m.config_hash)),
        "dis" => DisconnectReq::decode(data).map(|m| {
            let description = s(&m.error_description);
            let (after, ban) = (m.reconnect_after_seconds, u8::from(m.permaban));
            format!("{after} {ban} {} {description}", m.error_code)
        }),
        "chk" => ContextsCheckpoint::decode(data)
            .map(|m| format!("{} {} {}", s(&m.claim_id), s(&m.node_id), m.version_hash)),
        "stp" => StopStreamingContexts::decode(data)
            .map(|m| format!("{} {}", s(&m.claim_id), s(&m.node_id))),
        "can" => CancelPendingRequest::decode(data).map(|m| {
            let (id, trace) = (s(&m.request_id), s(&m.trace_id));
            format!("{id} {} {} {trace}", m.timestamp.sec, m.timestamp.usec)
        }),
        other => panic!("{other}"),
    };
    parsed.unwrap_or_else(|_| "FAIL".into())
}

/// Among them: texts that are not UTF-8 or hold a NUL, field 0, a tag with more than 32 bits, a known field with
/// another wire type, a group, and cut messages.
#[test]
fn incoming() {
    let cases = [
        ("sas", "0a036162632007280520ff", r#"FAIL"#),
        ("sas", "", r#"s 0 0"#),
        ("sas", "0a046100626328ff01", r#"s61 255 0"#),
        ("sac", "0a016e120163182a", r#"s6e s63 42"#),
        ("ssn", "0a016e1201632a01752000", r#"s6e s63 s75"#),
        ("scf", "0a0468617368", r#"s68617368"#),
        ("scf", "0a01ff", r#"FAIL"#),
        ("dis", "083c10011a00200722036f7574", r#"60 1 7 s"#),
        ("dis", "", r#"0 0 0 s"#),
        ("dis", "0a0161", r#"0 0 0 s"#),
        ("dis", "0001", r#"FAIL"#),
        ("dis", "0200", r#"FAIL"#),
        ("dis", "083c2203", r#"FAIL"#),
        (
            "chk",
            "0a016312016e18ffffffffffffffffff01",
            r#"s63 s6e 18446744073709551615"#,
        ),
        ("chk", "80808280102418ffff", r#"FAIL"#),
        ("stp", "0a016312016e1800", r#"s63 s6e"#),
        ("stp", "0a016312016e1863", r#"s63 s6e"#),
        ("cni", "0a016e120167", r#"s6e s67"#),
        ("cni", "0b0c0a016e", r#"s6e s"#),
        ("cni", "0b14", r#"FAIL"#),
        (
            "can",
            "0a0172120808051080a8d6b9071a0174",
            r#"s72 5 2000000 s74"#,
        ),
        ("can", "1205108f9dffff", r#"FAIL"#),
        ("can", "0a0172", r#"s72 0 0 s"#),
        // A length has at most 5 bytes, also that of an unknown field.
        ("chk", "0a8380808000616263", r#"s616263 s 0"#),
        ("chk", "0a838080808000616263", r#"FAIL"#),
        ("dis", "ba0680808080000801", r#"1 0 0 s"#),
        ("dis", "ba068080808080000801", r#"FAIL"#),
    ];
    for (kind, data, expected) in cases {
        assert_eq!(parse(kind, &unhex(data)), expected, "{kind} {data}");
    }
}

/// `protomsg_to_json` on the same bytes.
#[test]
fn json() {
    let cases = [
        (
            "DisconnectReq",
            "ba06808080808000",
            r#"Can't parse this message. Malformed or wrong parser used."#,
        ),
        (
            "UpdateAgentConnection",
            "18ffffffffffffffffff0120023200",
            r#"{"sessionId":"-1","updateSource":"CONNECTION_UPDATE_SOURCE_LWT","updatedAt":"1970-01-01T00:00:00Z"}"#,
        ),
        (
            "UpdateNodeInfo",
            "0a07636c61696d2d3112620a046e616d6512026f731a036f736e22036f73762a026b6e32026b763a046172636840404a02636652036d656d5a046469736b620276316a0272637202747a7a02767482010263748a010263699a01026d67aa01080a046f6e6c791200b2010208011a0c0881e2cfaa0610988cebdc032a06677569642d3130013a066e6f64652d31420210014a0d0a0b0a056167656e7410011801520a0a080a04696e73741002",
            r#"{"claimId":"claim-1","data":{"name":"name","os":"os","osName":"osn","osVersion":"osv","kernelName":"kn","kernelVersion":"kv","architecture":"arch","cpus":64,"cpuFrequency":"cf","memory":"mem","diskSpace":"disk","version":"v1","releaseChannel":"rc","timezone":"tz","virtualizationType":"vt","containerType":"ct","customInfo":"ci","machineGuid":"mg","hostLabels":{"only":""},"mlInfo":{"mlCapable":true}},"updatedAt":"2023-11-14T22:13:21.999999Z","machineGuid":"guid-1","child":true,"nodeId":"node-1","mlInfo":{"mlEnabled":true},"nodeInfo":{"capabilities":[{"name":"agent","version":1,"enabled":true}]},"nodeInstanceInfo":{"capabilities":[{"name":"inst","version":2}]}}"#,
        ),
        (
            "UpdateNodeInfo",
            "1203b201001a004200",
            r#"{"data":{"mlInfo":{}},"updatedAt":"1970-01-01T00:00:00Z","mlInfo":{}}"#,
        ),
        (
            "UpdateNodeInstanceManifest",
            "0a07636c61696d2d3112066e6f64652d311a05080510f02e523e0a260a026631120468656c701a01611a01621a03630a6420072803320b0102030405060708090a0b0a0220640a100a0266ff206428ffffffff0f3202020b",
            r#"Can't parse this message. Malformed or wrong parser used."#,
        ),
        (
            "UpdateNodeInstanceManifest",
            "1a005200",
            r#"{"updatedAt":"1970-01-01T00:00:00Z","functions":{}}"#,
        ),
        (
            "AlarmLogEntry",
            "0a046e6f64651205636c61696d1a05636861727422046e616d654080e2cfaa064a046861736850e0c7ffffffffffffff015a02747a6204657865636a037372637203636d64780a8001ffffffff0f8801069801ffffffffffffffffff01a00102a80103b00101ba01027673c201036f7673c9010000000000000080d101000000000000f87fd80101e20104696e666fea0103637478f00109fa0103746964820205636e616d658a020473756dff90020b",
            r#"Can't parse this message. Malformed or wrong parser used."#,
        ),
        (
            "ContextsUpdated",
            "0a2c0a036374781080e2cfaa06186420c801280132075469746c6520ff38a84642046c696e654a0125520366616d0a001205636c61696d1a046e6f646520ffffffffffffffffff01288080f9c0c1c48203",
            r#"Can't parse this message. Malformed or wrong parser used."#,
        ),
        ("ProvideAlarmConfiguration", "1200", r#"{"config":{}}"#),
        (
            "DisconnectReq",
            "083c10011a00200722036f7574",
            r#"{"reconnectAfterSeconds":"60","permaban":true,"createdAt":"1970-01-01T00:00:00Z","errorCode":7}"#,
        ),
        (
            "SendNodeInstances",
            "0a01631a0173",
            r#"{"claimId":"c","spaceId":"s"}"#,
        ),
        (
            "DisconnectReq",
            "0a",
            r#"Can't parse this message. Malformed or wrong parser used."#,
        ),
        ("cmd", "", r#"Don't know this message type by name."#),
        (
            "UpdateChartConfigs",
            "",
            r#"Don't know this message type by name."#,
        ),
        ("Nope", "", r#"Don't know this message type by name."#),
        (
            "UpdateNodeInstanceManifest",
            "1a0b0880808080808080808001",
            r#"Failed to convert this message to JSON."#,
        ),
        (
            "SendAlarmConfiguration",
            "0a0d3c613e22e280a809010ac3a922",
            r#"{"configHash":"\u003ca\u003e\"\u2028\t\u0001\né\""}"#,
        ),
    ];
    for (name, data, expected) in cases {
        assert_eq!(to_json(name, &unhex(data)), expected, "{name} {data}");
    }
}

const DOUBLES: [(f64, &str); 10] = [
    (-0.0, r#"{"value":-0}"#),
    (1.0, r#"{"value":1}"#),
    (0.1, r#"{"value":0.1}"#),
    (1.0 / 3.0, r#"{"value":0.33333333333333331}"#),
    (1e15, r#"{"value":1e+15}"#),
    (1e-5, r#"{"value":1e-05}"#),
    (-2.5e300, r#"{"value":-2.5e+300}"#),
    (f64::NAN, r#"{"value":"NaN"}"#),
    (f64::NEG_INFINITY, r#"{"value":"-Infinity"}"#),
    (5e-324, r#"{"value":4.94065645841247e-324}"#),
];

const TIMES: [(&str, &str); 7] = [
    ("1a0408001000", r#"{"updatedAt":"1970-01-01T00:00:00Z"}"#),
    (
        "1a0b088098ecc50310c096b102",
        r#"{"updatedAt":"2000-02-29T00:00:00.005Z"}"#,
    ),
    (
        "1a0e08ffffffffffffffffff0110e807",
        r#"{"updatedAt":"1969-12-31T23:59:59.000001Z"}"#,
    ),
    (
        "1a0d088092b8c398feffffff011001",
        r#"{"updatedAt":"0001-01-01T00:00:00.000000001Z"}"#,
    ),
    (
        "1a0d08ff82d1ffaf0710ff93ebdc03",
        r#"{"updatedAt":"9999-12-31T23:59:59.999999999Z"}"#,
    ),
    (
        "1a09088083d1ffaf071000",
        r#"Failed to convert this message to JSON."#,
    ),
    (
        "1a0d080010ffffffffffffffffff01",
        r#"Failed to convert this message to JSON."#,
    ),
];

/// Numbers and times as C++ prints them.
#[test]
fn json_numbers_and_times() {
    let double = |value: f64| {
        let mut data = vec![0xc9, 0x01];
        data.extend_from_slice(&value.to_le_bytes());
        to_json("AlarmLogEntry", &data)
    };
    for (value, expected) in DOUBLES {
        assert_eq!(double(value), expected);
    }
    for (data, expected) in TIMES {
        assert_eq!(
            to_json("UpdateNodeInstanceManifest", &unhex(data)),
            expected
        );
    }
}

/// The names of `topic_names` and `compulsory_topics` in `aclk_util.c`, and of `rx_msgs` in `aclk_rx_msgs.c`.
#[test]
fn names() {
    let topics: Vec<_> = Topic::ALL.iter().map(|t| t.name()).collect();
    assert_eq!(
        topics.join(" "),
        "chart alarms meta inbox-cmd agent-connection inbox-cmd-v1 create-node-instance node-instance-connection \
         chart-and-dims-updated chart-configs-updated reset-charts chart-retention-updated node-instance-info \
         alarm-log-v2 alarm-checkpoint alarm-config alarm-snapshot-v2 node-instance-collectors contexts-snapshot \
         contexts-updated node-instance-manifest"
    );
    let optional: Vec<_> = Topic::ALL.iter().filter(|t| !t.is_compulsory()).collect();
    assert_eq!(optional, [&Topic::NodeInstanceManifest]);
    assert_eq!(Topic::from_name("alarm-log-v2"), Some(Topic::AlarmLog));
    assert_eq!(Topic::from_name("alarm-log"), None);
    assert_eq!(RxMessage::ALL.len(), 14);
    assert_eq!(RxMessage::from_name("cmd"), Some(RxMessage::Cmd));
    assert_eq!(RxMessage::from_name("cmd2"), None);
    assert!(RxMessage::UpdateChartConfigs.is_obsolete());
    assert_eq!(TxMessage::AlarmLogEntry.topic(), Topic::AlarmLog);
}
