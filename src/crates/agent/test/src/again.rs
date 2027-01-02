// SPDX-License-Identifier: GPL-3.0-or-later
//! A process for one test: the program of the tests starts itself again with only this test.

use std::process::Command;

/// Says to the process which part it plays. Absent in the process that the user started.
const PART: &str = "ND_TEST_PART";
const ALONE: &str = "alone";

/// The part that [`ThisTest::as_part`] gave to this process.
pub fn part() -> Option<String> {
    std::env::var(PART).ok()
}

/// A test that can run again in a process of its own. Made by [`this_test!`](crate::this_test), or
/// [`the_test!`](crate::the_test) for another one.
#[derive(Clone, Debug)]
pub struct ThisTest {
    name: String,
}

impl ThisTest {
    /// `function` is the path of the test, or of something that was declared in it.
    #[doc(hidden)]
    pub fn around(function: &str) -> Self {
        let test = function
            .trim_end_matches("::here")
            .trim_end_matches("::{{closure}}");
        // the runner of tests leaves out the name of the crate
        let (_, name) = test.split_once("::").expect("a test in a crate");
        Self { name: name.into() }
    }

    /// This test in another process, where [`part`] is `part`. What the process writes has lines of the runner in it too.
    #[track_caller]
    pub fn as_part(&self, part: &str) -> Command {
        // or a part that runs into the code of its parent would start processes without end
        assert_ne!(
            self::part().as_deref(),
            Some(part),
            "a part starts itself again"
        );
        let program = std::env::current_exe().expect("the program of the tests");
        let mut command = Command::new(program);
        command
            .args(["--exact", &self.name])
            .args(["--nocapture", "--include-ignored"])
            .env(PART, part);
        command
    }

    /// Runs `test` in a process where no other test runs. `prepare` can change how that process starts. What stands before and
    /// after this call in the test runs in both processes.
    #[track_caller]
    pub fn alone(&self, prepare: impl FnOnce(&mut Command), test: impl FnOnce()) {
        if part().as_deref() == Some(ALONE) {
            return test();
        }
        let mut command = self.as_part(ALONE);
        prepare(&mut command);
        let output = command.output().expect("the program of the tests");
        let text = String::from_utf8_lossy(&output.stdout);
        let errors = String::from_utf8_lossy(&output.stderr);
        // a process that ran no test ends well too
        assert!(
            output.status.success() && text.contains("1 passed"),
            "{} alone, {}:\n{text}{errors}",
            self.name,
            output.status
        );
    }
}

/// The test that this stands in, as [`ThisTest`]. Nobody writes its name, so a test can be renamed and moved.
#[macro_export]
macro_rules! this_test {
    () => {{
        fn here() {}
        $crate::ThisTest::around(::std::any::type_name_of_val(&here))
    }};
}

/// Another test as [`ThisTest`], by its function: one that does nothing by itself, and plays parts for several tests.
#[macro_export]
macro_rules! the_test {
    ($test:path) => {
        $crate::ThisTest::around(::std::any::type_name_of_val(&$test))
    };
}

/// Runs the rest of a test in a process where no other test runs: for what counts for a whole process, such as signals, the
/// environment, open descriptors or memory.
///
/// ```text
/// #[test]
/// fn nothing_stays_open() {
///     nd_test::alone!(|| { ... });
/// }
/// ```
#[macro_export]
macro_rules! alone {
    ($test:expr) => {
        $crate::this_test!().alone(|_| {}, $test)
    };
}
