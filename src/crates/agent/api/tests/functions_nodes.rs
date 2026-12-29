//! `functions` of v2 and v3: one node of the model with functions, one without. The members and their order are
//! those that the C daemon gave.

use std::sync::Arc;

use nd_api::endpoints::*;
use nd_api::*;
use nd_base::{DbMode, Seconds};
use nd_contexts::{
    Backend, Catalogue, ChartRow, ContextRecord, DimensionRow, Identity, Settings as Contexts,
    Span, Stored, Unreadable,
};
use nd_functions::{Access, Definition, Functions, HostFunctions, Limits, Origin, local};
use nd_http::route::ApiVersion;
use nd_http::{Acl, Auth, Request, Response, StaticFiles};
use nd_memdb::{MemTier, MemoryMode};
use nd_model::{Backfill, Chart, Hooks, HostData, HostSpec, HostTier, Labels, Settings, Text};
use nd_system_info::{BuildInfo, BuildInputs, Directories, SystemInfo};
use nd_text::JsonWriter;
use serde_json::{Value, json};
use uuid::Uuid;

const AGENT: Uuid = Uuid::from_u128(0xe391e888_05c2_4aac_87f4_3ac26686f301);
const CHILD: Uuid = Uuid::from_u128(0xc2);
const NOW: Seconds = 1_800_000_000;

/// The catalogue stores nothing.
struct Database;

