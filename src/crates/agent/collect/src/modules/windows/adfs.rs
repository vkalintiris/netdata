// SPDX-License-Identifier: GPL-3.0-or-later
//! Active Directory Federation Services: the object `AD FS`.

use nd_collect_framework::perf::{Object, Row};

use super::tables::counter_charts;
use super::{Collector, Env, ModuleDef, OneRow, windows_module};
use crate::{ChartDef, Charts, Cx, Failure, Instance, Module, Value, dim};

pub(super) const MODULE: ModuleDef = windows_module::<Federation>("PerflibADFS");

static OBJECT: Object = Object {
    name: "AD FS",
    counters: COUNTERS,
};

/// The time of one query on average since the last sample, in microseconds. The number in the block is the sum of all.
fn average_time(row: &Row, counter: &str) -> Value {
    row.scaled(counter, 1e6)
}

counter_charts! {
    type_id: "adfs", contexts: "adfs.", rates: Row::raw, gauges: average_time,
    static CHARTS, COUNTERS;
    rate "ad_login_connection_failures", "ad", 21198, "failures/s", "Connection failures":
        "connection" = "AD Login Connection Failures";
    rate "certificate_authentications", "ad", 21199, "authentications/s", "User Certificate authentications":
        "authentications" = "Certificate Authentications";
    rate "db_artifact_failures", "db artifact", 21200, "failures/s", "Connection failures to the artifact database":
        "connection" = "Artifact Database Connection Failures";
    gauge "db_artifact_query_time_seconds", "db artifact", 21201, "seconds", "Time taken for an artifact database query":
        "query_time" = "Average Artifact Database Query Time" * 1 / 1000000;
    rate "db_config_failures", "db config", 21202, "failures/s", "Connection failures to the configuration database":
        "connection" = "Configuration Database Connection Failures";
    gauge "db_config_query_time_seconds", "db config", 21203, "seconds", "Time taken for a configuration database query":
        "query_time" = "Average Config Database Query Time" * 1 / 1000000;
    rate "device_authentications", "auth", 21204, "authentications/s", "Device authentications":
        "authentications" = "Device Authentications";
    rate "extranet_account_lockouts", "auth", 21205, "lockouts/s", "Extranet account lockouts":
        "lockouts" = "Extranet Account Lockouts";
    rate "external_authentications", "auth", 21206, "authentications/s", "Authentications from external MFA providers":
        "success" = "External Authentications",
        "failure" = "External Authentication Failures";
    rate "federated_authentications", "auth", 21207, "authentications/s", "Authentications from Federated Sources":
        "authentications" = "Federated Authentications";
    rate "federation_metadata_requests", "auth", 21208, "requests/s", "Federation Metadata requests":
        "requests" = "Federation Metadata Requests";
    rate "oauth_authorization_requests", "oauth", 21209, "requests/s", "Incoming requests to the OAuth Authorization endpoint":
        "requests" = "OAuth AuthZ Requests";
    rate "oauth_client_authentications", "oauth", 21210, "authentications/s", "OAuth client authentications":
        "success" = "OAuth Client Authentications",
        "failure" = "OAuth Client Authentications Failures";
    rate "oauth_client_credentials_requests", "oauth", 21211, "requests/s", "OAuth client credentials requests":
        "success" = "OAuth Client Credentials Requests",
        "failure" = "OAuth Client Credentials Request Failures";
    rate "oauth_client_privkey_jwt_authentications", "oauth", 21212, "authentications/s", "OAuth client private key JWT authentications":
        "success" = "OAuth Client Private Key Jwt Authentications",
        "failure" = "OAuth Client Private Key Jwt Authentication Failures";
    rate "oauth_client_secret_basic_authentications", "oauth", 21213, "authentications/s", "OAuth client secret basic authentications":
        "success" = "OAuth Client Secret Basic Authentications",
        "failure" = "OAuth Client Secret Basic Authentication Failures";
    rate "oauth_client_secret_post_authentications", "oauth", 21214, "authentications/s", "OAuth client secret post authentications":
        "success" = "OAuth Client Secret Post Authentications",
        "failure" = "OAuth Client Secret Post Authentication Failures";
    rate "oauth_client_windows_authentications", "oauth", 21215, "authentications/s", "OAuth client windows integrated authentications":
        "success" = "OAuth Client Windows Integrated Authentications",
        "failure" = "OAuth Client Windows Integrated Authentication Failures";
    rate "oauth_logon_certificate_requests", "oauth", 21216, "requests/s", "OAuth logon certificate requests":
        "success" = "OAuth Logon Certificate Token Requests",
        "failure" = "OAuth Logon Certificate Request Failures";
    rate "oauth_password_grant_requests", "oauth", 21217, "authentications/s", "OAuth password grant requests":
        "success" = "OAuth Password Grant Requests",
        "failure" = "OAuth Password Grant Request Failures";
    rate "oauth_token_requests_success" in "oauth_token_requests", "oauth", 21218, "requests/s", "Successful RP token requests over OAuth protocol":
        "success" = "OAuth Token Requests";
    rate "passive_requests", "requests", 21219, "requests/s", "Passive requests":
        "passive" = "Passive Requests";
    rate "passport_authentications", "auth", 21220, "authentications/s", "Microsoft Passport SSO authentications":
        "passport" = "Microsoft Passport Authentications";
    rate "password_change_requests", "auth", 21221, "requests/s", "Password change requests":
        "success" = "Password Change Successful Requests",
        "failure" = "Password Change Failed Requests";
    rate "samlp_token_requests_success", "requests", 21222, "requests/s", "Successful RP token requests over SAML-P protocol":
        "success" = "SAML-P Token Requests";
    rate "wstrust_token_requests_success", "requests", 21227, "requests/s", "Successful RP token requests over WS-Trust protocol":
        "success" = "WS-Trust Token Requests";
    rate "sso_authentications", "auth", 21223, "authentications/s", "SSO authentications":
        "success" = "SSO Authentications",
        "failure" = "SSO Authentication Failures";
    rate "token_requests", "requests", 21224, "requests/s", "Token access requests":
        "requests" = "Token Requests";
    rate "userpassword_authentications", "auth", 21225, "authentications/s", "AD U/P authentications":
        "success" = "U/P Authentications",
        "failure" = "U/P Authentication Failures";
    rate "windows_integrated_authentications", "auth", 21226, "authentications/s", "Windows integrated authentications using Kerberos or NTLM":
        "authentications" = "Windows Integrated Authentications";
    rate "wsfed_token_requests_success", "requests", 21228, "requests/s", "Successful RP token requests over WS-Fed protocol":
        "success" = "WS-Fed Token Requests";
}

