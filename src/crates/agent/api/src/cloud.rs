// SPDX-License-Identifier: GPL-3.0-or-later
//! What the API needs of the connection to Netdata Cloud.

use nd_base::Seconds;
use nd_text::JsonWriter;
use uuid::Uuid;

pub trait Cloud: Send + Sync + 'static {
    /// The id this agent has in Cloud, when it is claimed.
    fn claim_id(&self) -> Option<Uuid>;

    /// `id` is the claim id of this agent, or of the parent whose connection it uses.
    fn is_claim_id_of_any(&self, id: Uuid) -> bool;

    /// Writes the member `cloud`: status, since when, next attempt.
    fn write_status(&self, json: &mut JsonWriter, now: Seconds);
}

impl Cloud for nd_cloud::Cloud {
    fn claim_id(&self) -> Option<Uuid> {
        nd_cloud::Cloud::claim_id(self)
    }

    fn is_claim_id_of_any(&self, id: Uuid) -> bool {
        self.claim_id_matches(&id.to_string(), true)
    }

    fn write_status(&self, json: &mut JsonWriter, now: Seconds) {
        self.write_cloud_status(json, now);
    }
}