impl Backend for Database {
    fn read_contexts(&self, _: &Uuid, _: &mut dyn FnMut(ContextRecord)) -> Result<(), Unreadable> {
        Ok(())
    }
    fn read_charts(&self, _: &Uuid, _: &mut dyn FnMut(ChartRow<'_>)) -> Result<(), Unreadable> {
        Ok(())
    }
    fn read_dimensions(
        &self,
        _: &Uuid,
        _: &mut dyn FnMut(DimensionRow<'_>),
    ) -> Result<(), Unreadable> {
        Ok(())
    }
    fn read_labels(&self, _: &Uuid) -> Result<Labels, Unreadable> {
        Ok(Labels::default())
    }
    fn stored(&self, _: &Uuid, _: &Uuid) -> Option<Stored> {
        None
    }
    fn forget_samples(&self, _: &Uuid, _: &Uuid) {}
    fn store_context(&self, _: &Uuid, _: &ContextRecord) {}
    fn delete_context(&self, _: &Uuid, _: &str) {}
    fn delete_metric(&self, _: &Uuid) {}
    fn send_updates(&self, _: &Uuid, _: Vec<ContextRecord>, _: u64) {}
    fn send_snapshot(&self, _: &Uuid, _: Vec<ContextRecord>, _: u64) {}
    fn host_surveyed(&self, _: &Uuid) {}
    fn host_retention_changed(&self, _: &Uuid, _: Option<Span>) {}
}

struct Daemon;

impl Hooks for Daemon {
    fn host_data(&self, host: &nd_model::Host) -> HostData {
        nd_contexts::model::host_data(host)
    }
}

/// What describing nodes asks of the other parts of the daemon, of which `functions` shows none.
struct Stubs;

impl AlertFacts for Stubs {
    fn health(&self, _: &Arc<nd_model::Host>) -> HealthState {
        HealthState::Disabled
    }
    fn versions(&self, _: &Arc<nd_model::Host>) -> (u64, u64) {
        (0, 0)
    }
    fn write_chart_alarms(&self, _: &Arc<Chart>, _: &mut JsonWriter) {}
}

impl StreamFacts for Stubs {
    fn source(&self, _: &Arc<nd_model::Host>) -> Option<Link> {
        None
    }
    fn offline_reason(&self, _: &Arc<nd_model::Host>) -> Option<&'static str> {
        None
    }
    fn sender(&self, _: &Arc<nd_model::Host>) -> Option<Sender> {
        None
    }
    fn write_parents(&self, _: &Arc<nd_model::Host>, _: &mut JsonWriter) {}
    fn write_path(&self, _: &Arc<nd_model::Host>, _: &mut JsonWriter) {}
}

impl MlFacts for Stubs {
    fn state(&self, _: &Arc<nd_model::Host>) -> MlState {
        MlState {
            status: "disabled",
            kind: "disabled",
        }
    }
    fn metrics(&self, _: &Arc<nd_model::Host>) -> Option<MlMetrics> {
        None
    }
    fn write_info(&self, _: &Arc<nd_model::Host>, _: &mut JsonWriter) {}
}

impl AgentFacts for Stubs {
    fn started(&self) -> Seconds {
        NOW - 450
    }
    fn nodes_version(&self) -> u64 {
        1
    }
    fn write_functions(&self, _: &Arc<nd_model::Host>, _: &mut JsonWriter) {}
    fn write_chart_functions(&self, _: &Arc<Chart>, _: &mut JsonWriter) {}
    fn dyncfg_available(&self, _: &Arc<nd_model::Host>) -> bool {
        false
    }
}

impl Cloud for Stubs {
    fn claim_id(&self) -> Option<Uuid> {
        None
    }
    fn is_claim_id_of_any(&self, _: Uuid) -> bool {
        false
    }
    fn write_status(&self, _: &mut JsonWriter, _: Seconds) {}
}

struct Nodes;

impl Hosts for Nodes {
    fn localhost(&self) -> Arc<Host> {
        Arc::new(Host {
            machine_guid: AGENT,
            node_id: None,
            hostname: "fxhost".into(),
            local: true,
        })
    }
    fn by_guid(&self, _: &str) -> Option<Arc<Host>> {
        None
    }
    fn by_node_id(&self, _: &str) -> Option<Arc<Host>> {
        None
    }
    fn by_hostname(&self, _: &str) -> Option<Arc<Host>> {
        None
    }
    fn all(&self) -> Vec<Arc<Host>> {
        vec![self.localhost()]
    }
}

struct OfAgent(Arc<HostFunctions>);

impl NodeFunctions for OfAgent {
    fn of(&self, machine_guid: &Uuid) -> Option<Arc<HostFunctions>> {
        (*machine_guid == AGENT).then(|| self.0.clone())
    }
}

fn add_host(hosts: &Arc<nd_model::Hosts>, contexts: &Catalogue<Chart>, name: &str, guid: Uuid) {
    let mut system = SystemInfo::default();
    system.mc_version = 1;
    let engine = Arc::new(MemTier::new(MemoryMode::Alloc, 600, 1));
    let guid_text = guid.to_string();
    let spec = HostSpec {
        machine_guid: &guid_text,
        hostname: name,
        registry_hostname: name,
        os: "linux",
        timezone: "Etc/UTC",
        abbreviated_timezone: "UTC",
        utc_offset: 0,
        program_name: "netdata",
        program_version: "v2",
        update_every: 1,
        ephemeral: false,
        system: Arc::new(system),
        mode: DbMode::DbEngine,
        history: 600,
        tiers: Box::new([HostTier {
            engine,
            grouping: 1,
        }]),
    };
    if guid == AGENT {
        hosts.define_localhost(&spec, NOW).unwrap();
    } else {
        hosts.define_host(&spec, NOW).unwrap();
    }
    let host = hosts.by_guid(&guid).unwrap();
    let identity = Identity {
        hostname: Text::new(name),
        node_id: None,
    };
    let of = contexts.add_host(host.machine_guid, identity, false);
    nd_contexts::model::attach_host(&host, of);
}

struct Fixture {
    site: Site,
    _runtime: tokio::runtime::Runtime,
    _dir: tempfile::TempDir,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let registry = Arc::new(Functions::new(Limits::default()));
    let functions = registry.host(());
    let definition = Definition {
        name: b"fx-admin",
        help: b"Admins only",
        tags: b"top",
        timeout_s: 10,
        priority: 90,
        version: 2,
        access: Access(access::SIGNED_ID),
    };
    let provider = local(|_| nd_functions::Reply::json(200, "{}"));
    assert!(functions.register(Origin::Daemon, definition, provider));

