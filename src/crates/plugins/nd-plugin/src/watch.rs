// SPDX-License-Identifier: GPL-3.0-or-later
//! Whether the modules let the program go on.

use std::time::Duration;

use nd_collect_framework::{Ending, Look, Running};

use crate::End;

/// The modules at work. They change on other threads between any two of these calls.
pub(crate) trait Modules {
    /// See [`Running::ending`].
    fn ending(&self) -> Option<Ending>;
    /// See [`Running::look_for_stuck`].
    fn look_for_stuck(&self) -> Look;
    /// See [`Running::is_over`].
    fn is_over(&self) -> bool;
    /// See [`Running::why_over`].
    fn why_over(&self) -> String;
}

impl<X> Modules for Running<X> {
    fn ending(&self) -> Option<Ending> {
        self.ending().cloned()
    }
    fn look_for_stuck(&self) -> Look {
        self.look_for_stuck()
    }
    fn is_over(&self) -> bool {
        self.is_over()
    }
    fn why_over(&self) -> String {
        self.why_over()
    }
}

/// How long nothing has to be looked at again, or why the program ends. It `goes_on` without modules when it has Functions.
pub(crate) fn watch(modules: &impl Modules, goes_on: bool) -> Result<Duration, End> {
    let look = modules.look_for_stuck();
    let is_over = !goes_on && modules.is_over();
    // Read last: a module says why the program ends before its thread ends. Read first, it could be missed, and the program
    // would be disabled in place of started again.
    if let Some(ending) = modules.ending() {
        return Err(ending.into());
    }
    match look {
        // silence would tell the daemon the same, later
        Look::AllStuck(modules) => Err(End::failed(format!("nothing works any more: {modules}"))),
        Look::Again(_) if is_over => Err(End::Disable(match modules.why_over() {
            why if why.is_empty() => "there is nothing to collect here".into(),
            why => format!("there is nothing to collect here ({why})"),
        })),
        Look::Again(time) => Ok(time),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    /// The only module that is not stuck ends the program, after so many calls.
    struct EndsAfter {
        calls: Cell<u32>,
        others_hang: bool,
    }

    impl EndsAfter {
        fn has_ended(&self) -> bool {
            let left = self.calls.get();
            self.calls.set(left.saturating_sub(1));
            left == 0
        }
    }

    impl Modules for EndsAfter {
        fn ending(&self) -> Option<Ending> {
            self.has_ended().then(|| Ending::again("a new server"))
        }
        fn look_for_stuck(&self) -> Look {
            if self.has_ended() && self.others_hang {
                Look::AllStuck("others".into())
            } else {
                Look::Again(Duration::MAX)
            }
        }
        fn is_over(&self) -> bool {
            self.has_ended() && !self.others_hang
        }
        fn why_over(&self) -> String {
            String::new()
        }
    }

    #[test]
    fn a_module_that_ends_the_program_is_heard_at_any_moment() {
        for others_hang in [false, true] {
            for calls in 0..5 {
                let modules = EndsAfter {
                    calls: Cell::new(calls),
                    others_hang,
                };
                let end = (0..5).find_map(|_| watch(&modules, false).err());
                assert_eq!(
                    end,
                    Some(End::Again("a new server".into())),
                    "after {calls} calls, others hang: {others_hang}"
                );
            }
        }
    }
}
