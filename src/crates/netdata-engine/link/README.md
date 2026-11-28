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

The dialler sends its machine GUID, host name and stream API key in the hello. The acceptor asks the caller to
admit the node. When the node is not admitted, the dialler only gets "not admitted". The acceptor keeps the reason
for its log. The crate never writes the API key to a log or to an error.

## What this crate gives now

- `dial_setup` and `accept_setup`: the opening, the TLS decision and handshake, and the setup exchange. They return
  an `Established` link: the far node, the agreed version, and the byte stream after the answer.
- `server_config` and `client_config`: TLS configurations. The client checks the certificate of the parent in the
  same way as streaming does.
- `LinkConfig`: the limits and timeouts of a link.

Lanes and gRPC calls on the link come in a later change.

## Generated code

`src/generated/` holds the Rust code made from `proto/link.proto`. A normal build does not need `protoc`. After you
change the schema, run `cargo test -p netdata-engine-link --test proto_build` and commit the new file.
