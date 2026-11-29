//! The serving side of a link: what wraps the services the caller gave, and
//! passes on the calls that name another node.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Weak};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use tonic::codegen::{Service, http};

use crate::account::Parts;
use crate::call::{
    GRPC_TIMEOUT_KEY, PATH_KEY, RELAY_KEY, RELAY_LINK_LOST, RELAY_UNREACHABLE, REQUEST_ID_KEY,
    RequestId, TARGET_KEY, never_sent, remote_reset,
};
use crate::limit::{Limited, Refusal, Way, trailers};
use crate::route::Hops;
use crate::{Caller, Deadline, Direction, LinkChannel, LocalNode, Manager, Services};

const DEADLINE_MESSAGE: &str = "the deadline of the call passed";

/// The most entries a path may have: the origin and every engine that passed
/// the call on. A call whose path is full is not passed again, which ends a
/// loop made by routes that disagree for a moment.
pub(crate) const MAX_PATH: usize = 16;

/// The services a link serves, with these additions for every call:
///
/// - the handler gets a [`RequestId`] in the request's extensions: the one
///   the caller sent when it is a UUID, otherwise a new one;
/// - the handler gets a [`Caller`] that says where the call started, and
///   each service's check of its callers reads it (see [`Services`]);
/// - the handler of a call served here gets the [`Manager`] of the link,
///   when the link has one, as a copy that does not own the links, and the
///   call's [`Deadline`] when it has a `grpc-timeout`;
/// - a call that names another node is passed on to the next hop, refused,
///   or answered as unreachable, before any service sees it (see `route`);
/// - a call whose `grpc-timeout` passes is ended with `DEADLINE_EXCEEDED`,
///   whether the handler (or the next hop) has answered yet or is in the
///   middle of a response stream. tonic only bounds the time to the response
///   headers, and answers that with `CANCELLED`, which a caller cannot tell
///   from a cancelled call;
/// - a local service's answer loses the key [`RELAY_KEY`], which only an
///   engine may set;
/// - the messages of a call served here are charged to the link's parts of
///   the engine's accounts and wait while there is no room; a message larger
///   than the part, in the request or in the response, ends the call with
///   `RESOURCE_EXHAUSTED`: the handler's future or stream is dropped at
///   once. A passed call's bodies go as they came, with no account and no
///   check: an engine on the way holds its windows, never a message.
#[derive(Clone)]
pub(crate) struct Serving {
    routes: tonic::service::Routes,
    // This node's machine GUID, in lower case.
    local: Arc<str>,
    // The manager of the link; none for a link made without one. Weak, so a
    // session that outlives its manager keeps nothing of it alive.
    hops: Option<Weak<dyn Hops>>,
    // The same manager for the handlers, as a copy that does not own it.
    manager: Option<Manager>,
    // The link's parts of the engine's accounts.
    parts: Parts,
}

