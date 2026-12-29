// SPDX-License-Identifier: GPL-3.0-or-later
//! The API of an agent that has one node and collects nothing, to try endpoints and to compare them with another daemon.
//!
//! ```text
//! serve <address:port> <varlib> <machine guid> <hostname>
//! ```

use std::error::Error;
use std::path::Path;
use std::sync::Arc;

use nd_api::endpoints::*;
use nd_api::*;
use nd_http::{Bearer, Request, Response, StaticFiles};
use nd_text::JsonWriter;
use uuid::Uuid;

struct OneHost(Arc<Host>);

impl Hosts for OneHost {
    fn localhost(&self) -> Arc<Host> {
        self.0.clone()
    }
    fn by_guid(&self, guid: &str) -> Option<Arc<Host>> {
        (self.0.machine_guid.to_string() == guid).then(|| self.0.clone())
    }
    fn by_node_id(&self, id: &str) -> Option<Arc<Host>> {
        self.0
            .node_id
            .filter(|own| own.to_string() == id)
            .map(|_| self.0.clone())
    }
    fn by_hostname(&self, name: &str) -> Option<Arc<Host>> {
        (self.0.hostname == name).then(|| self.0.clone())
    }
    fn all(&self) -> Vec<Arc<Host>> {
        vec![self.0.clone()]
    }
}

struct Nothing;

impl Cloud for Nothing {
    fn claim_id(&self) -> Option<Uuid> {
        None
    }
    fn is_claim_id_of_any(&self, _: Uuid) -> bool {
        false
    }
    fn can_be_claimed(&self) -> bool {
        true
    }
    fn claim(&self, _: &Claim<'_>) -> Result<(), String> {
        Err("this program cannot claim".into())
    }
    fn write_status(&self, json: &mut JsonWriter, now: i64) {
        json.member_add_object("cloud");
        json.member_add_uint64("id", 0);
        json.member_add_string("status", "available");
        json.member_add_time_t("since", now);
        json.member_add_time_t("age", 0);
        json.member_add_string("url", "https://app.netdata.cloud");
        json.member_add_string("reason", "Agent is not claimed yet");
        json.object_close();
    }
}

impl ChildTokens for Nothing {
    fn get_token(&self, _: &Caller<'_>, _: &TokenRequest) -> Result<Reply, ApiError> {
        Err(ApiError::unavailable())
    }
}

impl StreamState for Nothing {
    fn receivers(&self) -> usize {
        0
    }
    fn accepts_children(&self) -> bool {
        true
    }
    fn status(&self, _: &Host) -> Option<ChildStatus> {
        Some(ChildStatus {
            db_status: "online",
            db_liveness: "live",
            ingest_type: "localhost",
            ingest_status: "online",
            first: 0,
            last: 0,
        })
    }
}

impl RegistryFacts for Nothing {
    fn claim_id(&self, _: &Host) -> Option<String> {
        None
    }
    fn cloud_status(&self) -> &'static str {
        "available"
    }
    fn cloud_url(&self) -> String {
        "https://app.netdata.cloud".into()
    }
    fn anonymous_statistics(&self) -> bool {
        false
    }
}

impl BadgeSource for Nothing {
    fn value(&self, _: &Caller<'_>, request: &BadgeRequest) -> Result<BadgeValue, ApiError> {
        // a chart named after the value it has
        Ok(match request.chart.strip_prefix("test.") {
            Some(value) => BadgeValue::Chart {
                name: request.chart.clone(),
                units: "units/s".into(),
                update_every: 1,
                all_rates: false,
                value: value.replace('_', ".").parse().ok(),
            },
            None => BadgeValue::ChartNotFound,
        })
    }
}

impl HealthCommands for Nothing {
    fn manage(&self, _: &Params) -> Reply {
        Reply::new(nd_http::ContentType::TextPlain, "")
    }
}

struct Web {
    site: Site,
    files: StaticFiles,
    tokens: Arc<BearerTokens>,
}

impl nd_http::Handler for Web {
    fn handle(&self, req: &Request, resp: &mut Response) {
        self.site.serve(&self.files, req, resp);
    }
    fn bearer(&self, token: &str) -> Bearer {
        self.tokens.lookup(token)
    }
    fn bearer_protected(&self) -> bool {
        self.tokens.is_protected()
    }
    fn completed(&self, req: &Request, done: &nd_http::Completed) {
        self.site.transactions.sent(req.transaction, done.sent);
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [address, varlib, guid, hostname] = args.as_slice() else {
        return Err("give an address, a directory, a machine GUID and a hostname".into());
    };
    let varlib = Path::new(varlib);
    let agent = Arc::new(Host {
        machine_guid: Uuid::parse_str(guid)?,
        node_id: None,
        hostname: hostname.clone(),
        local: true,
    });
    let hosts = Arc::new(OneHost(agent.clone()));
    let nothing = Arc::new(Nothing);
    let tokens = Arc::new(BearerTokens::open(varlib, agent.machine_guid, false));
    let transactions = Transactions::new();
    let mut registry = nd_registry::Config::new(&varlib.join("registry"));
    registry.enabled = true;
    let registry = nd_registry::Registry::open(registry);

    let router = Router::new()
        .on(Endpoint::Me, Me)
        .on(Endpoint::Settings, Settings::new(varlib))
        .on(
            Endpoint::Claim,
            ClaimEndpoint::new(varlib, agent.clone(), nothing.clone(), false),
        )
        .on(
            Endpoint::StreamInfo,
            StreamInfo {
                hosts: hosts.clone(),
                streams: nothing.clone(),
            },
        )
        .on(Endpoint::Badge, Badge(nothing.clone()))
        .on(
            Endpoint::Manage,
            Manage {
                key: ManagementKey::open(&varlib.join("netdata.api.key")),
                health: nothing.clone(),
            },
        )
        .on(
            Endpoint::BearerProtection,
            BearerProtection {
                agent,
                cloud: nothing.clone(),
                tokens: tokens.clone(),
            },
        )
        .on(
            Endpoint::BearerGetToken,
            BearerGetToken {
                cloud: nothing.clone(),
                tokens: tokens.clone(),
                children: nothing.clone(),
            },
        )
        .on(
            Endpoint::Progress,
            ProgressEndpoint {
                transactions: transactions.clone(),
                ask_function: Box::new(|_| {}),
            },
        )
        .on(
            Endpoint::Registry,
            RegistryEndpoint {
                registry: Arc::new(registry),
                hosts: hosts.clone(),
                tokens: tokens.clone(),
                facts: nothing,
            },
        );
    let site = Site {
        hosts,
        router,
        transactions,
        netdata_conf: Box::new(|| b"# nothing is configured\n".to_vec()),
        mcp: None,
        stopping: Box::new(|| false),
    };
    let config = nd_http::Config {
        bind_to: address.clone(),
        ..Default::default()
    };
    let web = Web {
        site,
        files: StaticFiles::new("/nonexistent"),
        tokens,
    };
    let server = nd_http::Server::bind(config, Arc::new(web))?;
    let stop = async {
        // without the signal the program runs until it is killed
        let _ = tokio::signal::ctrl_c().await;
    };
    server.run(stop).await;
    Ok(())
}
