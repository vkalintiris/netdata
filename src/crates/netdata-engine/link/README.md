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
- `Services` and `Callers`: the gRPC services that an engine gives to the far engines, and who can call each one.
  See "Services" below.
- `Link::channel`: a gRPC channel, `LinkChannel`. The far engine serves the calls on this channel. You can use it
  with any generated gRPC client.
- `Link::closed`: waits until the link is closed and gives the reason. `Link::close` closes the link. When you drop
  the last `Link`, the link closes.
- `Caller`: each request that a link serves has the caller in its extensions: the far node (its machine GUID, its
  host name, the direction of the link), the node where the call started, and if an engine passed the call on. The
  check of `Callers` uses it, and a service can use it for finer rules. See "Passing calls on" below.
- `Manager`: the links of one engine. See "The manager" below.
- `Manager::call`, `Manager::each` and `Repeat`: calls through the manager that the manager repeats when it is
  safe. See "Calls through the manager" below.
- `Router` and `NoRoutes`: the manager asks a `Router` for the next hop toward a node below this node, and for the
  list of the nodes below this node (`NodeBelow`). `NoRoutes` knows no node.
- `CallError`, `RequestId`, `Deadline` and `with_deadline`: see "Calls" below.
- `dial_setup` and `accept_setup`: only the setup exchange. They return an `Established` link: the far node, the
  agreed version, and the byte stream after the answer.
- `server_config` and `client_config`: TLS configurations. The client checks the certificate of the parent in the
  same way as streaming does.
- `LinkConfig`: the limits and timeouts of a link.
- With the feature `lab`: `lab::LabService`, a small gRPC service for tests and for the development probe. It
  echoes a message (after a delay, when asked), sends a stream, holds a stream open, and fails with a status that
  you choose. It counts its `Hold` handlers and its delayed `Echo` handlers that run, so a test can see a handler
  stop. It keeps the request id of each `Echo` and `Fail` handler that starts, so a test can count the runs of a
  call. An `Echo` reply tells how much time the handler had, by the deadline in its request. `Ask` calls `Echo`
  on another node through the manager in its request, from a task that the handler starts, and keeps the outcome
  of each call. `LabService::services` gives it for `Callers::Any`, because it is a lab.
- With the feature `lab`: `census::CensusService`, a census of the subtree in two versions. It is the model of a
  service that asks its children. See "A service that asks its children" below.

## Services

An engine gives its gRPC services to the far engines in a `Services` value. Make an empty one with
`Services::new()`. Add each service with `add`, and say who can call it:

```rust
let services = netdata_engine_link::Services::new()
    .add(netdata_engine_link::Callers::Above, MyServiceServer::new(handlers))
    .add(netdata_engine_link::Callers::Any, lab.server());
```

`add` takes a generated gRPC server, as `tonic::service::Routes::add_service` does. You cannot add a service
without `Callers`, and you cannot make `Services` from routes. Thus a service never serves a caller that you did not
name. Add each service one time: `add` panics when a service with the same gRPC name is already there. `dial`,
`accept`, `Manager::new` and the node crate take `Services`.

`Callers` has three values:

- `Above`: the parent of this engine. The call came on the link that this engine dialled. The parent can call for
  itself, or pass on a call from a node above it.
- `Below`: a child. The call came on a link that this engine accepted.
- `Any`: a parent or a child.

The link does the check before the handler runs. When the caller is not one that the service accepts, the link
answers `PERMISSION_DENIED` and the handler does not run. A request without a `Caller` gets the same answer. The
caller gets `CallError::Refused`, and the link stays up. For finer rules (for example, one origin only, or direct
calls only), the handler reads `Caller`.

### tonic's own limit on a message

A generated server and a generated client refuse a received message above 4 MiB. This is the default of tonic. The
link refuses a message that is larger than the part of the link (see "What the messages of a link hold" below), so
the limit of tonic is not necessary on a link. Remove it on each server and on each client that you use on a link:

