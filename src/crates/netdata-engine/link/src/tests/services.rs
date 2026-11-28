//! Services and who may call them, tests 54 to 57: engines in one process
//! over loopback TCP, as in the relay tests, whose services are added for
//! `Above`, `Below` or `Any`. A handler that runs moves the lab service's
//! counter of delayed echoes, so every refusal is checked against a call in
//! the same test that is served and moves it.

use std::convert::Infallible;
use std::task::{Context, Poll};
use std::time::Duration;

use tonic::codegen::{Service, http};

use super::relay::{
    A_GUID, AS_CHILD, AS_PARENT, B_GUID, C_GUID, D_GUID, Engine, chain, chain_to, echo_with, seen,
};
use super::*;
use crate::lab::LabService;
use crate::lab::pb;

const LAB_ECHO: &str = "/netdata.engine.lab.v1.Lab/Echo";
const MISSING_METHOD: &str = "/netdata.engine.lab.v1.Lab/Missing";
const MISSING_SERVICE: &str = "/netdata.engine.absent.v1.Absent/Echo";
const RENAMED: &str = "netdata.engine.lab.v1.Renamed";
const RENAMED_ECHO: &str = "/netdata.engine.lab.v1.Renamed/Echo";

pub(super) const NOT_A_CHILD: &str = "this service serves only this engine's parent";
pub(super) const NOT_THE_PARENT: &str = "this service serves only this engine's children";

/// The lab service, for `callers` only.
pub(super) fn lab_for(callers: Callers) -> impl FnOnce(&LabService) -> Services {
    move |lab| Services::new().add(callers, lab.server())
}

/// A delayed echo to `path`, which the generated client cannot name: a
/// method or a service that is missing, or the renamed lab service.
async fn echo_at(channel: LinkChannel, path: &'static str) -> Result<pb::EchoReply, CallError> {
    let mut grpc = tonic::client::Grpc::new(channel);
    grpc.ready().await.unwrap();

    let request = tonic::Request::new(pb::EchoRequest {
        payload: b"x".to_vec().into(),
        delay_ms: 1,
    });
    let path = http::uri::PathAndQuery::from_static(path);
    let codec = tonic_prost::ProstCodec::default();

    match grpc.unary(request, path, codec).await {
        Ok(reply) => Ok(reply.into_inner()),
        Err(status) => Err(CallError::from(status)),
    }
}

fn assert_refused(err: &CallError, message: &str) {
    assert!(
        matches!(err, CallError::Refused(m) if m == message),
        "expected a refusal ({message}), got {err:?}"
    );
}

// Test 54. C offers the lab service to `Above` only. Its child D is refused,
// C's handler does not run, and the link stays up. Its parent B is served,
// which moves the counter, and so is a call from A that B passes on.
#[tokio::test]
async fn a_service_for_above_serves_the_parent_and_refuses_a_child() {
    let c = Engine::serving(C_GUID, lab_for(Callers::Above)).await;
    let (a, b, c) = chain_to(c).await;
    let mut d = Engine::new(D_GUID).await;
    d.dial(&c).await;
    let links = c.manager.links();

    let mut handler = c.lab.delayed_echoes();
    handler.mark_unchanged();
    let err = echo_with(&mut d.client(C_GUID).await, &[])
        .await
        .unwrap_err();
    assert_refused(&err, NOT_A_CHILD);
    assert!(
        !handler.has_changed().unwrap(),
        "the handler ran for a child"
    );

    let reply = echo_with(&mut b.client(C_GUID).await, &[]).await.unwrap();
    let caller = reply.caller.unwrap();
    assert_eq!(seen(&caller), (B_GUID, AS_PARENT, B_GUID, false));
    assert!(
        handler.has_changed().unwrap(),
        "the counter does not see a handler that ran"
    );

    handler.mark_unchanged();
    let reply = echo_with(&mut a.client(C_GUID).await, &[]).await.unwrap();
    let caller = reply.caller.unwrap();
    assert_eq!(seen(&caller), (B_GUID, AS_PARENT, A_GUID, true));
    assert!(
        handler.has_changed().unwrap(),
        "the passed call did not run"
    );

    assert_eq!(c.manager.links(), links);
    for engine in [a, b, c, d] {
        engine.stop().await;
    }
}

// Test 55. B offers the lab service to `Below` only. Its parent A is refused,
// B's handler does not run, and the link stays up. Its child C is served,
// which moves the counter.
#[tokio::test]
async fn a_service_for_below_serves_a_child_and_refuses_the_parent() {
    let a = Engine::new(A_GUID).await;
    let mut b = Engine::serving(B_GUID, lab_for(Callers::Below)).await;
    let mut c = Engine::new(C_GUID).await;
    b.dial(&a).await;
    c.dial(&b).await;
    let links = b.manager.links();

    let mut handler = b.lab.delayed_echoes();
    handler.mark_unchanged();
    let err = echo_with(&mut a.client(B_GUID).await, &[])
        .await
        .unwrap_err();
    assert_refused(&err, NOT_THE_PARENT);
    assert!(
        !handler.has_changed().unwrap(),
        "the handler ran for the parent"
    );

    let reply = echo_with(&mut c.client(B_GUID).await, &[]).await.unwrap();
    let caller = reply.caller.unwrap();
    assert_eq!(seen(&caller), (C_GUID, AS_CHILD, C_GUID, false));
    assert!(
        handler.has_changed().unwrap(),
        "the counter does not see a handler that ran"
    );

    assert_eq!(b.manager.links(), links);
    for engine in [a, b, c] {
        engine.stop().await;
    }
}

