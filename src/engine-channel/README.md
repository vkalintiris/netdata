# Engine channel

The engine channel is the local connection between the Netdata Agent and the engines it serves (for example the
OpenTelemetry plugin). One agent thread, `ENGINE_CHANNEL`, owns it. Only that thread reads and writes the sockets.

The code is built only when the CMake option `ENABLE_ENGINE_CHANNEL` is on. It is on for Linux by default. On macOS it
is off by default and can be switched on with `-DENABLE_ENGINE_CHANNEL=On`. Elsewhere it is off.

## The socket

- The path is `<run dir>/engine/channel.sock`. The run directory is the one the agent gives every plugin as
  `NETDATA_RUN_DIR`, so an engine started by the agent finds the socket with no extra setting.
- The run directory can be open to other users, so the socket is in its own directory, `engine/`, with mode 0700.
  If that directory exists and is not a directory owned by the agent's user with no group or other permissions (or if
  it is a symlink), the agent logs an error and does not start the channel.
- After `accept`, the agent asks the kernel for the peer's user id and closes the connection unless it is the agent's
  own. An engine must do the same check after `connect`.
- A socket file left by an earlier run is removed before `bind`. The agent removes the socket file when it stops.

## Framing

Each frame is a 4-byte big-endian length followed by one `Frame` message of that many bytes. The schema is
`proto/channel.proto`, package `netdata.engine.channel.v1`.

- A frame longer than 1 MiB, a frame that does not decode, or a frame with a body the receiver does not expect from
  that side, ends the connection.
- `Frame.id` is chosen by the sender of a request and repeated in its reply. It is zero on a message that expects no
  reply.
- When the agent receives, after attach, a frame with a non-zero id and a body it does not know, it answers
  `Unsupported` with the same id.
- When an engine does not read and more than 4 MiB wait to be sent to it, the agent closes it. The engine attaches
  again and receives fresh state.

## Attaching

1. The engine connects and sends `Hello` with the range of channel versions it speaks, a short name for the agent's
   logs, and whether it wants the link connections the agent hands over (`accepts_links`).
2. The agent answers with one of:
   - `Welcome`: the chosen version, the agent's identity (machine GUID, host name, version) and `link_certificate`
     (the files of `[web] ssl certificate` and `[web] ssl key`, as configured). The files may not exist: each
     `Connection` says whether TLS is available on it. The engine is attached. A `Parents` frame follows at once,
     then the whole set of `Nodes`.
   - `Refused`: the reason and the agent's version range. The agent closes the connection after it.
3. Any other first frame ends the connection.

The agent speaks version 1. At most 8 engines are attached at a time, and at most one of them with `accepts_links`.
The agent's logs use the prefix `ENGINE CHANNEL:`.

## Link connections

A link connection is a TCP connection to the agent's web server whose first byte is `0x1E`. The web server looks at
that byte without reading it, before it decides between TLS and plain HTTP. Every other first byte is served as
before.

- The web server refuses a link connection unless the port has the `streaming` role and the client passes
  `[web] allow streaming from`, an attached engine has `accepts_links`, and fewer than 64 connections wait to be sent
  to it. A refusal closes the socket at once; the client's bytes are unread, so the client sees a reset.
- Otherwise the web server gives the socket to the channel thread and forgets it. The thread sends a `Connection`
  frame with the socket's descriptor attached to the frame's first byte (`SCM_RIGHTS`), then closes its own copy.
  Every byte the client sent is still unread, the opening included.
- `Connection` carries the client's address and port as the agent formats them, `tls_available` (the agent has a TLS
  server certificate) and `tls_required` (the port has `^SSL=force`).
- An engine matches descriptors to `Connection` frames in order: each frame takes the oldest descriptor received and
  not yet taken. A frame without a descriptor, or a descriptor that no `Connection` frame takes, is a protocol error.
- If the engine detaches before a connection is sent, the agent closes the connection.
- "Waiting" counts only what the agent holds. The kernel buffers a few hundred `Connection` frames on the channel
  socket before the agent holds any, so an engine that stops reading sees the refusals start only after those.
- The access log records `LINK PASSED` or `LINK REFUSED (<why>)` for each link connection.

Other agent threads never touch the channel's sockets. They put connections on a queue protected by a mutex and
wake the thread through a pipe. Handing over a connection never blocks, and it is safe before the channel starts and
after it stops (the connection is then refused).

## Parents

`Parents` describes the parents of the agent's own host: the stream API key, each configured destination (without
`:SSL`), whether the stream to it uses TLS, whether the agent streams to it now and over which address, what its
`stream_info` said about `engine_links` (unknown, yes or no) and its machine GUID. It also carries how streaming
verifies a parent's certificate: `verify_certificate` (the opposite of `ssl skip certificate verification`),
`verify_server_name` (always false, because streaming does not check the name) and `CAfile` and `CApath`.