```rust
let server = MyServiceServer::new(handlers).max_decoding_message_size(usize::MAX);
let client = MyServiceClient::new(channel).max_decoding_message_size(usize::MAX);
```

If you do not do this, a message above 4 MiB ends its call with `OUT_OF_RANGE`, and the caller gets
`CallError::Service`. The link cannot do this for you, because tonic keeps the limit in each generated server and
client. The lab and census services remove the limit.

## Calls

### When a call fails

Make a `CallError` from the `tonic::Status` of a failed call (`CallError::from(status)`). It has one of these
seven values:

- `LinkLost`: the link went away after the call was sent. You cannot know if the far side did the work. Send the
  call again only when it is safe to do it two times.
- `Unreachable`: the call did not get to the node. There was no link, the link was closed before the call, or an
  engine on the way could not pass the call on. You can send the call again.
- `Refused`: the far engine does not serve this caller, or does not pass its call on. The far side answered
  `PERMISSION_DENIED` or `UNAUTHENTICATED`; the value holds its message.
- `DeadlineExceeded`: the deadline of the call passed. It does not matter which side saw it first.
- `Cancelled`: the far side cancelled the call.
- `Unimplemented`: the far engine does not have the service or the method. The far side answered `UNIMPLEMENTED`,
  directly or through other engines. When a service answers `UNIMPLEMENTED` itself, you get the same value: the two
  cannot be told apart. A caller that knows two versions of a service can try the older version after this value.
- `Service`: the far service answered with a different error. The value holds its status.

When the far side resets one call, the link stays up. This is not `LinkLost`: the reset is the answer of the far
side, and the next call on the link can succeed. When the crate cannot tell a lost link from an answer of the far
side, it gives `LinkLost`, because that value is the careful one.

### Request ids

Each call has a request id, a UUID, in the metadata key `nd-request-id`. `LinkChannel` adds a new id when the call
has no id. You can set your own id, for example to send the same id again when you repeat a call. `Manager::call`
does this for you: each attempt of one call has the same id.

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
- `Manager::call` sets the `grpc-timeout` of each attempt to the time that is left. A call that has its own
  `grpc-timeout` keeps it.

### Calls through the manager

`Manager::call` makes one call to one node within a time. Give it the node, the time, a `Repeat`, and a closure.
The closure gets a `LinkChannel`, makes a generated client from it, and calls it:

```rust
let reply = manager
    .call(&node, Duration::from_secs(5), netdata_engine_link::Repeat::Safe, |channel| async move {
        MyServiceClient::new(channel).my_method(request.clone()).await
    })
    .await?;
```

The manager can run the closure more than one time. These are the rules:

1. One call has one deadline (now plus the time) and one request id. All attempts use them.
2. Each attempt gets a channel from the manager again. Thus the call follows a node that moved to a different
   parent. The attempt waits for a route for the time that is left, and gives `Unreachable` when no route comes.
3. The channel adds the request id and a `grpc-timeout` of the time that is left to each call. A call that has
   its own id or `grpc-timeout` keeps them. Your closure does not set them.
4. When the time ends during an attempt, the attempt stops and the call gives `DeadlineExceeded`.
5. The manager tries `Unreachable` again. It tries `LinkLost` again only with `Repeat::Safe`. It gives all other
   outcomes to you at once.
6. Before the next attempt, the manager waits 100 ms. Each wait is two times longer, up to 1 second. When the time
   ends before the next attempt can start, you get the outcome of the last attempt.
7. For a response stream, the attempts stop when the response starts. Use `with_deadline` on the stream.

`Repeat` has two values:

- `NotDelivered` (the default): the far side must not do the work two times. Use it when you do not know.
- `Safe`: the far side can do the work two times, or it knows a repeat by its request id.

Each outcome tells you this:

- `Ok`: an attempt got the answer. With `Safe`, an earlier attempt can also have done the work.
- `LinkLost`: with `NotDelivered`, the link went away after the call was sent, and the far side possibly did the
  work. With `Safe`, you get it only when the time ended before the next attempt.
