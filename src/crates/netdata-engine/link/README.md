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
for its log. A refusal made with `Refusal::busy` gives the dialler "busy" in its place. The crate never writes the API key to a log or to an error.

## What this crate gives now

- `dial` and `accept`: the setup exchange, then the lanes and the two gRPC sessions. They return a running `Link`.
- `Link::channel`: a gRPC channel, `LinkChannel`. The far engine serves the calls on this channel. You can use it
  with any generated gRPC client.
- `Link::closed`: waits until the link is closed and gives the reason. `Link::close` closes the link. When you drop
  the last `Link`, the link closes.
- `Caller`: each request that a link serves has the far node in its extensions: its machine GUID, its host name,
  and the direction of the link. A service uses it to decide whom it serves.
- `Manager`: the links of one engine. See "The manager" below.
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

## The manager

A `Manager` holds the links of one engine. Make one with `Manager::new`, from this node, the services that this
engine gives to the far engines, and a `ManagerConfig`.

- `accept` runs the setup on a connection that the agent gave, and keeps the link. Your `Admission` checks the key
  first. The manager then applies its own rules.
- `follow` gives the manager a target to dial: an address, the TLS settings, the API key, and, when you know it, the
  machine GUID of the node at that address. The manager keeps one link to the target. Call it one time. When the
  target changes, the manager closes the link to the old target and dials the new target at once. When the target is
  `None`, the manager closes that link and dials nothing.
- `channel` gives the channel of the link to a peer. It waits for a link for the time that you give. Then it gives
  `CallError::Unreachable`. The channel belongs to the link of that moment. When that link closes, its calls give
  `Unreachable`, and you must ask for a new channel.
- `links` gives the links that the manager holds now. `changes` tells you when a link comes or goes.
- `shutdown` closes all links and stops dialling. When you drop the last `Manager`, the same occurs. No task of the
  manager stays after that.

### One link for each peer

The manager keys the links by the machine GUID of the peer.

- When a peer dials and the manager already has a link that this peer dialled, the manager refuses the new link as
  busy. The manager also refuses as busy when a different setup from that peer is not complete yet. Only a node that
  passed the key check can get the busy answer.
- When two engines dial each other, both keep the link that the node with the smaller machine GUID dialled. Each
  engine closes the other link. A link that wins replaces the old link only when it is up.
- A node does not link to itself.

The manager does not test whether an old link is still alive. When the far side of a link goes silent, the keepalive
closes the link (in 20 seconds with the default values). The peer then dials again and the manager accepts it.

### Dialling

- The manager does not dial while it has a link to the expected node, in either direction. It waits until that link
  closes or the target changes.
- After a dial fails, the manager waits before it dials again. The first wait is 200 ms. Each wait after a failure
  is two times longer, up to 30 seconds. Each wait is up to 25% shorter, at random, so that many engines do not dial
  at the same time. A busy answer is a failure too.
- A link that closes before it was up for 10 seconds counts as a failure. After a link that was up for 10 seconds
  or more, the wait starts again at 200 ms and the manager dials at once.
- When the dial reaches a different node than expected, the manager keeps the link under the real machine GUID of
  that node.

### Names and limits

- The setup checks the names that the far side sends. A machine GUID must be a UUID in lower case with hyphens. A
  host name must be 255 bytes or less, without control characters. A hello with a bad name is refused as not
  admitted. An answer with a bad name is an invalid answer.
- At most 256 connections can be in setup at the same time on the accepting side. The manager closes a connection
  above this limit at once and reads nothing from it.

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
