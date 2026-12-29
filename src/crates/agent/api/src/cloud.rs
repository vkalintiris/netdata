// SPDX-License-Identifier: GPL-3.0-or-later
//! What the API needs of the connection to Netdata Cloud.

use nd_base::Seconds;
use nd_text::JsonWriter;
use uuid::Uuid;

/// What a claim needs. The proxy and the certificate checks come from the configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Claim<'a> {
    pub url: &'a str,
    pub token: &'a str,
    /// Comma separated.
    pub rooms: &'a str,
}

pub trait Cloud: Send + Sync + 'static {
    /// The id this agent has in Cloud, when it is claimed.
    fn claim_id(&self) -> Option<Uuid>;

    /// `id` is the claim id of this agent, or of the parent whose connection it uses.
    fn is_claim_id_of_any(&self, id: Uuid) -> bool;

    /// It is not connected, and not banned.
    fn can_be_claimed(&self) -> bool;

    /// Claims the agent and waits a while for it to be online. The error is for the user.
    fn claim(&self, claim: &Claim<'_>) -> Result<(), String>;

    /// Writes the member `cloud`: status, since when, next attempt.
    fn write_status(&self, json: &mut JsonWriter, now: Seconds);
}