- `Unreachable`: the last attempt did not get to the node. With `NotDelivered`, no attempt got to the node. With
  `Safe`, an earlier attempt can have got to the node before its link was lost.
- `DeadlineExceeded`: the time ended during an attempt. The far side possibly did the work, or a part of it.
- `Refused`, `Unimplemented`, `Cancelled`, `Service`: the far side answered. The manager did not try again.

When the manager is shut down, a new call gives `Unreachable` at once. A call that waits between two attempts
gives the outcome of its last attempt at once.

`Manager::each` makes the same call to each node of a list. The calls have one deadline, and each call has its own
request id and the rules above. The closure also gets the node. You get one outcome for each node, in the order of
the list, also for a node that is two times in the list. At most 128 calls run at the same time. A slow call
keeps one of these 128 places, and the calls after it start when a different place is free. Use `each` for one
call on each link, for example to ask the direct children of this node. Calls to many nodes behind one hop share
the 8 call slots of that link.

`Manager::below` gives each node below this node and its next hop, when the router knows it. A direct child is
its own next hop.

### What a handler gets

The serving side puts these in the extensions of each request that a service of this node serves:

- `Caller` and `RequestId` (see above).
- `Manager`: the manager of the link, when the link has a manager. Get it with
  `request.extensions().get::<netdata_engine_link::Manager>()`. A handler uses it to call other nodes. A link made
  with `dial` or `accept` has no manager.
- `Deadline`: the time at which the serving side ends the call, when the caller set a `grpc-timeout`. A handler
  that calls other nodes gives them less time than this.

`Manager::local` gives the node of the manager: its machine GUID and its host name. The services are made before
the node is known, so a handler gets them here.

The manager in a request does not keep the links up. This is also true for its clones. When the engine drops its
own last `Manager`, or calls `shutdown`, the links close. Then `channel`, `call` and `each` on the copy in a request
give `Unreachable` at once. The handler of a call stops when the link of the call closes. A task that the handler
started continues, but its copy of the manager cannot keep the links up.

### A service that asks its children

The census (`census::CensusService`, with the feature `lab`) is the model of a service that asks its children. It
counts the nodes of a subtree. The schemas are `proto/census_v1.proto` and `proto/census_v2.proto`. Version 2 adds
the host name of each node. An engine has version 1 only, or the two versions. `add_to` adds the census to a
`Services` for `Callers::Above` only.

The handler of `Count` does these steps:

1. It gets the `Manager` and the `Deadline` from its request. When the request has no manager, it answers
   `FAILED_PRECONDITION`. When the caller set no time, the handler has 30 seconds.
2. It writes its own entry first. `Manager::local` gives its machine GUID and its host name.
3. It finds its direct children in `Manager::below`: the nodes whose next hop is the node itself.
4. It calls each child with `Manager::each`, with `Repeat::Safe`, within four fifths of the time that it has. Thus
   a slow child costs only its own entry, and the handler still answers in time.
5. It adds the entries of each child that answered, in order. A child that did not answer gets an entry with its
   outcome. A node has one entry, the first one. There is one exception: an answer replaces an entry that says the
   node did not answer. While a node moves to a different parent, two engines can list it, and only one of them
   gets to it.
6. Last, each node of `Manager::below` that has no entry gets the entry "unreachable". These are the nodes behind a
   child that did not answer, and the nodes that a child did not tell about. Thus the entries are never fewer than
   the nodes that the engine knows.

A child that has no link uses all the time that the handler gives to its children, because `each` waits for a route
until that time ends. A service that must answer quickly reads `Manager::links` first, and calls only the children
that have a link.

The engine's own code gets the census of its subtree with `subtree`. The handlers use the same function.

**The nodes that already asked.** The request of the census has a list: the nodes whose engines already asked on
the way to this engine. The handler adds its own node to the list and sends the list to its children. It uses the
list for two things:

- It does not call a node that is in the list.
- It makes no entry for a node that it gets through a node in the list.