/// What to do with one call.
enum Route {
    /// Serve it here; the caller the handler sees, when the call came over a
    /// link.
    Here(Option<Caller>),
    /// Pass it to the next hop, with the path extended by this node.
    Pass {
        channel: LinkChannel,
        path: http::HeaderValue,
    },
    /// The rules do not allow the call.
    Refuse(&'static str),
    /// The call is allowed but cannot be delivered.
    Unreachable(&'static str),
}

impl Serving {
    pub(crate) fn new(
        services: Services,
        local: &LocalNode,
        hops: Option<Weak<dyn Hops>>,
        manager: Option<Manager>,
        parts: Parts,
    ) -> Serving {
        Serving {
            routes: services.into_routes().prepare(),
            local: Arc::from(local.machine_guid.to_ascii_lowercase()),
            hops,
            manager,
            parts,
        }
    }

    /// The link's parts of the engine's accounts.
    pub(crate) fn parts(&self) -> &Parts {
        &self.parts
    }

    /// The rules for a call from `caller`, before any service:
    ///
    /// 1. a path is one to sixteen canonical machine GUIDs, the last one the
    ///    neighbour, and the neighbour is this engine's parent; anything else
    ///    is refused;
    /// 2. no target, or this node: served here;
    /// 3. another target: passed on when the neighbour is this engine's
    ///    parent (else refused), the router names a next hop, the next hop is
    ///    neither the neighbour nor in the path, the path has room, and a link
    ///    to the next hop is held (each of these failing: unreachable).
    ///
    /// The parent is the neighbour of a link this engine dialled, and no
    /// other: the machine GUID a dialler gives on an accepted link is only as
    /// strong as the stream API key, so it never gives a parent's rights.
    fn route(&self, headers: &http::HeaderMap, caller: Option<&Caller>) -> Route {
        let path = match read_path(headers) {
            Ok(path) => path,
            Err(reason) => return Route::Refuse(reason),
        };
        let from_parent = caller.is_some_and(|caller| caller.direction == Direction::Dialled);

        if let Some(path) = &path {
            let Some(caller) = caller else {
                return Route::Refuse("a path from an unknown neighbour");
            };
            if path.entries.last() != Some(&caller.machine_guid.as_str()) {
                return Route::Refuse("the last entry of the path is not the neighbour");
            }
            if !from_parent {
                return Route::Refuse("a path is accepted only from this engine's parent");
            }
        }

        let target = match read_target(headers) {
            Ok(target) => target,
            Err(reason) => return Route::Refuse(reason),
        };
        let target = match target {
            Some(target) if !target.eq_ignore_ascii_case(&self.local) => target,
            _ => {
                let caller = caller.map(|caller| {
                    let origin = match &path {
                        Some(path) => path.entries[0].to_owned(),
                        None => caller.machine_guid.clone(),
                    };
                    Caller {
                        origin,
                        passed: path.is_some(),
                        ..caller.clone()
                    }
                });
                return Route::Here(caller);
            }
        };

        let Some(caller) = caller else {
            return Route::Refuse("a call for another node from an unknown neighbour");
        };
        if !from_parent {
            return Route::Refuse(
                "the call names another node and did not come from this engine's parent",
            );
        }
        let Some(hops) = self.hops.as_ref().and_then(Weak::upgrade) else {
            return Route::Unreachable("this link passes no call on");
        };

        let Some(next) = hops.next_hop(&target.to_ascii_lowercase()) else {
            return Route::Unreachable("no route to the target");
        };
        if next == caller.machine_guid || next.as_str() == &*self.local {
            return Route::Unreachable("the next hop is the neighbour or this node");
        }

        // Without a path the neighbour counts as its first entry; this node
        // adds one more.
        let entries = match &path {
            Some(path) if path.entries.contains(&next.as_str()) => {
                return Route::Unreachable("the next hop is already in the path");
            }
            Some(path) => path.entries.len(),
            None => 1,
        };
        if entries + 1 > MAX_PATH {
            return Route::Unreachable("the path is full");
        }

        let Some(channel) = hops.channel(&next) else {
            return Route::Unreachable("no link to the next hop");
        };

        // The first engine to pass the call writes the neighbour as its origin.
        let extended = match &path {
            Some(path) => format!("{},{}", path.raw, self.local),
            None => format!("{},{}", caller.machine_guid, self.local),
        };
        let path = http::HeaderValue::from_str(&extended)
            .unwrap_or_else(|_| unreachable!("machine GUIDs and commas are a valid header value"));

        Route::Pass {
            channel: channel.passing(),
            path,
        }
    }
}

impl Service<http::Request<tonic::body::Body>> for Serving {
    type Response = http::Response<tonic::body::Body>;
    type Error = Infallible;
    type Future = tonic::codegen::BoxFuture<Self::Response, Infallible>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Service::<http::Request<tonic::body::Body>>::poll_ready(&mut self.routes, cx)
    }

    fn call(&mut self, mut request: http::Request<tonic::body::Body>) -> Self::Future {
        let id = request_id(request.headers_mut());
        request.extensions_mut().insert(id);

        // tonic's own timer starts after this call returns, so this deadline
        // is never later than tonic's, and fires first.
        let deadline = grpc_timeout(request.headers())
            .and_then(|timeout| tokio::time::Instant::now().checked_add(timeout));

        // The server session puts the link's caller in every request.
        let caller = request.extensions().get::<Caller>().cloned();
        let route = self.route(request.headers(), caller.as_ref());
        let peer = match &caller {
            Some(caller) => caller.machine_guid.as_str(),
            None => "",
        };

        // The request's refusal of a message ends the call, whatever the
        // handler does with the error its body gives.
        let refusal = Refusal::default();
        let parts = self.parts.clone();

        let (response, passed): (Self::Future, bool) = match route {
            Route::Here(caller) => {
                let extensions = request.extensions_mut();
                if let Some(caller) = caller {
                    extensions.insert(caller);
                }
                if let Some(manager) = &self.manager {
                    extensions.insert(manager.clone());
                }
                // The instant at which this side ends the call, below.
                if let Some(deadline) = deadline {
                    extensions.insert(Deadline(deadline));
                }
                let request = request.map(|body| {
                    let body = Limited::request(
                        body,
                        parts.received.clone(),
                        Way::Receive,
                        refusal.clone(),
                    );
                    tonic::body::Body::new(body)
                });
                (Box::pin(self.routes.call(request)), false)
            }
            Route::Pass { channel, path } => {
                tracing::trace!(request_id = %id, peer, "a call is passed on");
                request.headers_mut().insert(PATH_KEY, path);
                (Box::pin(forward(channel, request, id)), true)
            }
            Route::Refuse(reason) => {
                tracing::debug!(request_id = %id, peer, reason, "a call was refused");
                let status = tonic::Status::permission_denied(reason);
                return Box::pin(std::future::ready(Ok(status.into_http())));
            }
            Route::Unreachable(reason) => {
                let target = loggable_target(request.headers());
                tracing::debug!(request_id = %id, peer, target, reason, "a call was not passed on");
                let response = relay_answer(RELAY_UNREACHABLE, reason).into_http();
                return Box::pin(std::future::ready(Ok(response)));
            }
        };

        Box::pin(async move {
            let expired = async {
                match deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            };

            // Dropping the response future drops the handler, or the call to
            // the next hop.
            tokio::select! {
                biased;
                _ = refusal.made() => {
                    tracing::debug!(request_id = %id, "the request was refused before the answer");
                    Ok(refused_answer(&refusal))
                }
                response = response => {
                    let mut response = response?;
                    if !passed {
                        response.headers_mut().remove(RELAY_KEY);
                    }
                    Ok(response.map(|body| {
                        if passed {
                            return tonic::body::Body::new(ServedBody::new(body, deadline, id, true));
                        }
                        let body = Limited::response(body, parts.sent, Way::Send, refusal, None);
                        tonic::body::Body::new(ServedBody::new(body, deadline, id, false))
                    }))
                }
                _ = expired => {
                    tracing::debug!(request_id = %id, "the deadline passed before the answer");
                    Ok(tonic::Status::deadline_exceeded(DEADLINE_MESSAGE).into_http())
                }
            }
        })
    }
}

/// Sends a call to the next hop as it came and returns the answer as it
/// arrives. Nothing is decoded or held: frames move as the flow control of
/// both links allows.
async fn forward(
    mut channel: LinkChannel,
    request: http::Request<tonic::body::Body>,
    id: RequestId,
) -> Result<http::Response<tonic::body::Body>, Infallible> {
    // A link channel reports no error when it gets ready; its call does.
    let _ = std::future::poll_fn(|cx| {
        Service::<http::Request<tonic::body::Body>>::poll_ready(&mut channel, cx)
    })
    .await;

    let err = match channel.call(request).await {
        Ok(response) => return Ok(response),
        Err(err) => err,
    };

    if never_sent(&*err) {
        tracing::debug!(request_id = %id, "the link to the next hop closed before the call was sent");
        let status = relay_answer(RELAY_UNREACHABLE, "the link to the next hop is closed");
        return Ok(status.into_http());
    }
    // The next hop's reset of this one call is its answer: passed on by code.
    if remote_reset(&*err) {
        return Ok(tonic::Status::from_error(err).into_http());
    }

    tracing::debug!(request_id = %id, "the link to the next hop was lost under a call: {err}");
    let status = relay_answer(RELAY_LINK_LOST, "the link to the next hop was lost");
    Ok(status.into_http())
}

/// The answer to a call whose request was refused.
fn refused_answer(refusal: &Refusal) -> http::Response<tonic::body::Body> {
    match refusal.status() {
        Some(status) => status.into_http(),
        None => unreachable!("the refusal is made before it is signalled"),
    }
}

/// An engine's own answer about a call it did not deliver.
fn relay_answer(mark: &'static str, message: &'static str) -> tonic::Status {
    let mut status = tonic::Status::unavailable(message);
    status
        .metadata_mut()
        .insert(RELAY_KEY, tonic::metadata::MetadataValue::from_static(mark));
    status
}

/// A call's path, as the neighbour sent it.
struct Path<'a> {
    // The header value, for extending it.
    raw: &'a str,
    entries: Vec<&'a str>,
}

