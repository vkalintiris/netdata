# netdata-engine-link

A link is one TCP connection between the engines of two neighbouring nodes. The child's engine opens the link to
the port of the parent's agent. The agent sees that the connection is a link and gives the connection to its own
engine. The agent does not read any bytes of the link.

## The wire, in order

1. **Opening.** The dialler sends eight bytes: `0x1E`, then the text `NDLINK1`. The acceptor reads these eight
   bytes and compares them. It reads nothing more at this step.
2. **TLS.** The dialler starts TLS 1.3 when the stream to that parent uses TLS. The acceptor looks at the next byte
   but does not read it. The value `0x16` means TLS. The acceptor refuses TLS when it has no certificate. It refuses
   plaintext when the port forces TLS.
3. **Setup exchange.** The dialler sends `LinkHello`. The acceptor sends `LinkAnswer`. Each message is a 4-byte
   big-endian length, then a protobuf message of 64 KiB or less. The schema is in `proto/link.proto`. Both sides
   allow 10 seconds from the opening to the answer.
4. **Lanes.** yamux runs over the stream. The acceptor is the yamux server. Each side opens one lane. When the
   far side opens a second lane, the link closes.
5. **Calls.** On the lane that an engine opened, the engine is the gRPC client. On the lane that the far side
   opened, the engine is the gRPC server.

The dialler sends its machine GUID, host name and stream API key in the hello. The acceptor asks the caller to
admit the node. When the node is not admitted, the dialler only gets "not admitted". The acceptor keeps the reason
for its log. The crate never writes the API key to a log or to an error.

## What this crate gives now

- `dial` and `accept`: the setup exchange, then the lanes and the two gRPC sessions. They return a running `Link`.
- `Link::channel`: a gRPC channel, `LinkChannel`. The far engine serves the calls on this channel. You can use it
  with any generated gRPC client.
- `Link::closed`: waits until the link is closed and gives the reason. `Link::close` closes the link. When you drop
  the last `Link`, the link closes.
- `Caller`: each request that a link serves has the far node in its extensions: its machine GUID, its host name,
  and the direction of the link. A service uses it to decide whom it serves.
- `CallError`, `RequestId` and `with_deadline`: see "Calls" below.
- `dial_setup` and `accept_setup`: only the setup exchange. They return an `Established` link: the far node, the
  agreed version, and the byte stream after the answer.
- `server_config` and `client_config`: TLS configurations. The client checks the certificate of the parent in the
  same way as streaming does.
- `LinkConfig`: the limits and timeouts of a link.
- With the feature `lab`: `lab::LabService`, a small gRPC service for tests and for the development probe. It
  echoes a message (after a delay, when asked), sends a stream, holds a stream open, and fails with a status that
  you choose. It counts its `Hold` handlers and its delayed `Echo` handlers that run, so a test can see a handler
  stop.

## Calls

### When a call fails

Make a `CallError` from the `tonic::Status` of a failed call (`CallError::from(status)`). It has one of these
values:

- `LinkLost`: the link went away after the call was sent. You cannot know if the far side did the work. Send the
  call again only when it is safe to do it two times.
- `Unreachable`: the link was closed before the call. The call was not sent.
- `Refused`: the far engine does not serve this caller. The far service answered `PERMISSION_DENIED` or
  `UNAUTHENTICATED`; the value holds its message.
- `DeadlineExceeded`: the deadline of the call passed. It does not matter which side saw it first.
- `Cancelled`: the far side cancelled the call.
- `Service`: the far service answered with a different error. The value holds its status.

When the far side resets one call, the link stays up. This is not `LinkLost`: the reset is the answer of the far
side, and the next call on the link can succeed. When the crate cannot tell a lost link from an answer of the far
side, it gives `LinkLost`, because that value is the careful one.

### Request ids

Each call has a request id, a UUID, in the metadata key `nd-request-id`. `LinkChannel` adds a new id when the call
has no id. You can set your own id, for example to send the same id again when you repeat a call.

The serving side gives the handler the id as a `RequestId` in the request extensions, next to `Caller`. When the id
from the far side is not a UUID, the serving side uses a new id in its place. The id is only for logs and for the
handler.

### Deadlines

Set a deadline on a call with `tonic::Request::set_timeout`. The call then has the `grpc-timeout` header.

- On the serving side, the link ends the call when its deadline passes, also in the middle of a response stream.
  The caller gets `DeadlineExceeded`. The link drops the handler's future or stream, so the handler stops. Note:
  when a caller stops reading a stream and the stream window is full, the serving side waits for the caller. It
  ends that stream when the caller reads again, cancels, or the link closes.
- On the calling side, tonic stops waiting for the first answer when the deadline passes. tonic does not stop a
  response stream. Use `with_deadline` on the stream: when the deadline passes, it gives `DeadlineExceeded` and
  drops the stream. This cancels the call.

## Lifetime

A link is one unit. When a lane or a gRPC session ends, for any reason, the whole link closes. Both sessions stop,
and `closed()` gives the reason. No task of the link stays after that. The gRPC channel does not connect again.
A new link must be dialled.

HTTP/2 keepalive pings find a peer that is silent. Both sessions send them, also when no call is active.

## Limits

`LinkConfig` sets every layer. The default values are:

- 8 calls at the same time in each direction. A ninth call waits until a call ends.
- 256 KiB of data in flight for each call, and 9 x 256 KiB for all calls in one direction. Thus calls that the
  receiver does not read cannot stop the other calls.
- HTTP/2 frames of 256 KiB at most. The adaptive window of HTTP/2 is off.
- yamux: 4 streams at most, frames of 256 KiB at most. The receive window of a lane can grow to 9 x 256 KiB, so
  yamux does not limit the calls.
- A keepalive ping every 10 seconds. When the answer does not come in 10 seconds, the link closes.
- 10 seconds for the opening, TLS and the setup exchange.

The link does not limit the size of a gRPC message. tonic sets this limit for each service, and the caller makes
the services. Services keep the default of tonic, 4 MiB for each message. A service sends larger results as a stream
of smaller messages.

## Generated code

`src/generated/` holds the Rust code made from `proto/link.proto` and `proto/lab.proto`. A normal build does not
need `protoc`. After you change a schema, run `cargo test -p netdata-engine-link --test proto_build` and commit the
new files.