This example shows why. Nodes P1 and P2 are parents that stream to each other. Node C streams to P2. Thus the agent
of P1 gets P2, and it gets C through P2. The agent of P2 gets P1 and C.

1. The engine of P2 starts a census. The list is "P2". The engine calls the engines of P1 and C.
2. The engine of C answers for C.
3. The engine of P1 answers for P1. It does not call P2, because P2 is in the list. Without the list, P1 and P2
   would call each other with no end.
4. The engine of P1 makes no entry for C, because it gets C through P2, and P2 is in the list. P2 has C in its own
   table and makes the entry. Without this rule, P1 would report "C: unreachable", although P1 did not call C.

A service that asks its children must do the same: put the nodes that already asked in its own request. The link
does not do it for the service.

**Two versions.** An engine with the two versions calls version 2 on a child. When the child answers
`Unimplemented`, the engine calls version 1 on the same channel, in the same attempt. The entries of a version 1
answer have version 1 and no host name.

**Its limit.** One reply is one message. A message can be as large as the part of a link: 64 MiB by default (see
"What the messages of a link hold" below). One reply holds about 800 000 nodes with version 1. With version 2, one
reply holds about 650 000 nodes with host names of 20 bytes, and about 190 000 nodes with host names of 255 bytes.
Each engine that asks its children keeps their replies while it merges them, and the account does not count these
copies. A reply that grows with the number of nodes belongs in a stream of messages. The census is only a proof.

## The manager

A `Manager` holds the links of one engine. Make one with `Manager::new`, from this node, the `Services` that this
engine gives to the far engines, a `Router`, and a `ManagerConfig`.

- `accept` runs the setup on a connection that the agent gave, and keeps the link. Your `Admission` checks the key
  first. The manager then applies its own rules.
- `follow` gives the manager a target to dial: an address, the TLS settings, the API key, and, when you know it, the
  machine GUID of the node at that address. The manager keeps one link to the target. Call it one time. When the
  target changes, the manager closes the link to the old target and dials the new target at once. When the target is
  `None`, the manager closes that link and dials nothing.
- `channel` gives a channel to a node. It uses the first of these links that the manager has:
  1. the link that the node dialled. This engine is the parent of the node on that link.
  2. the link that the next hop dialled, when the router names a next hop. The next hop passes the calls on. A call
     to another node goes down only, so the manager never sends it on the link that this engine dialled.
  3. the link that this engine dialled, when the node is the far node of that link.

  It waits for one of them for the time that you give. Then it looks one more time, because a route can come without
  a change of links, and gives `CallError::Unreachable`. When the manager is shut down, it gives `Unreachable` at
  once. The channel belongs to the link of that moment. When that link closes, its calls give `Unreachable`, and you
  must ask for a new channel.
- `call`, `each` and `below`: see "Calls through the manager" above.
- `links` gives the links that the manager holds now. A node can be in the list two times, one time for each
  direction. `changes` tells you when a link comes or goes.
- `shutdown` closes all links and stops dialling. You can call it on any copy. When you drop the last `Manager` of
  the engine, the same occurs. The copies in requests do not count. No task of the manager stays after that.

### One link for each streaming relation

A link belongs to one streaming relation. Its direction is its role: the far node of the link that this engine
dialled is the parent of this engine; the far node of a link that this engine accepted is a child.

- The manager has at most one link that it dialled: the link to the current target.
- The manager has at most one accepted link for each machine GUID. When it has a link that a node dialled, it
  refuses a new link from that node as busy. It also refuses as busy when a different setup from that node is not
  complete yet. Only a node that passed the key check can get the busy answer.
- The two kinds of link do not affect each other. When two engines dial each other, each engine keeps two links, one
  for each direction. No rule closes one of them.
- A node does not link to itself.

The manager does not test whether an old link is still alive. When nothing arrives from the far side of a link for
20 seconds (the default values), the link closes. See "When a link counts as lost" below. The peer then dials again
and the manager accepts it.

### Dialling

