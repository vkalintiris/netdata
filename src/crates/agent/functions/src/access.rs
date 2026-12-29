// SPDX-License-Identifier: GPL-3.0-or-later

use nd_plugin_proto::command::Access;

use crate::reply::{Reply, status};

const SIGNED_ID: u32 = 1 << 0;
const SAME_SPACE: u32 = 1 << 1;
const COMMERCIAL_SPACE: u32 = 1 << 2;

/// The permission names of the APIs and of Cloud, by bit.
const NAMES: [(u32, &str); 11] = [
    (SIGNED_ID, "signed-in"),
    (SAME_SPACE, "same-space"),
    (COMMERCIAL_SPACE, "commercial"),
    (1 << 3, "anonymous-data"),
    (1 << 4, "sensitive-data"),
    (1 << 5, "view-config"),
    (1 << 6, "edit-config"),
    (1 << 7, "view-notifications-config"),
    (1 << 8, "edit-notifications-config"),
    (1 << 9, "view-alerts-silencing"),
    (1 << 10, "edit-alerts-silencing"),
];

/// The names of the permissions in `access`.
pub fn access_names(access: Access) -> impl Iterator<Item = &'static str> {
    NAMES
        .iter()
        .filter(move |(bit, _)| access.0 & bit != 0)
        .map(|(_, name)| *name)
}

/// The permission with this name; `none` and unknown names have no bits.
pub fn access_from_name(name: &str) -> Access {
    Access(
        NAMES
            .iter()
            .find(|(_, n)| *n == name)
            .map_or(0, |(bit, _)| *bit),
    )
}

/// An anonymous caller is told to sign in (412), a signed in one that it may not (403).
pub(crate) fn denial_status(user: Access) -> u16 {
    if user.0 & SIGNED_ID != 0 {
        status::FORBIDDEN
    } else {
        status::PRECONDITION_FAILED
    }
}

pub(crate) fn check(user: Access, required: Access) -> Result<(), Reply> {
    let missing = required.0 & !user.0;
    if missing == 0 {
        return Ok(());
    }
    let code = denial_status(user);
    let message = if missing & SIGNED_ID != 0 {
        "You need to be authenticated via Netdata Cloud Single-Sign-On (SSO) to access this feature. Sign-in on \
         this dashboard, or access your Netdata via https://app.netdata.cloud."
    } else if missing & SAME_SPACE != 0 {
        "You need to login to the Netdata Cloud space this agent is claimed to, to access this feature."
    } else if missing & COMMERCIAL_SPACE != 0 {
        return Err(Reply::error_with_key(
            code,
            Some("ErrCommercialRequired"),
            "This feature is only available for commercial users and supporters of Netdata. To use it, please \
             upgrade your space. Thank you for supporting Netdata. If the space was upgraded recently, sign out and \
             sign in again on the Agent dashboard.",
        ));
    } else {
        let names: Vec<_> = access_names(Access(missing)).collect();
        return Err(Reply::error(
            code,
            &format!(
                "This feature requires additional permissions: {}.",
                names.join(", ")
            ),
        ));
    };
    Err(Reply::error(code, message))
}