/// The path of a call: none, or one header value of one to [`MAX_PATH`]
/// canonical machine GUIDs separated by commas.
fn read_path(headers: &http::HeaderMap) -> Result<Option<Path<'_>>, &'static str> {
    let mut values = headers.get_all(PATH_KEY).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err("the call carries more than one path");
    }

    let raw = value.to_str().map_err(|_| "the path is not text")?;
    let mut entries = Vec::new();

    for entry in raw.split(',') {
        if entries.len() == MAX_PATH {
            return Err("the path has too many entries");
        }
        if !crate::setup::is_canonical_uuid(entry) {
            return Err("the path has an entry that is not a machine GUID");
        }
        entries.push(entry);
    }

    Ok(Some(Path { raw, entries }))
}

/// The target of a call: none, or one header value.
fn read_target(headers: &http::HeaderMap) -> Result<Option<&str>, &'static str> {
    let mut values = headers.get_all(TARGET_KEY).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err("the call names more than one target");
    }

    value
        .to_str()
        .map(Some)
        .map_err(|_| "the target is not text")
}

/// The target for a log line: only a machine GUID is written as it came.
fn loggable_target(headers: &http::HeaderMap) -> &str {
    let target = headers
        .get(TARGET_KEY)
        .and_then(|value| value.to_str().ok());

    match target {
        Some(target) if crate::setup::is_canonical_uuid(&target.to_ascii_lowercase()) => target,
        Some(_) => "(not a machine GUID)",
        None => "",
    }
}