- The manager dials the target also when it has a link that the expected node dialled. It waits only until the link
  that it dialled closes or the target changes.
- After a dial fails, the manager waits before it dials again. The first wait is 200 ms. Each wait after a failure
  is two times longer, up to 30 seconds. Each wait is up to 25% shorter, at random, so that many engines do not dial
  at the same time. A busy answer is a failure too.
- A link that closes before it was up for 10 seconds counts as a failure. After a link that was up for 10 seconds
  or more, the wait starts again at 200 ms and the manager dials at once.
- When the dial reaches a different node than expected, the manager keeps the link under the real machine GUID of
  that node.

### What the dial loop logs

A streak is the failed dials to the target since the last link to it, or since the target was set. A new target
starts a new streak.

- The first failed dial of a streak is a warning. The line has the address of the target, the reason and the full
  error text.
- A failed dial with a reason that is different from the reason before it is also a warning, with the same fields.
- A failed dial with the same reason as the dial before it is a debug line. Thus a parent that is down for an hour
  gives one warning, not one warning for each dial.
- The link that comes up after a streak is an info line. It has the number of failed dials and the time since the
  first of them. A link that comes up with no failed dial before it has only the usual "link adopted" line.
- A dialled link that the manager does not keep because it shuts down is a debug line. It is not a failed dial.
- No line at any level contains the API key.

The reason is one of these short texts. It is the same for each repeat of one cause:

| Reason | Cause |
|---|---|
| `cannot connect` | The TCP connection failed or did not complete in time, or the connection failed during the setup. |
| `TLS failed` | The TLS handshake failed, for example because the certificate is not trusted. |
| `no common version` | The far engine speaks no link version that this engine speaks. |
| `not admitted` | The far agent did not accept the API key, the machine GUID or the address of this node. |
| `busy` | The far engine already has a link with this node, or is at its limit. |
| `refused` | The far engine answered with a refusal that has no reason of its own in this table. |
| `closed before the answer` | The far side closed the connection without an answer. An agent does this when it refuses a link: no engine accepts links there, streaming from this address is not allowed, or too many connections wait for its engine. The access log of that agent has a `LINK REFUSED` line with the cause. |
| `setup not complete in time` | The setup did not complete in the setup time. |
| `invalid answer` | The answer of the far side is not a valid setup answer, or the link did not start after it. |

### Names and limits

- The setup checks the names that the far side sends. A machine GUID must be a UUID in lower case with hyphens. A
  host name must be 255 bytes or less, without control characters. A hello with a bad name is refused as not
  admitted. An answer with a bad name is an invalid answer.
- At most 256 connections can be in setup at the same time on the accepting side. The manager closes a connection
  above this limit at once and reads nothing from it.

## Passing calls on

A call names the node that must serve it. The metadata key `nd-target` holds the machine GUID of that node.
`LinkChannel` adds the key when the call does not have it: `Link::channel` uses the far node, and `Manager::channel`
uses the node that you ask for. Services and generated clients do not see these keys.

### The serving side

Before a service sees a call from the neighbour P, the link applies these rules:

1. The metadata key `nd-path` is optional. When it is there, it must be one value of 1 to 16 machine GUIDs in lower
   case, with commas between them. The last GUID must be P, and P must be the parent of this engine. If not, the
   engine refuses the call.
2. When the call has no `nd-target`, or `nd-target` is this node, a service on this node serves the call.
3. When `nd-target` is a different node, the engine passes the call on only when all of these are true:
   - P is the parent of this engine. If not, the engine refuses the call.
   - The router names a next hop toward the target.
   - The next hop is not P, and it is not in the path.
   - The path has 16 entries or less after this engine adds itself.
   - The manager has a link that the next hop dialled.

   If one of the last four is false, the answer is "unreachable".

The parent of an engine is the far node of a link that the engine dialled, and no other node. The engine dialled the
address that its agent streams to, and checked the certificate when the stream uses TLS. On a link that the engine
accepted, the far node only gave a machine GUID and the stream API key, as a streaming child does. Thus an accepted
link never gives the rights of a parent, whatever machine GUID the far node gives.