- The streaming code builds the snapshot when the agent's own host connects to a parent or loses that connection,
  when its list of destinations is set, and after each attempt to connect, which fetches `stream_info`.
- The channel sends it to every attached engine only when it differs from the one sent before, and sends the latest
  one right after every `Welcome`. An agent without destinations sends an empty `Parents`.
- The API key is a secret. The agent never logs it.

The agent's `stream_info` reply carries `engine_links`: true when the agent is built with the engine channel.

An agent built with the engine channel adds `sender_machine_guid` (the machine GUID of its own host) to the `STREAM`
request of every host it sends, unless the parent's `stream_info` said `engine_links` false. Every agent recognises
this key, so it never logs it as an unused parameter; a value that is not a UUID counts as absent.

## Nodes

`Nodes` frames tell the engines which hosts the agent receives by streaming, and the next hop toward each: the
machine GUID of the agent at the other end of that host's stream connection. Each `Node` has the host's machine
GUID, `present` (false when the agent no longer receives the host), `via` (the next hop) and `hops`.

- For a host that arrives with hops 1, the next hop is the host itself. For a host that arrives with more hops, the
  next hop is the `sender_machine_guid` of its `STREAM` request. When the request has no such key, or its value is
  not a UUID, `via` is empty.
- Streaming writes each gain and loss of a receiver into a table the channel owns, keyed by the host's machine GUID.
  A host is present from the moment the agent accepts its stream, before the agent reads the stream.
- After `Welcome` and `Parents`, the agent sends the whole set of hosts present at that moment, in frames of at most
  128 nodes. The last frame of the set has `complete` set. An agent that receives no host sends one empty frame with
  `complete`.
- After the whole set, every `Nodes` frame carries changes: the hosts gained or lost since the agent last sent
  changes, in frames of at most 128 nodes. When a host is lost and gained again before the agent sends, only the
  newest state goes out.
- The frames of the whole set do not count toward the 4 MiB limit for an engine that does not read. The set is
  bounded by the number of hosts the agent receives.
- After the engine attaches again, the whole set comes again. Forget what was known before.

## Stream keys

An engine asks `ValidateStreamKey` with an API key, a machine GUID and the client address of the `Connection` the
request came on. The agent answers `StreamKeyVerdict` with the same id. It applies the rules of the `STREAM` request,
from one function that both use: the key's section is of type `api`, enabled and allows the address; the GUID's
section is of type `machine`, enabled and allows the address; the GUID is not the agent's own. `reason` is the
agent's message and handshake reason, for the engine's log only; never send it to the dialler.

## The Rust side

The crate `netdata-engine-channel` (`src/crates/netdata-engine/channel`) is the engine's side. The tool
`netdata-engine-probe` (`src/crates/netdata-engine/probe`) attaches to a running agent (`attach`) or runs the
conformance checks against it (`check`):

```sh
cargo run -p netdata-engine-probe -- check --run-dir <the agent's run directory>
```

With `--agent <host:port>` it also runs the hand-over checks against that web port. `--agent-pid` adds the
descriptor count, `--expect-tls-available` and `--expect-tls-required` state what the port should report, and
`--http-tls` makes its HTTP requests over TLS, for a port with a certificate that redirects plain HTTP.

With `--child-run-dir <dir>` of a child that streams to the target, it also runs the checks of parents, stream keys,
the link certificate and the hosts in `Nodes` (`--help` lists their options). `follow` waits while the child's parent
restarts. `nodes-pages` opens many `STREAM` requests and checks the whole set in pages. `nodes-follow` waits while
the child restarts.

The probe also runs as an engine, for the checks of links between engines:

- `engine --run-dir <dir> --control <dir>` runs a node (`netdata-engine-rt`) with the lab service until it gets
  SIGTERM. It listens on `control.sock` in the control directory. Use a short directory: a UNIX socket path is limited
  to about 100 bytes. An agent allows only one engine that accepts links, so do not run `check` with `--agent` on the
  same agent at the same time.
- `control --control <dir> <request>` sends one request to an engine and prints the answer: `identity`, `links`, or
  `echo <machine GUID>`.
- `dial --agent <host:port> --key <key>` dials one link by hand, with a machine GUID, a host name and TLS settings
  that you choose (`--help` lists them). It prints the result: admitted, not admitted, busy, or why it failed.
- `link-check` runs the checks of one pair of engines: an engine on a parent agent and an engine on a child that
  streams to it. `relink` waits for their link after the parent's engine or the parent agent restarts.

The Rust code generated from `proto/channel.proto` is committed in
`src/crates/netdata-engine/channel/src/generated/`, so a build needs no `protoc`. After a change to the schema,
refresh it with:

```sh
cd src/crates
cargo test -p netdata-engine-channel --test proto_build
```

The first run rewrites the generated file and fails; run it again, then commit the file. In CI the test fails without
writing. The agent's C++ code is generated from the same file by CMake at build time.
