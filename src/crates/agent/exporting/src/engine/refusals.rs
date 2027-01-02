// SPDX-License-Identifier: GPL-3.0-or-later
//! Batches that a receiver refuses for good, and what the log says about them.

use std::time::{Duration, Instant};

/// How often one instance says that it was refused.
const EVERY: Duration = Duration::from_secs(60);

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Refusal {
    pub(crate) status: u16,
    /// The start of what the receiver said.
    pub(crate) excerpt: String,
}

/// Whether sending the same request again cannot succeed: a 4xx, unless it asks to try later.
pub(super) fn is_final(status: u16) -> bool {
    (400..500).contains(&status) && status != 408 && status != 429
}

#[derive(Default)]
struct Limit {
    last: Option<Instant>,
    silent: u64,
}

impl Limit {
    /// How many went unreported before this one, when it is time to report.
    fn pass(&mut self, now: Instant) -> Option<u64> {
        if self
            .last
            .is_some_and(|last| now.duration_since(last) < EVERY)
        {
            self.silent += 1;
            return None;
        }
        self.last = Some(now);
        Some(std::mem::take(&mut self.silent))
    }
}

/// The messages of one instance. Refused credentials have a limit of their own, so that no other refusal hides them.
#[derive(Default)]
pub(super) struct Refusals {
    credentials: Limit,
    other: Limit,
}

impl Refusals {
    /// The message to log for a refusal, if one is due.
    pub(super) fn message(
        &mut self,
        instance: &str,
        refusal: &Refusal,
        now: Instant,
    ) -> Option<String> {
        let Refusal { status, excerpt } = refusal;
        let credentials = matches!(status, 401 | 403);
        let (limit, hint) = if credentials {
            (&mut self.credentials, ": check 'username' and 'password'")
        } else {
            (&mut self.other, "")
        };
        let silent = limit.pass(now)?;
        let more = if silent == 0 {
            String::new()
        } else {
            format!(" ({silent} more since the last such message)")
        };
        Some(format!(
            "EXPORTING: '{instance}' was refused with status {status}{hint}. The batch is dropped{more}. Reply: \
             '{excerpt}'"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_of_the_client_are_final_unless_they_may_pass() {
        assert!([400, 401, 403, 404, 413, 499].into_iter().all(is_final));
        assert!(
            ![200, 301, 399, 408, 429, 500, 503]
                .into_iter()
                .any(is_final)
        );
    }

    #[test]
    fn messages_are_limited_and_do_not_hide_credentials() {
        let mut refusals = Refusals::default();
        let start = Instant::now();
        let mut say = |status, seconds| {
            let refusal = Refusal {
                status,
                excerpt: "why".to_string(),
            };
            refusals.message("x", &refusal, start + Duration::from_secs(seconds))
        };
        let first = say(400, 0).expect("the first");
        assert!(
            first.contains("status 400") && first.contains("'why'"),
            "{first}"
        );
        assert_eq!(say(400, 1), None);
        assert_eq!(say(404, 59), None);
        let key = say(401, 59).expect("credentials");
        assert!(
            key.contains("status 401") && key.contains("'password'"),
            "{key}"
        );
        assert_eq!(say(403, 60), None);
        let later = say(400, 60).expect("a minute later");
        assert!(later.contains("2 more"), "{later}");
    }
}