### How a call is passed on

The engine sends the HTTP/2 request on the link to the next hop as it came: the method, the path, the metadata and
the body frames. It adds its machine GUID to `nd-path`. The first engine that passes the call writes P first, and
then itself. The gRPC library adds its name to `user-agent` at each hop; no other metadata changes. The response
headers, frames and trailers come back as they arrive.

The engine does not decode or keep the messages. It does not charge its account, and it does not check the size of
a message. Frames move as the flow control of the two links lets them. For one passed call, an engine holds at most
the window of one call (256 KiB) and one frame in each direction.

The request id and `grpc-timeout` do not change. Each engine on the way ends the call when its deadline passes, as
it does for its own calls, and then it cancels the call to the next hop.

### The answers of an engine

- A call that the rules do not let through: `PERMISSION_DENIED`. The caller gets `CallError::Refused`.
- A call that the engine cannot pass on: `UNAVAILABLE` with the metadata `nd-relay: unreachable`. The call did not
  go past this engine. The caller gets `CallError::Unreachable`.
- The link to the next hop goes away while the call is on it: `UNAVAILABLE` with `nd-relay: link-lost`, in the
  trailers when the response has started. The caller gets `CallError::LinkLost`.
- When the next hop resets the call, the engine resets it with the same reason.

Engines above pass these answers on as they are. `CallError` reads `nd-relay` before the gRPC code. The link removes
`nd-relay` from the answers of the services of its own node, so a service cannot make its error look like
"unreachable".

### What a handler can believe

- `machine_guid`, `hostname` and `direction` are the neighbour. The link authenticated the neighbour.
- When `passed` is false, `origin` is the neighbour.
- When `passed` is true, `origin` is the first entry of the path. The engine accepts a path only from its parent,
  and each engine passes calls only down. Thus the origin is a node above this node. Trust it as much as you trust
  your parent, the node that this node sends its data to.

### Limits

- Calls go down only. A child cannot get to its sibling or to its grandparent through its parent. Neighbours can
  still call each other directly, in the two directions.
- Two parents that stream to each other keep two links, one for each direction. Each engine is the parent of the
  other on the link that the other dialled, so the pair passes calls on in the two directions.
- A node that has the stream API key can dial and give the machine GUID of a different node, also of the parent of
  this engine. It gets the rights of a child only: it cannot send a path, and it cannot get to other nodes. But it
  gets the calls that this engine makes to that machine GUID, because the manager uses the accepted link first, and
  it can give false answers. The key already lets a node do this by streaming: it can send false data for any
  machine GUID.
- A passed call uses one of the 8 call slots on each link that it goes through. To read from many nodes behind one
  hop, ask the engine of that hop to send the calls.
- A link made with `dial` or `accept`, without a manager, does not pass calls on.

## Lifetime

A link is one unit. When a lane or a gRPC session ends, for any reason, the whole link closes. Both sessions stop,
and `closed()` gives the reason. No task of the link stays after that. The gRPC channel does not connect again.
A new link must be dialled.

### When a link counts as lost

Node P is a parent, and node C is its child. The engine of P records the time when bytes last arrived from the
engine of C. All bytes count, not only the answer to a ping. When nothing arrives from C for 20 seconds, the engine
of P closes the link. `closed()` then gives the reason "nothing arrived from the far engine for 20 s", and the
manager writes this reason in its `link lost` log line. The engine of C does the same for the bytes from P.

An idle link carries no calls, so the pings keep it alive. Each HTTP/2 session sends a ping after 10 seconds in which
it read nothing, also when no call is active. The answer to the ping is bytes that arrive.

A slow link that is busy stays. For example, C reads a large stream from P on a network that loses packets, and
the data moves at 30 KiB per second. A ping from C can wait a long time for its answer, because the answer waits
behind the stream data that P sent before it. While C reads, C also sends P small frames that let P send more data,
so bytes arrive at both ends. The link stays while bytes arrive at each end at least every 20 seconds. The session
does not wait more than ten minutes for the answer to its ping. Only a far session that stopped answering pings, on
a link that still receives bytes, reaches this limit. A network problem does not cause that.