/// The caller's request id when it is a UUID, otherwise a new one. The
/// header is rewritten to match, so a handler that reads the metadata sees
/// the same id as the extension.
fn request_id(headers: &mut http::HeaderMap) -> RequestId {
    let sent = headers
        .get(REQUEST_ID_KEY)
        .and_then(|value| value.to_str().ok())
        .and_then(RequestId::parse);

    let id = match sent {
        Some(id) => id,
        None => {
            let id = RequestId::new();
            tracing::trace!(request_id = %id, "a call came without a usable request id");
            id
        }
    };

    headers.insert(REQUEST_ID_KEY, id.header_value());
    id
}

/// The `grpc-timeout` of a request, as gRPC over HTTP/2 defines it: at most
/// eight digits and a unit. Anything else counts as no timeout, as in tonic.
pub(crate) fn grpc_timeout(headers: &http::HeaderMap) -> Option<Duration> {
    let value = headers.get(GRPC_TIMEOUT_KEY)?.to_str().ok()?;
    if value.is_empty() || value.len() > 9 {
        return None;
    }

    let (digits, unit) = value.split_at(value.len() - 1);
    let n: u64 = digits.parse().ok()?;

    let timeout = match unit {
        "H" => Duration::from_secs(n * 3600),
        "M" => Duration::from_secs(n * 60),
        "S" => Duration::from_secs(n),
        "m" => Duration::from_millis(n),
        "u" => Duration::from_micros(n),
        "n" => Duration::from_nanos(n),
        _ => return None,
    };

    Some(timeout)
}

