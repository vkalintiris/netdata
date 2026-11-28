# Engine channel

The engine channel is the local connection between the Netdata Agent and the engines it serves (for example the
OpenTelemetry plugin). One agent thread, `ENGINE_CHANNEL`, owns it. Only that thread reads and writes the sockets.

The code is built only when the CMake option `ENABLE_ENGINE_CHANNEL` is on. It is on for Linux and off everywhere
else for now.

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
   - `Welcome`: the chosen version and the agent's identity (machine GUID, host name, version). The engine is attached.
   - `Refused`: the reason and the agent's version range. The agent closes the connection after it.
3. Any other first frame ends the connection.

The agent speaks version 1. At most 8 engines are attached at a time, and at most one of them with `accepts_links`.
The agent's logs use the prefix `ENGINE CHANNEL:`.

## The Rust side

The crate `netdata-engine-channel` (`src/crates/netdata-engine/channel`) is the engine's side. The tool
`netdata-engine-probe` (`src/crates/netdata-engine/probe`) attaches to a running agent (`attach`) or runs the
conformance checks against it (`check`):

```sh
cargo run -p netdata-engine-probe -- check --run-dir <the agent's run directory>
```

The Rust code generated from `proto/channel.proto` is committed in
`src/crates/netdata-engine/channel/src/generated/`, so a build needs no `protoc`. After a change to the schema,
refresh it with:

```sh
cd src/crates
cargo test -p netdata-engine-channel --test proto_build
```

The first run rewrites the generated file and fails; run it again, then commit the file. In CI the test fails without
writing. The agent's C++ code is generated from the same file by CMake at build time.