There is a lower limit for a stream in one direction. C sends the small frames about once for every 85 KiB that it
reads. When the stream moves at less than about 4 KiB per second, 20 seconds can pass with nothing for P, and the
link closes. Measured on a network that loses packets: a stream at 12 KiB per second keeps its link, and a stream
at 4 KiB per second loses it.

When the network is silent for some seconds, C can abandon calls at their deadlines. When the network comes back,
the requests and the cancellations of these calls arrive at P together. P keeps the link for up to 1024 such calls.

## Limits

`LinkConfig` sets every layer. The default values are:

- 8 calls at the same time in each direction. A ninth call waits until a call ends.
- 256 KiB of data in flight for each call, and 9 x 256 KiB for all calls in one direction. Thus calls that the
  receiver does not read cannot stop the other calls. One exception: a received message above 64 KiB can wait for
  room behind large messages that other calls hold (see "What the messages of a link hold" below).
- 256 MiB for the received messages above 64 KiB of all the links of an engine (`ManagerConfig::message_account`),
  and 64 MiB of them for one link (`message_part`). See "What the messages of a link hold" below.
- HTTP/2 frames of 256 KiB at most. The adaptive window of HTTP/2 is off.
- yamux: 4 streams at most, frames of 256 KiB at most. The receive window of a lane can grow to 9 x 256 KiB, so
  yamux does not limit the calls.
- Write buffers of 8 KiB on each lane and 16 KiB below yamux. See "Small write buffers" below.
- A ping from each HTTP/2 session after 10 seconds in which it read nothing (`keepalive_interval`).
- The link closes when nothing arrives from the far engine for 20 seconds: 10 seconds plus 10 seconds
  (`keepalive_timeout`). See "When a link counts as lost" above.
- Ten minutes for the answer to a ping (`session_ping_timeout`). The 20 seconds above close a silent link first.
- 1024 calls that the far engine cancels before the server of this engine takes them (`max_abandoned_calls`). One
  more ends the link.
- 10 seconds for the opening, TLS and the setup exchange.

### Small write buffers

Node P is a parent with a thousand children, and each child keeps a link to P. Each link allocates its three write
buffers whole when it comes up and keeps them while it is up, also when it is idle. With 8 KiB on each lane and
16 KiB below yamux, the thousand links allocate 32 MiB. With 1 MiB and 256 KiB, the earlier sizes, they allocated
2.25 GiB. An idle link costs about 76 KiB of resident memory in the engine of P. When a link closes, the allocator
keeps the memory that the link freed. Measured, after ten rounds in which a thousand children link to P and go, the
engine of P holds about 145 MiB with the small buffers and 580 MiB with the earlier sizes. Only a bulk stream gains
from large buffers. With TLS, a stream of 100 MiB in messages of 64 KiB measured about 1100 MiB/s with both
sizes. Without TLS, it measured about 1400 MiB/s with the small buffers and about 1800 MiB/s with the earlier
sizes.

### What the messages of a link hold

**Small messages are free.** A message of 64 KiB or less is never counted and never waits, in each direction. The
window of its call (256 KiB) already limits the memory that it can hold. The limit is a quarter of the window
(`LinkConfig::call_window`), so it changes when the window changes.

**Large received messages have an account.** An engine has one account for the large messages that its links
receive: 256 MiB (`ManagerConfig::message_account`). Each link can hold a part of the account: 64 MiB
(`LinkConfig::message_part`). The part cannot be larger than the account. `Manager::new` panics when it is. A link
that you make with `dial` or `accept`, without a manager, has an account of its own, as large as its part. You set
these values in code. There is no option for an operator.

- A received message above 64 KiB gets a charge when its 5-byte gRPC prefix arrives. The charge is the length in
  the prefix. tonic allocates the full message when it reads the prefix, so the link charges the message first.
