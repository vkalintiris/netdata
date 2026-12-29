// SPDX-License-Identifier: GPL-3.0-or-later
//! `/api/v3/me`: who the agent thinks the caller is.

use nd_http::AuthMethod;
use nd_text::{JsonOptions, JsonWriter};

use crate::{ApiError, Call, Caller, Operation, Reply, access};

pub struct Me;

impl Operation for Me {
    type Request = ();

    fn parse(&self, _: &Call<'_>) -> Result<(), ApiError> {
        Ok(())
    }

    fn run(&self, caller: &Caller<'_>, (): &()) -> Result<Reply, ApiError> {
        let auth = caller.auth;
        let mut json = JsonWriter::new(JsonOptions::MINIFY);
        json.member_add_string(
            "auth",
            match auth.method {
                AuthMethod::Cloud => "cloud",
                AuthMethod::Bearer => "bearer",
                AuthMethod::God => "god",
                AuthMethod::None => "none",
            },
        );
        json.member_add_uuid("cloud_account_id", Some(auth.account_id.as_bytes()));
        json.member_add_string("client_name", &auth.user_name);
        json.member_add_array("access");
        for name in access::names(auth.access) {
            json.add_array_item_string(name);
        }
        json.array_close();
        json.member_add_string("user_role", auth.role.name());
        Ok(Reply::json(json.finalize()))
    }
}
