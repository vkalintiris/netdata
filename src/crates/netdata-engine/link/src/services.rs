//! The services a link serves, each with the callers it accepts.

use std::convert::Infallible;
use std::task::{Context, Poll};

use tonic::codegen::{Service, http};

use crate::{Caller, Direction, RequestId};

/// Who may call a service, by the direction of the link the call came on.
/// The check runs before the handler; a caller it does not accept, and a
/// request without a [`Caller`], get `PERMISSION_DENIED`, which the caller
/// reads as [`crate::CallError::Refused`]. Finer rules (one origin, only
/// direct calls) stay in the handler, which still sees the [`Caller`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Callers {
    /// This engine's parent: the call came on the link this engine dialled,
    /// from the parent itself or passed on by it from further up.
    Above,
    /// A child: the call came on a link this engine accepted.
    Below,
    /// Any neighbour, in either direction.
    Any,
}

impl Callers {
    /// Why `caller` is refused, when it is.
    fn refusal(self, caller: Option<&Caller>) -> Option<&'static str> {
        let Some(caller) = caller else {
            return Some("the caller of this call is not known");
        };

        match (self, caller.direction) {
            (Callers::Above, Direction::Accepted) => {
                Some("this service serves only this engine's parent")
            }
            (Callers::Below, Direction::Dialled) => {
                Some("this service serves only this engine's children")
            }
            _ => None,
        }
    }
}

/// The gRPC services an engine offers the far engines of its links. A
/// service is added only together with the [`Callers`] it accepts; there is
/// no other way in, so a service never serves a caller it did not name.
#[derive(Debug, Clone, Default)]
pub struct Services {
    routes: tonic::service::Routes,
}

impl Services {
    /// No services: every call is answered `UNIMPLEMENTED`.
    pub fn new() -> Services {
        Services::default()
    }

    /// Adds `service`, a generated gRPC server, for `callers`.
    ///
    /// # Panics
    ///
    /// When a service with the same gRPC name was already added.
    pub fn add<S>(self, callers: Callers, service: S) -> Services
    where
        S: Service<
                http::Request<tonic::body::Body>,
                Response = http::Response<tonic::body::Body>,
                Error = Infallible,
            > + tonic::server::NamedService
            + Clone
            + Send
            + Sync
            + 'static,
        S::Future: Send + 'static,
    {
        let routes = self.routes.add_service(Guarded { callers, service });
        Services { routes }
    }

    pub(crate) fn into_routes(self) -> tonic::service::Routes {
        self.routes
    }
}

/// A service behind the check of its callers, under the service's own name.
#[derive(Clone)]
struct Guarded<S> {
    callers: Callers,
    service: S,
}

impl<S: tonic::server::NamedService> tonic::server::NamedService for Guarded<S> {
    const NAME: &'static str = S::NAME;
}

impl<S> Service<http::Request<tonic::body::Body>> for Guarded<S>
where
    S: Service<
            http::Request<tonic::body::Body>,
            Response = http::Response<tonic::body::Body>,
            Error = Infallible,
        > + tonic::server::NamedService,
{
    type Response = http::Response<tonic::body::Body>;
    type Error = Infallible;
    type Future = tokio_util::either::Either<
        S::Future,
        std::future::Ready<Result<Self::Response, Infallible>>,
    >;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        self.service.poll_ready(cx)
    }

    fn call(&mut self, request: http::Request<tonic::body::Body>) -> Self::Future {
        let caller = request.extensions().get::<Caller>();
        let Some(reason) = self.callers.refusal(caller) else {
            return tokio_util::either::Either::Left(self.service.call(request));
        };

        let request_id = match request.extensions().get::<RequestId>() {
            Some(id) => id.to_string(),
            None => String::new(),
        };
        let peer = match caller {
            Some(caller) => caller.machine_guid.as_str(),
            None => "",
        };
        tracing::debug!(
            request_id,
            peer,
            service = S::NAME,
            reason,
            "a call was refused by its service's callers"
        );

        let response = tonic::Status::permission_denied(reason).into_http();
        tokio_util::either::Either::Right(std::future::ready(Ok(response)))
    }
}
