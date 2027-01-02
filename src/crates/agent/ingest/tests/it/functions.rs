// SPDX-License-Identifier: GPL-3.0-or-later
//! Lines about functions and configuration go to the daemon.

use crate::daemon::{Daemon, NOW, feed};

#[test]
fn functions_go_out_and_their_results_come_back() {
    let daemon = Daemon::new();
    let mut session = daemon.plugin();
    let id = "00000000000000000000000000000001";
    let lines = format!(
        "FUNCTION GLOBAL 'f' 0 'help'\nFUNCTION_PROGRESS {id} 1 2\n\
         FUNCTION_RESULT_BEGIN {id} 200 application/json {}\n{{}}\nFUNCTION_RESULT_END\n\
         FUNCTION_RESULT_BEGIN nonsense 200 text/plain 1\nSET\nFUNCTION_RESULT_END\n\
         FUNCTION_DEL GLOBAL 'f'\nCONFIG a:b delete\n",
        NOW + 60
    );
    feed(&mut session, &lines).unwrap();
    assert_eq!(
        session.outward().0,
        [
            "function local f timeout=10",
            "progress 1/2",
            &format!("result 200 {} \"{{}}\\n\"", NOW + 60),
            "del f",
            "config a:b",
        ]
    );
    assert_eq!(session.collections(), 5);
}
