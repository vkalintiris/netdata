// SPDX-License-Identifier: GPL-3.0-or-later
//! The command line.

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use crate::system::{self, value_of};

const DEFAULT_KEY: &str = "/etc/ssl/private/journal-upload.pem";
const DEFAULT_CERT: &str = "/etc/ssl/certs/journal-upload.pem";
const DEFAULT_TRUST: &str = "/etc/ssl/ca/trusted.pem";

#[derive(Debug, PartialEq, Eq)]
// paths are longer there; a run has one of these
#[cfg_attr(windows, expect(clippy::large_enum_variant))]
pub(crate) enum Command {
    Help,
    Run(Options),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Options {
    pub(crate) target: Target,
    /// The text that stands for a newline in values; empty for none.
    pub(crate) newline: Vec<u8>,
    pub(crate) verbose: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// Where the environment of Netdata says.
    Netdata,
    /// The socket of a journal of this host.
    Journal(PathBuf),
    Remote(Remote),
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Remote {
    pub(crate) url: String,
    pub(crate) key: Credential,
    pub(crate) cert: Credential,
    pub(crate) trust: Trust,
    pub(crate) namespace: Option<OsString>,
    /// Go on after a failed send.
    pub(crate) keep_trying: bool,
}

/// A file of the TLS client.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Credential {
    pub(crate) path: PathBuf,
    /// The user named it, so it has to be there. The default one is used only when it can be.
    pub(crate) required: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Trust {
    All,
    File(PathBuf),
}

fn credential(given: Option<OsString>, default: &str) -> Credential {
    Credential {
        required: given.is_some(),
        path: system::file_path(given.as_deref().unwrap_or(OsStr::new(default))),
    }
}

/// The socket of the default journal, or of a namespace, under `prefix`.
pub(crate) fn socket_path(prefix: impl AsRef<OsStr>, namespace: Option<&OsStr>) -> PathBuf {
    let mut path = prefix.as_ref().to_os_string();
    path.push("/run/systemd/journal");
    if let Some(namespace) = namespace {
        path.push(".");
        path.push(namespace);
    }
    path.push("/socket");
    path.into()
}

/// `socket_of_netdata` is `NETDATA_SYSTEMD_JOURNAL_PATH`: the journal that Netdata logs to.
pub(crate) fn parse(
    arguments: impl Iterator<Item = OsString>,
    socket_of_netdata: Option<OsString>,
) -> Result<Command, String> {
    let (mut verbose, mut netdata, mut keep_trying) = (false, false, false);
    let mut newline = b"\\n".to_vec();
    let (mut namespace, mut socket, mut url) = (None, None, None);
    let (mut key, mut cert, mut trust) = (None, None, None);

    for argument in arguments {
        match argument.as_encoded_bytes() {
            b"--help" | b"-h" => return Ok(Command::Help),
            b"--verbose" | b"-v" => verbose = true,
            b"--log-as-netdata" | b"-N" => netdata = true,
            b"--keep-trying" => keep_trying = true,
            _ => {
                if let Some(v) = value_of(&argument, "--namespace=") {
                    namespace = Some(v).filter(|v| !v.is_empty());
                } else if let Some(v) = value_of(&argument, "--socket=") {
                    socket = Some(v).filter(|v| !v.is_empty());
                } else if let Some(v) = value_of(&argument, "--newline=") {
                    newline = v.as_encoded_bytes().to_vec();
                } else if let Some(v) = value_of(&argument, "--url=") {
                    url = Some(v);
                } else if let Some(v) = value_of(&argument, "--key=") {
                    key = Some(v);
                } else if let Some(v) = value_of(&argument, "--cert=") {
                    cert = Some(v);
                } else if let Some(v) = value_of(&argument, "--trust=") {
                    trust = Some(v);
                } else {
                    return Err(format!(
                        "Unknown parameter '{}'",
                        argument.to_string_lossy()
                    ));
                }
            }
        }
    }

    let conflict = match (netdata, &url) {
        (true, Some(_)) => Some(("as Netdata", "--url or --log-as-netdata")),
        (true, None) if namespace.is_some() => {
            Some(("as Netdata", "--log-as-netdata or --namespace"))
        }
        (false, Some(_)) if socket.is_some() => {
            Some(("to a URL and a socket", "--url or --socket"))
        }
        _ => None,
    };
    if let Some((what, choice)) = conflict {
        return Err(format!(
            "Cannot log {what} like this. Please give {choice}, not both."
        ));
    }

    let target = if netdata {
        Target::Netdata
    } else if let Some(url) = url {
        let url = url
            .into_string()
            .ok()
            .filter(|u| !u.is_empty())
            .ok_or("No URL is given.")?;
        Target::Remote(Remote {
            url,
            key: credential(key, DEFAULT_KEY),
            cert: credential(cert, DEFAULT_CERT),
            trust: match trust {
                Some(t) if t == "all" => Trust::All,
                Some(t) => Trust::File(system::file_path(&t)),
                None => Trust::File(system::file_path(OsStr::new(DEFAULT_TRUST))),
            },
            namespace,
            keep_trying,
        })
    } else {
        // what the command line says wins over the environment
        let path = match (socket, namespace) {
            (Some(socket), _) => socket.into(),
            (None, Some(namespace)) => socket_path("", Some(&namespace)),
            (None, None) => socket_of_netdata
                .filter(|s| !s.is_empty())
                .map_or_else(|| socket_path("", None), PathBuf::from),
        };
        Target::Journal(path)
    };

    Ok(Command::Run(Options {
        target,
        newline,
        verbose,
    }))
}

const VERSION: &str = match option_env!("NETDATA_BUILD_VERSION") {
    Some(version) => version,
    None => concat!("v", env!("CARGO_PKG_VERSION")),
};

pub(crate) fn help() -> String {
    format!(
        "
Netdata systemd-cat-native {VERSION}

This program reads from its standard input, lines in the format:

KEY1=VALUE1\\n
KEY2=VALUE2\\n
KEYN=VALUEN\\n
\\n

and sends them to systemd-journal.

   - Binary journal fields are not accepted at its input
   - Binary journal fields can be generated after newline processing
   - Messages have to be separated by an empty line
   - Keys starting with underscore are not accepted (by journald)
   - Other rules imposed by systemd-journald are imposed (by journald)

Usage:

   systemd-cat-native
          [--verbose|-v]
          [--newline=STRING]
          [--log-as-netdata|-N]
          [--namespace=NAMESPACE] [--socket=PATH]
          [--url=URL [--key=FILENAME] [--cert=FILENAME] [--trust=FILENAME|all] [--keep-trying]]

The program has the following modes of logging:

  * Log to a local systemd-journald (the default)

      --socket=PATH
        The path of a systemd-journald UNIX socket. Without it, the one of the
        namespace, else $NETDATA_SYSTEMD_JOURNAL_PATH, else the default one.

      --namespace=NAMESPACE
        The name of a configured and running systemd-journald namespace.

    If the socket cannot be opened, the program exits with an error before
    reading its input. On systems without systemd-journald, use --url.

  * Log as Netdata, enabled with --log-as-netdata or -N

    The environment variables set by Netdata choose the log destination. Only
    log fields defined by Netdata are accepted. Without these variables the
    entries go to stderr in logfmt format.

  * Log to a systemd-journal-remote, enabled with --url=URL

      --url=URL
        The address of systemd-journal-remote, like URL= in
        /etc/systemd/journal-upload.conf, for example https://192.0.2.1:19532
        Both http and https URLs are accepted. The data is not compressed.

      --key=FILENAME
        The private key of this client, for https.
        The default is: {DEFAULT_KEY}

      --cert=FILENAME
        The certificate of this client, for https.
        The default is: {DEFAULT_CERT}

        The default key and certificate are used only when they can be read.

      --trust=FILENAME | all
        The certificate of the CA that signed the certificate of the server.
        The default is: {DEFAULT_TRUST}
        The keyword 'all' trusts any server.

      --namespace=NAMESPACE
        The namespace of the entries sent.

      --keep-trying
        Keep reading input after a failed send, instead of exiting. The entries
        of the failed send are lost, and the exit status is 1.

NEWLINES PROCESSING

To put newlines into values of this line based format, every occurrence of the
string given with --newline=STRING (by default the two characters \\n) in a value
is replaced with a newline, and the field is sent in the binary form of the
Journal Export Format.
{windows}
",
        windows = system::HELP_NOTE
    )
}

#[cfg(test)]
mod tests;