struct Federation {
    service: OneRow,
    charts: Charts<Row>,
}

impl Collector for Federation {
    const EVERY: u32 = 10;

    fn start(env: &Env) -> Result<Box<dyn Module>, Failure> {
        Ok(Box::new(Self {
            service: OneRow::new(env, &OBJECT),
            charts: env.table(CHARTS).charts(Instance::default()),
        }))
    }
}

impl Module for Federation {
    fn collect(&mut self, cx: &Cx<'_>) -> Result<(), Failure> {
        // without the object the charts stay and get a gap
        let Some(service) = self.service.read(cx)? else {
            return Ok(());
        };
        if service.is_new() {
            self.charts.restart_rates();
        }
        self.charts.update(cx, service);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use nd_collect_framework::perf::FakeObject;

    use super::*;
    use crate::modules::windows::Rig;

    #[test]
    fn every_chart_of_the_table_is_made_at_the_first_tick() {
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        // the counter at place `n` reads `n`
        let values: Vec<_> = (0..COUNTERS.len() as u64).collect();
        let service = FakeObject::new(OBJECT.name).counters(COUNTERS).row(&values);
        rig.setup.shared.machine.set([service]);
        rig.collect().unwrap();

        let charts = rig.recorder.charts();
        assert_eq!(charts.len(), CHARTS.len());
        // the places of C, one for each chart
        let mut priorities: Vec<_> = charts.values().map(|chart| chart.priority).collect();
        priorities.sort_unstable();
        assert_eq!(priorities, (21198..=21228).collect::<Vec<_>>());
        for (id, chart) in &charts {
            assert_eq!(chart.module, "PerflibADFS", "{id}");
            assert!(chart.dimensions.iter().all(|d| d.value.is_some()), "{id}");
        }
        let tokens = &charts["adfs.oauth_token_requests_success"];
        assert_eq!(tokens.context, "adfs.oauth_token_requests");
    }

    /// Two samples of a real server, which `Get-Counter` showed as 80 ms for the one query between them.
    #[test]
    fn a_query_takes_the_time_that_windows_shows() {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../perfdata/tests/recorded");
        let file = |name: &str| std::fs::read(folder.join(name)).unwrap();
        let mut rig = Rig::start(&MODULE, Path::new(""), []).unwrap();
        for block in ["adfs.1.perf", "adfs.2.perf"] {
            let machine = &rig.setup.shared.machine;
            machine.replay(file(block), file("names-3778d682.names"));
            rig.after(10).unwrap();
        }

        let chart = rig
            .recorder
            .chart("adfs.db_config_query_time_seconds")
            .unwrap();
        let query = chart.dimension("query_time").unwrap();
        assert_eq!(query.divisor, 1_000_000);
        let microseconds = query.value.unwrap();
        assert!((75_000..=85_000).contains(&microseconds), "{microseconds}");
    }
}
