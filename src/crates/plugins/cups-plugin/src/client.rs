// SPDX-License-Identifier: GPL-3.0-or-later

//! Asks a CUPS server for its printers and its jobs.

use std::io;
use std::time::{Duration, Instant};

use crate::auth;
use crate::connection::{self, Connection};
use crate::http;
use crate::ipp::{self, Operation, Request, delimiter, tag};
use crate::model::{Job, Printer};
use crate::server::{Address, Server, System};

/// How long one request and all that it takes may last.
const TIMEOUT: Duration = Duration::from_secs(30);
/// IPP status codes from here on are redirections and errors.
const STATUS_FAILED: u16 = 0x0300;
/// What `cupsd` answers to `CUPS-Get-Printers` when it has none.
const STATUS_NOT_FOUND: u16 = 0x0406;
/// `job-state` of a job that does not say.
const PENDING: i32 = 3;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot talk to the server: {0}")]
    Io(#[from] io::Error),
    #[error("the server answered HTTP status {0}")]
    Http(u16),
    #[error("the server answered IPP status {0:#06x}")]
    Ipp(u16),
    #[error(transparent)]
    Parse(#[from] ipp::ParseError),
}

pub struct Client<S: System> {
    server: Server,
    system: S,
    connection: Option<Connection>,
    /// The `Authorization` header that the server accepted.
    authorization: Option<String>,
    /// The server asked for TLS.
    secure: bool,
    request_id: u32,
    timeout: Duration,
}

impl<S: System> Client<S> {
    pub fn new(server: Server, system: S) -> Self {
        Self {
            server,
            system,
            connection: None,
            authorization: None,
            secure: false,
            request_id: 0,
            timeout: TIMEOUT,
        }
    }

    /// Whether the server accepts connections at all.
    pub fn server_is_up(&self) -> bool {
        connection::reachable(&self.server.address, Instant::now() + self.timeout)
    }

    /// The configured queues of the server.
    pub fn printers(&mut self) -> Result<Vec<Printer>, Error> {
        let mut request = self.request(Operation::CupsGetPrinters);
        request.attribute(
            tag::KEYWORD,
            "requested-attributes",
            &[
                "printer-name",
                "printer-uri-supported",
                "printer-is-accepting-jobs",
                "printer-is-shared",
                "printer-state",
            ],
        );
        request.attribute(tag::NAME, "requesting-user-name", &[&self.server.user]);
        let response = self.exchange(&request.finish())?;
        match response.status {
            STATUS_NOT_FOUND => Ok(Vec::new()),
            status if status >= STATUS_FAILED => Err(Error::Ipp(status)),
            _ => Ok(printers(&response)),
        }
    }

    /// The jobs that are not finished, of all users.
    pub fn jobs(&mut self) -> Result<Vec<Job>, Error> {
        let mut request = self.request(Operation::GetJobs);
        request.attribute(tag::URI, "printer-uri", &["ipp://localhost/"]);
        request.attribute(tag::NAME, "requesting-user-name", &[&self.server.user]);
        request.attribute(
            tag::KEYWORD,
            "requested-attributes",
            &["job-id", "job-k-octets", "job-printer-uri", "job-state"],
        );
        let response = self.exchange(&request.finish())?;
        match response.status {
            status if status >= STATUS_FAILED => Err(Error::Ipp(status)),
            _ => Ok(jobs(&response)),
        }
    }

    fn request(&mut self, operation: Operation) -> Request {
        self.request_id = self.request_id.wrapping_add(1);
        Request::new(self.server.version, operation, self.request_id)
    }

    /// One request and its answer, after whatever the server wants first.
    fn exchange(&mut self, message: &[u8]) -> Result<ipp::Response, Error> {
        let mut authorized = false;
        let mut upgraded = false;
        let deadline = Instant::now() + self.timeout;
        loop {
            let answer = self.post(message, deadline)?;
            match answer.status {
                200 => return Ok(ipp::Response::parse(&answer.body)?),
                401 if !authorized => {
                    authorized = true;
                    self.authorization = self.authorize(&answer);
                    if self.authorization.is_none() {
                        return Err(Error::Http(401));
                    }
                }
                // also with `Encryption Never`, as libcups does
                426 if !upgraded => {
                    upgraded = true;
                    self.secure = true;
                }
                status => return Err(Error::Http(status)),
            }
            self.connection = None;
        }
    }

    fn authorize(&self, answer: &http::Response) -> Option<String> {
        // nothing that proves who we are goes over the network, also not on loopback
        if !matches!(self.server.address, Address::Socket(_)) {
            return None;
        }
        let user_is_us =
            self.system.login_name(Some(&self.server.user)).as_deref() == Some(&self.server.user);
        auth::answer(
            answer.headers("www-authenticate"),
            user_is_us,
            &self.server.user,
            &self.server.state_dir,
            |path| self.system.read(path),
        )
    }

    /// Sends one `POST`. A kept connection that the server has closed meanwhile is replaced.
    fn post(&mut self, message: &[u8], deadline: Instant) -> io::Result<http::Response> {
        if let Some(mut kept) = self.connection.take() {
            kept.get_mut().set_deadline(deadline);
            if let Ok(done) = self.post_on(kept, message) {
                return Ok(done);
            }
        }
        let fresh = connection::open(&self.server, self.secure, deadline)?;
        self.post_on(fresh, message)
    }

    fn post_on(
        &mut self,
        mut connection: Connection,
        message: &[u8],
    ) -> io::Result<http::Response> {
        let host = connection::host_header(&self.server.address);
        let length = message.len().to_string();
        let mut headers = vec![
            ("Host", host.as_str()),
            ("User-Agent", "netdata-cups.plugin"),
            ("Content-Type", "application/ipp"),
            ("Content-Length", length.as_str()),
        ];
        if let Some(authorization) = &self.authorization {
            headers.push(("Authorization", authorization));
        }
        let sent = http::send(connection.get_mut(), "POST /", &headers, message);
        // a server that refuses may answer and close before the whole request is written
        let answer = http::receive(&mut connection).map_err(|e| sent.err().unwrap_or(e))?;
        if !answer.closes() {
            self.connection = Some(connection);
        }
        Ok(answer)
    }
}

/// Queues with a name and an address. Others are not usable destinations.
pub fn printers(response: &ipp::Response) -> Vec<Printer> {
    response
        .groups_of(delimiter::PRINTER)
        .filter_map(|group| {
            group
                .text("printer-uri-supported", tag::URI)
                .filter(|uri| !uri.is_empty())?;
            Some(Printer {
                name: group.name("printer-name").filter(|name| !name.is_empty())?,
                accepting_jobs: group.boolean("printer-is-accepting-jobs").unwrap_or(false),
                shared: group.boolean("printer-is-shared").unwrap_or(false),
                state: group.integer("printer-state", tag::ENUM),
            })
        })
        .collect()
}

/// Jobs with an id and a destination.
pub fn jobs(response: &ipp::Response) -> Vec<Job> {
    response
        .groups_of(delimiter::JOB)
        .filter_map(|group| {
            group
                .integer("job-id", tag::INTEGER)
                .filter(|&id| id != 0)?;
            let uri = group.text("job-printer-uri", tag::URI)?;
            let (_, last) = uri.rsplit_once('/')?;
            let destination = percent_decode(last);
            if destination.is_empty() {
                return None;
            }
            Some(Job {
                destination,
                state: group.integer("job-state", tag::ENUM).unwrap_or(PENDING),
                kilobytes: group.integer("job-k-octets", tag::INTEGER).unwrap_or(0),
            })
        })
        .collect()
}

/// `printer-name` is plain text but the address of a job escapes it; both must give one name.
fn percent_decode(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&first, after)) = rest.split_first() {
        let escaped = (first == b'%')
            .then(|| after.split_at_checked(2))
            .flatten()
            .and_then(|(hex, left)| {
                let hex = std::str::from_utf8(hex).ok()?;
                Some((u8::from_str_radix(hex, 16).ok()?, left))
            });
        let (byte, left) = escaped.unwrap_or((first, after));
        bytes.push(byte);
        rest = left;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