    let contexts = Arc::new(Catalogue::new(Contexts::default(), Box::new(Database), NOW));
    let settings = Settings {
        gap_when_lost: 3,
        backfill: Backfill::New,
        cleanup_obsolete_charts_after: 3600,
        cleanup_orphan_hosts_after: 3600,
        cleanup_ephemeral_hosts_after: 0,
    };
    let hosts = nd_model::Hosts::new(settings, Arc::new(Daemon));
    add_host(&hosts, &contexts, "fxhost", AGENT);
    add_host(&hosts, &contexts, "other", CHILD);

    let stubs = Arc::new(Stubs);
    let view = Arc::new(AgentView {
        hosts,
        contexts,
        build: Arc::new(BuildInfo::new(BuildInputs {
            version: "v2".into(),
            configure: String::new(),
            sqlite_version: String::new(),
            directories: Directories::default(),
        })),
        cloud: stubs.clone(),
        bearer: Arc::new(BearerTokens::open(dir.path(), AGENT, false)),
        alerts: stubs.clone(),
        streams: stubs.clone(),
        ml: stubs.clone(),
        agent: stubs,
    });
    let endpoint = FunctionsEndpoint::new(view, Arc::new(OfAgent(functions)));
    let site = Site {
        hosts: Arc::new(Nodes),
        router: Router::new().on(Endpoint::Functions, endpoint),
        transactions: Transactions::new(),
        netdata_conf: Box::new(Vec::new),
        mcp: None,
        stopping: Box::new(|| false),
    };
    Fixture {
        site,
        _runtime: runtime,
        _dir: dir,
    }
}

fn ask(site: &Fixture, version: ApiVersion, query: &str) -> (String, Value) {
    let version = if version == ApiVersion::V3 { 3 } else { 2 };
    let mut req = Request::default();
    req.path = format!("/api/v{version}/functions");
    req.query = query.into();
    req.acl = Acl::ALL_FEATURES | Acl::API;
    req.auth = Auth {
        access: access::ANONYMOUS_DATA,
        ..Auth::default()
    };
    let mut resp = Response::default();
    site.site
        .serve(&StaticFiles::new("/nonexistent"), &req, &mut resp);
    let body = String::from_utf8(resp.body).unwrap();
    assert_eq!(resp.code, 200, "{body}");
    let value = serde_json::from_str(&body).unwrap();
    (body, value)
}

#[test]
fn the_functions_of_every_node_with_who_has_each() {
    let site = fixture();
    let (text, body) = ask(&site, ApiVersion::V3, "");
    let order: Vec<usize> = [
        "\"api\"",
        "\"nodes\"",
        "\"functions\"",
        "\"versions\"",
        "\"agents\"",
        "\"timings\"",
    ]
    .iter()
    .map(|member| text.find(member).unwrap())
    .collect();
    assert!(order.is_sorted(), "{text}");
    assert_eq!(body["nodes"].as_array().unwrap().len(), 2);
    assert_eq!(
        body["nodes"][0]["st"],
        json!({"ai": 0, "code": 200, "msg": ""})
    );
    assert_eq!(
        body["functions"],
        json!([{
            "name": "fx-admin", "help": "Admins only", "ni": [0], "priority": 90, "version": 2,
            "tags": "top", "access": ["signed-in"]
        }])
    );
    assert_eq!(body["versions"]["nodes_hard_hash"], 1);
}

#[test]
fn a_model_gets_a_shorter_form_and_nodes_can_be_chosen() {
    let site = fixture();
    let (_, body) = ask(&site, ApiVersion::V2, "?options=minify,mcp");
    assert!(body.get("api").is_none() && body.get("timings").is_none());
    assert!(body["functions"][0].get("ni").is_none());
    assert_eq!(body["nodes"][0]["hostname"], "fxhost");

    let (_, body) = ask(
        &site,
        ApiVersion::V3,
        "?options=debug&nodes=nomatch&scope_nodes=fx*",
    );
    assert_eq!(
        body["request"]["mode"],
        json!(["versions", "agents", "nodes"])
    );
    assert_eq!(body["request"]["scope"], json!({"scope_nodes": "fx*"}));
    assert_eq!(body["request"]["selectors"], json!({"nodes": "nomatch"}));
    assert_eq!(
        (&body["nodes"], &body["functions"]),
        (&json!([]), &json!([]))
    );
}
