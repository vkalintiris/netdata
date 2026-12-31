// SPDX-License-Identifier: GPL-3.0-or-later
//! The UUID of a domain, which the names of its charts carry.
//!
//! libxenstat does not give it. libxl would, but its structs change with every release. The same value is in two
//! stable places: for a guest, xenstore has `/local/domain/N/vm` = `/vm/<uuid>`; dom0 has no such node, but the
//! kernel shows its own in `/sys/hypervisor/uuid`.

use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::path::Path;

/// What a domain has that nobody gave a UUID.
const NIL: &str = "00000000-0000-0000-0000-000000000000";

const LENGTH: usize = NIL.len();

/// The UUID at the start of `text`, in lower case.
fn parse(text: &[u8]) -> Option<String> {
    let uuid = text.get(..LENGTH)?;
    let well_formed = uuid.iter().enumerate().all(|(at, byte)| match at {
        8 | 13 | 18 | 23 => *byte == b'-',
        _ => byte.is_ascii_hexdigit(),
    });
    well_formed.then(|| String::from_utf8_lossy(uuid).to_ascii_lowercase())
}

/// How many looks a domain may go without a UUID before it is taken for one that never gets any, as a stub domain.
const PATIENCE: u32 = 5;

enum Known {
    Uuid(String),
    MissingFor(u32),
}

/// What was read for each domain before. A domain that is destroyed loses its node of xenstore while libxenstat still
/// lists it, and must keep the names it had.
#[derive(Default)]
pub struct Uuids {
    domains: HashMap<u32, Known>,
}

impl Uuids {
    /// What to take for the domain, given what could be read now. `None`: not known yet.
    pub fn resolve(&mut self, id: u32, found: Option<String>) -> Option<String> {
        if let Some(uuid) = found {
            self.domains.insert(id, Known::Uuid(uuid.clone()));
            return Some(uuid);
        }
        match self.domains.entry(id).or_insert(Known::MissingFor(0)) {
            Known::Uuid(uuid) => Some(uuid.clone()),
            Known::MissingFor(looks) => {
                *looks = looks.saturating_add(1);
                (*looks >= PATIENCE).then(|| NIL.to_owned())
            }
        }
    }

    /// Forgets the domains that are not there any more.
    pub fn retain(&mut self, is_there: impl Fn(u32) -> bool) {
        self.domains.retain(|id, _| is_there(*id));
    }
}

/// `read_store` reads a node of xenstore; `own` is the file of the kernel about the domain we run in, dom0.
pub fn of_domain(
    id: u32,
    own: &Path,
    read_store: impl FnOnce(CString) -> Option<Vec<u8>>,
) -> Option<String> {
    if id == 0 {
        fs::read(own).ok().and_then(|text| parse(&text))
    } else {
        CString::new(format!("/local/domain/{id}/vm"))
            .ok()
            .and_then(read_store)
            .and_then(|path| parse(path.strip_prefix(b"/vm/")?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID: &str = "0c5a0f1e-7d2b-4c11-9b3a-2f6de1a90c47";

    #[test]
    fn a_guest_has_it_in_xenstore_and_dom0_in_a_file_of_the_kernel() {
        let directory = tempfile::tempdir().unwrap();
        let own = directory.path().join("uuid");
        fs::write(&own, format!("{}\n", UUID.to_uppercase())).unwrap();

        let guest = of_domain(7, &own, |path| {
            assert_eq!(path.as_bytes(), b"/local/domain/7/vm");
            Some(format!("/vm/{UUID}").into_bytes())
        });
        assert_eq!(guest.as_deref(), Some(UUID));
        let dom0 = of_domain(0, &own, |_| panic!("dom0 has no node"));
        assert_eq!(dom0.as_deref(), Some(UUID));
    }

    #[test]
    fn what_cannot_be_read_is_not_known() {
        let missing = Path::new("/nonexistent/uuid");
        assert_eq!(of_domain(0, missing, |_| None), None);
        assert_eq!(of_domain(7, missing, |_| None), None);
        for value in [
            "/vm/",
            "/vm/not-a-uuid",
            UUID,
            "/vm/0c5a0f1e07d2b04c1109b3a02f6de1a90c47",
        ] {
            assert_eq!(
                of_domain(7, missing, |_| Some(value.into())),
                None,
                "{value}"
            );
        }
    }

    #[test]
    fn a_domain_keeps_what_was_read_and_gets_nil_only_after_a_while() {
        let mut uuids = Uuids::default();
        assert_eq!(
            uuids.resolve(7, Some(UUID.to_owned())).as_deref(),
            Some(UUID)
        );
        for _ in 0..2 * PATIENCE {
            assert_eq!(uuids.resolve(7, None).as_deref(), Some(UUID));
        }

        for _ in 1..PATIENCE {
            assert_eq!(uuids.resolve(8, None), None);
        }
        assert_eq!(uuids.resolve(8, None).as_deref(), Some(NIL));

        uuids.retain(|id| id != 7);
        assert_eq!(uuids.resolve(7, None), None);
    }
}
