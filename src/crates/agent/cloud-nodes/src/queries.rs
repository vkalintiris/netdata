// SPDX-License-Identifier: GPL-3.0-or-later
//! The HTTP requests that Cloud sends over MQTT.
//!
//! This is the only way for them. `nd_http::execute_cloud` reads the request, gives it the rights of a member who is signed
//! in to Cloud, limited by the scope, and makes the HTTP answer with its compression. In between the site answers, and knows
//! until when somebody waits. How many run and wait at once, and how much memory that takes, is limited in `nd_cloud`.

use std::sync::Arc;

use nd_api::{Control, Site};
use nd_cloud::{HttpReply, QueryControl, QueryExecutor, Scope};
use nd_http::{
    Bearer, CloudScope, Completed, Gzip, Handler, HeaderSettings, Request, Response, execute_cloud,
};

/// The API, for requests of Cloud.
pub trait Serve: Send + Sync + 'static {
    fn serve(&self, request: &Request, control: Control<'_>, response: &mut Response);
}

impl Serve for Site {
    fn serve(&self, request: &Request, control: Control<'_>, response: &mut Response) {
        self.serve_cloud(request, control, response);
    }
}

/// Answers the queries of Cloud: what `nd_cloud::Cloud::new` wants.
pub struct Queries {
    pub site: Arc<dyn Serve>,
    /// That of the web server: it knows the tokens, and writes the access log.
    pub handler: Arc<dyn Handler>,
    pub headers: HeaderSettings,
    /// None when the web server does not compress either.
    pub gzip: Option<Gzip>,
}

impl QueryExecutor for Queries {
    fn execute(&self, request: &[u8], control: &QueryControl) -> HttpReply {
        let scope = match control.scope() {
            Scope::Full => CloudScope::Full,
            Scope::LicenseManager => CloudScope::LicenseManager,
        };
        let one = One {
            site: self.site.clone(),
            handler: self.handler.clone(),
            control: control.clone(),
        };
        let reply = execute_cloud(request, &one, &self.headers, self.gzip, scope);
        HttpReply {
            code: reply.code,
            data: reply.data,
        }
    }
}

/// One query.
struct One {
    site: Arc<dyn Serve>,
    handler: Arc<dyn Handler>,
    control: QueryControl,
}

impl Handler for One {
    fn handle(&self, _: &Request, response: &mut Response) {
        response.code = 503;
    }

    fn handle_cloud(&self, request: &Request, response: &mut Response) {
        let gone = || self.control.cancelled();
        let control = Control {
            deadline: self.control.deadline(),
            gone: Some(&gone),
        };
        self.site.serve(request, control, response);
    }

    fn bearer(&self, token: &str) -> Bearer {
        self.handler.bearer(token)
    }

    fn bearer_protected(&self) -> bool {
        self.handler.bearer_protected()
    }

    fn completed(&self, request: &Request, done: &Completed) {
        self.handler.completed(request, done);
    }
}