/// The response body of every call a link serves:
///
/// - when the deadline passes, it ends with `DEADLINE_EXCEEDED` trailers and
///   drops the inner body, so the handler's stream stops, or the call to the
///   next hop is reset;
/// - for a local service, the trailers lose the key [`RELAY_KEY`];
/// - for a passed call, a lost link to the next hop ends it with trailers
///   marked [`RELAY_LINK_LOST`]; the next hop's reset of the call passes as
///   a reset with the same reason;
/// - for a local service, a refused message ends it with trailers that say
///   so (see [`Limited`]).
struct ServedBody<B> {
    // None once the body ended.
    inner: Option<B>,
    // None for a call without a deadline.
    sleep: Option<Pin<Box<tokio::time::Sleep>>>,
    id: RequestId,
    passed: bool,
}

impl<B> ServedBody<B> {
    fn new(
        inner: B,
        deadline: Option<tokio::time::Instant>,
        id: RequestId,
        passed: bool,
    ) -> ServedBody<B> {
        ServedBody {
            inner: Some(inner),
            sleep: deadline.map(|deadline| Box::pin(tokio::time::sleep_until(deadline))),
            id,
            passed,
        }
    }
}

impl<B> hyper::body::Body for ServedBody<B>
where
    B: hyper::body::Body<Data = tonic::codegen::Bytes, Error = tonic::Status> + Unpin,
{
    type Data = tonic::codegen::Bytes;
    type Error = tonic::Status;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Self::Data>, Self::Error>>> {
        let this = self.get_mut();
        let Some(inner) = this.inner.as_mut() else {
            return Poll::Ready(None);
        };

        // The deadline goes first, so a handler that always has a message
        // ready still ends on time.
        if let Some(sleep) = this.sleep.as_mut()
            && sleep.as_mut().poll(cx).is_ready()
        {
            this.inner = None;
            tracing::debug!(request_id = %this.id, "the deadline passed during the response");

            let status = tonic::Status::deadline_exceeded(DEADLINE_MESSAGE);
            return Poll::Ready(Some(Ok(trailers(&status))));
        }

        let frame = match ready!(Pin::new(inner).poll_frame(cx)) {
            None => {
                this.inner = None;
                return Poll::Ready(None);
            }
            Some(Ok(frame)) => frame,
            Some(Err(status)) if this.passed && !remote_reset(&status) => {
                this.inner = None;
                tracing::debug!(request_id = %this.id, "the link to the next hop was lost during the response: {status}");

                let lost = relay_answer(RELAY_LINK_LOST, "the link to the next hop was lost");
                return Poll::Ready(Some(Ok(trailers(&lost))));
            }
            Some(Err(status)) => return Poll::Ready(Some(Err(status))),
        };

        let mut frame = frame;
        if frame.is_trailers() {
            this.inner = None;
            if !this.passed
                && let Some(trailers) = frame.trailers_mut()
            {
                trailers.remove(RELAY_KEY);
            }
        }

        Poll::Ready(Some(Ok(frame)))
    }

    fn is_end_stream(&self) -> bool {
        self.inner
            .as_ref()
            .is_none_or(hyper::body::Body::is_end_stream)
    }
}
