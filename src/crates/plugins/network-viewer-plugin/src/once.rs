// SPDX-License-Identifier: GPL-3.0-or-later
//! Answers on stdout without a daemon, for people and scripts.

use std::{io, time::Duration};

use nd_plugin::{Answer, End, Plugin};

use crate::{
    command_line::{Test, read_payload},
    connections,
    functions::Sources,
    limits::Limits,
    topology,
};

/// How long `debug` waits for its answers.
const PATIENCE: Duration = Duration::from_secs(600);

/// The answer of one Function, and nothing around it.
pub fn test(plugin: &Plugin, sources: &Sources, test: &Test) -> Result<(), End> {
    let answer = match test.name {
        topology::NAME => {
            let payload = read_payload(io::stdin().lock()).map_err(End::failed)?;
            let limits = Limits::new(test.timeout);
            topology::answer_within(sources, &test.words, Some(&payload), &limits)
        }
        #[cfg(target_os = "freebsd")]
        crate::network_protocols::NAME => {
            // rates need some time
            std::thread::sleep(Duration::from_secs(1));
            crate::network_protocols::answer(&sources.protocols, &Limits::new(test.timeout))
        }
        _ => connections::answer(sources, &test.words, &Limits::new(test.timeout)),
    };
    plugin.output.send(&answer.body);
    plugin.output.send(b"\n");
    match answer.status {
        200..300 => Ok(()),
        status => Err(End::Failed(format!("the answer has status {status}"))),
    }
}

/// All views, as the daemon would get them. The status is that of a failure, as it has always been.
pub fn debug(plugin: &Plugin, sources: &Sources) -> Result<(), End> {
    let limits = Limits::new(Some(PATIENCE));
    let topology = topology::answer_within(sources, &[], None, &limits);
    plugin.output.send(&as_result(&topology));
    for view in ["sockets:aggregated", "sockets:detailed"] {
        let table = connections::answer(sources, &[view.to_owned()], &limits);
        plugin.output.send(&as_result(&table));
    }
    Err(End::failed("debug: these were all answers"))
}

/// The result of a call that nobody made.
fn as_result(answer: &Answer) -> Vec<u8> {
    let Answer {
        status,
        format,
        expires,
        body,
    } = answer;
    let begin = format!("FUNCTION_RESULT_BEGIN \"123\" {status} \"{format}\" {expires}\n");
    [begin.as_bytes(), body, b"\nFUNCTION_RESULT_END\n"].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_result_is_what_the_daemon_reads() {
        let answer = Answer {
            expires: 7,
            ..Answer::json("{}", 0)
        };
        let expected =
            "FUNCTION_RESULT_BEGIN \"123\" 200 \"application/json\" 7\n{}\nFUNCTION_RESULT_END\n";
        assert_eq!(as_result(&answer), expected.as_bytes());
    }
}