- The charge stops when the service has taken the message: when it asks for the next data, or when the call ends.
- When the part of the link or the account has no room, the message waits. The link reads no more data of that
  call. The window of the call fills, and the far engine stops sending. Nothing more collects in this engine.
- Messages wait in the order in which they arrive. A message that waits for the part of its link does not stop the
  messages of the other links.
- A message waits as long as its call. The deadline of the call, a cancel, or the loss of the link ends the wait.
  Then the call holds no charge.
- A large message can wait behind large messages that slow or stalled calls hold, until those calls end.

**Sent messages are not counted.** A service makes each message that it sends, and the link does not stop it.
When the receiver does not read, the sending engine holds two whole messages of each stalled call: hyper takes one
message from the service and gives it to HTTP/2, which keeps it, and then hyper takes the next message and keeps
it. These are messages that the services of this engine made. A service that sends large messages to many peers
must limit that itself.

An example. Node P is the parent of node C, and C is the parent of node G. The engine of P asks the engine of G
for a reply of 16 MiB. The engine of C passes the call on.

1. The engine of G sends the reply. It counts nothing.
2. The engine of C counts nothing and checks nothing. It holds the window of the call on each of its two links:
   about 512 KiB for any size of message.
3. The engine of P reads the prefix of the reply and charges 16 MiB to the part of its link to C. The charge stops
   when the service of P has taken the reply.
4. When the service of P stops reading before the prefix, the engine of P holds only the window of the call:
   256 KiB. The engine of G keeps two messages of the call: 32 MiB.
5. When 100 children of P send replies of 16 MiB at the same time, the engine of P charges at most 64 MiB to the
   part of each link and at most 256 MiB to its account. The other replies wait. They continue when P has taken
   the earlier replies, or they end at the deadline of their calls. Small calls to the children, such as an echo
   of 1 KiB, do not wait.

When a message is larger than the part of its link, it can never get room. The call ends with `RESOURCE_EXHAUSTED`.
The caller gets `CallError::Service` with this status. The text gives the size of the message, the part, and if this
side refused to send the message or to receive it. For example: "refused to send a message of 70000000 bytes: the
messages of a link may hold at most 67108864 bytes". This is the only limit on the size of a message.

- The link checks each message where it sends and where it receives, on the calling side and on the serving side.
  The service does not matter.
- The check uses the length in the prefix. Thus the link refuses a message at its first bytes.
- In a response, the messages before the refused message arrive first. Then the call ends.
- The far side stops the call. The handler stops, also the handler of a stream.
- The link stays up. The other calls on the link continue.
- `Manager::call` does not repeat a refused call, also with `Repeat::Safe`.
- An engine that passes a call on does not check it. The engines at the two ends check it.
- Each engine uses its own account and parts. The setup exchange does not agree on them.

Some values do not change with the account:

- The window of a call is 256 KiB. A stalled receiver holds it, and an engine that passes a call on holds it on each
  of its two links. A link with 8 stalled calls holds about 2 MiB in the receiving engine, for any size of message.
- 8 calls at the same time in each direction. A ninth call waits.

The account counts the length of each message, not the memory that the engine uses for it. The memory is higher.
In a check on real agents, an engine held 63 received messages of 1 MiB and used 79 MiB for them: tonic reads each
message into a buffer that it grows. A call that waits held its window in 1.4 to 1.8 times 256 KiB: HTTP/2 keeps a
buffer whole while a part of it is in use.

The account does not count the copies that a service keeps: the object that it encodes from, and the messages that
it decoded and keeps. A service that merges the replies of many children holds those replies, and must limit them.

## Generated code

`src/generated/` holds the Rust code made from `proto/link.proto`, `proto/lab.proto`, `proto/census_v1.proto` and
`proto/census_v2.proto`. A normal build does not
need `protoc`. After you change a schema, run `cargo test -p netdata-engine-link --test proto_build` and commit the
new files.