// Test 56. A call to a service C does not have, and to a method its lab
// service does not have, is `Unimplemented`: from its neighbour B, and from A
// through B, which passes C's answer on unchanged. The same way of calling
// reaches a method C has; the links stay as they were and the next calls on
// them are served.
#[tokio::test]
async fn a_missing_service_or_method_is_unimplemented() {
    let (a, b, c) = chain().await;
    let links = (a.manager.links(), b.manager.links(), c.manager.links());

    for from in [&b, &a] {
        let channel = from.manager.channel(C_GUID, Duration::from_secs(1)).await;
        let channel = channel.unwrap();

        for path in [MISSING_SERVICE, MISSING_METHOD] {
            let err = echo_at(channel.clone(), path).await.unwrap_err();
            assert!(
                matches!(err, CallError::Unimplemented),
                "{path} from {}: {err:?}",
                from.guid
            );
        }

        let reply = echo_at(channel, LAB_ECHO).await.unwrap();
        assert_eq!(&reply.payload[..], b"x");
    }

    let now = (a.manager.links(), b.manager.links(), c.manager.links());
    assert_eq!(now, links);
    let reply = echo_with(&mut a.client(C_GUID).await, &[]).await.unwrap();
    assert!(reply.caller.unwrap().passed);
    for engine in [a, b, c] {
        engine.stop().await;
    }
}

/// The lab service under another name, so that one link carries two
/// services: a call to a method of [`RENAMED`] runs the lab's handler of that
/// method.
#[derive(Clone)]
struct Renamed {
    lab: pb::lab_server::LabServer<LabService>,
}

impl tonic::server::NamedService for Renamed {
    const NAME: &'static str = RENAMED;
}

impl Service<http::Request<tonic::body::Body>> for Renamed {
    type Response = http::Response<tonic::body::Body>;
    type Error = Infallible;
    type Future = tonic::codegen::BoxFuture<Self::Response, Infallible>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Service::<http::Request<tonic::body::Body>>::poll_ready(&mut self.lab, cx)
    }

    fn call(&mut self, mut request: http::Request<tonic::body::Body>) -> Self::Future {
        let lab = <pb::lab_server::LabServer<LabService> as tonic::server::NamedService>::NAME;
        let method = request.uri().path().rsplit('/').next().unwrap_or_default();
        let uri = format!("/{lab}/{method}");

        *request.uri_mut() = uri.parse().unwrap();
        self.lab.call(request)
    }
}

// Test 57. B offers the lab service to `Above` and the renamed lab service,
// with handlers of its own, to `Below`, on the same links. The parent A is
// refused by the renamed service and the child C by the lab service, and
// neither refusal runs a handler of either. Then each serves its own caller
// and moves only its own counter.
#[tokio::test]
async fn two_services_on_one_link_keep_their_own_callers() {
    let renamed = LabService::new();
    let a = Engine::new(A_GUID).await;
    let mut b = Engine::serving(B_GUID, |lab| {
        let below = Renamed {
            lab: renamed.server(),
        };
        Services::new()
            .add(Callers::Above, lab.server())
            .add(Callers::Below, below)
    })
    .await;
    let mut c = Engine::new(C_GUID).await;
    b.dial(&a).await;
    c.dial(&b).await;

    let from_a = a.manager.channel(B_GUID, Duration::from_secs(1)).await;
    let from_a = from_a.unwrap();
    let from_c = c.manager.channel(B_GUID, Duration::from_secs(1)).await;
    let from_c = from_c.unwrap();

    let mut lab_runs = b.lab.delayed_echoes();
    let mut renamed_runs = renamed.delayed_echoes();
    lab_runs.mark_unchanged();
    renamed_runs.mark_unchanged();

    let err = echo_at(from_a.clone(), RENAMED_ECHO).await.unwrap_err();
    assert_refused(&err, NOT_THE_PARENT);
    let err = echo_at(from_c.clone(), LAB_ECHO).await.unwrap_err();
    assert_refused(&err, NOT_A_CHILD);
    assert!(!lab_runs.has_changed().unwrap(), "the lab handler ran");
    assert!(
        !renamed_runs.has_changed().unwrap(),
        "the renamed handler ran"
    );

    let reply = echo_at(from_a, LAB_ECHO).await.unwrap();
    let caller = reply.caller.unwrap();
    assert_eq!(seen(&caller), (A_GUID, AS_PARENT, A_GUID, false));
    assert!(
        lab_runs.has_changed().unwrap(),
        "the lab handler did not run"
    );
    assert!(
        !renamed_runs.has_changed().unwrap(),
        "the renamed handler ran"
    );

    lab_runs.mark_unchanged();
    let reply = echo_at(from_c, RENAMED_ECHO).await.unwrap();
    let caller = reply.caller.unwrap();
    assert_eq!(seen(&caller), (C_GUID, AS_CHILD, C_GUID, false));
    assert!(
        renamed_runs.has_changed().unwrap(),
        "the renamed handler did not run"
    );
    assert!(!lab_runs.has_changed().unwrap(), "the lab handler ran");

    for engine in [a, b, c] {
        engine.stop().await;
    }
}
