// SPDX-License-Identifier: GPL-3.0-or-later
//! Windows knows users by ids that are no numbers. They get numbers here, which count while this process runs and are never
//! shown.

use std::{
    io,
    sync::{Mutex, MutexGuard, PoisonError},
};

use indexmap::IndexSet;
use nd_sys::windows::{Sid, account_of};

/// The number for the user of a process that does not let us see whose it is.
pub const UNKNOWN: u32 = 0;

/// The first number that is given. Lower ones stand for nobody, so that tests can use them.
const FIRST: u32 = 1 << 16;

/// Each at the place of its number, counted from [`FIRST`]. A computer has few of them, so they stay.
static IDS: Mutex<IndexSet<Sid, Fixed>> = Mutex::new(IndexSet::with_hasher(Fixed::new()));

/// The standard hasher cannot be made for a `static`, and nobody gains by choosing ids that collide.
type Fixed = std::hash::BuildHasherDefault<std::hash::DefaultHasher>;

fn ids() -> MutexGuard<'static, IndexSet<Sid, Fixed>> {
    IDS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The number that stands for this user.
pub fn number_of(id: &Sid) -> u32 {
    let mut ids = ids();
    let place = match ids.get_index_of(id) {
        Some(place) => place,
        None => ids.insert_full(id.clone()).0,
    };
    let number = u32::try_from(place).ok();
    let number = number.and_then(|place| FIRST.checked_add(place));
    number.unwrap_or(UNKNOWN)
}

fn id_of(number: u32) -> Option<Sid> {
    let place = number.checked_sub(FIRST)?;
    ids().get_index(place as usize).cloned()
}

/// This can ask another computer, which may be gone.
pub fn user(number: u32) -> io::Result<Option<String>> {
    let Some(id) = id_of(number) else {
        return Ok(None);
    };
    let account = account_of(&id)?;
    Ok(Some(if account.domain.is_empty() {
        account.name
    } else {
        format!("{}\\{}", account.domain, account.name)
    }))
}

/// What is shown of one without a name.
pub fn nameless(number: u32) -> String {
    match id_of(number) {
        Some(id) => id.to_string(),
        None if number == UNKNOWN => "Unknown".into(),
        None => number.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::Names;

    /// `S-1-5-` and these numbers.
    fn id(numbers: &[u32]) -> Sid {
        let mut bytes = vec![1, numbers.len() as u8, 0, 0, 0, 0, 0, 5];
        bytes.extend(numbers.iter().flat_map(|number| number.to_le_bytes()));
        Sid::from_bytes(&bytes).unwrap()
    }

    #[test]
    fn a_user_has_one_number_and_its_account_as_name() {
        let system = id(&[18]);
        let number = number_of(&system);
        assert_eq!(number_of(&system), number);
        let nobody = number_of(&id(&[21, 1, 2, 3, 4]));
        assert!(number != UNKNOWN && nobody != UNKNOWN && number != nobody);

        let names = Names::of_users(Path::new(""));
        // both parts are in the language of Windows
        let name = names.name(number);
        assert!(name.contains('\\') && !name.starts_with("S-1"), "{name}");
        assert_eq!(&*names.name(nobody), "S-1-5-21-1-2-3-4");
        assert_eq!(&*names.name(UNKNOWN), "Unknown");
    }
}
