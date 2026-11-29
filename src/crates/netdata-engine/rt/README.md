# netdata-engine-rt

An engine uses this crate to become a node. The crate joins two parts:

- the local channel to the agent (`netdata-engine-channel`);
- the link manager (`netdata-engine-link`).

The link crate does not use the channel crate. This crate uses both.

## Who uses it

- The development probe (`netdata-engine-probe`).
- The OpenTelemetry plugin (`otel-plugin`), when `NETDATA_OTEL_ENGINE_ENABLED=true`. The engine is off by default.
  - The engine of the plugin gives no service of its own yet.
  - It attaches to the agent and accepts link connections.
  - It makes a link to the engine of the node that its agent streams to.
  - It sends calls for nodes below it to the next hop.

## How an engine uses it

1. Make a `NodeConfig`: the path of the agent's channel socket, a short name for the agent's logs, and a
   `ManagerConfig` for the links.
2. Call `Node::spawn` with the config and the gRPC services that the engine gives to other engines, as
   `netdata_engine_link::Services`. Each service in it says who can call it. Call `Node::spawn` inside a tokio
   runtime. The node attaches to the agent and says that it accepts links.
3. Call `Node::wait_manager` to get the link manager. Use it to call other engines (`Manager::call`,
   `Manager::each`, `Manager::channel`) and to see the links (`Manager::links`). A handler of a service finds the
   manager in its request; see the README of the link crate.
4. Drop the last `Node`, or call `Node::shutdown`, to stop. The node then closes all links, stops dialling and
   detaches from the agent. No task of the node stays after that. `Node::stopped` tells you when this is done, and
   why the node stopped.

`Node::local` gives the machine GUID and the host name of this node, after the first attachment.

## What the node does with each event

- **Attached.** At the first attachment, the node makes the link manager from the agent's machine GUID and host name.
  The manager stays until the node stops. At each attachment, the node forgets its TLS server configuration. When a
  later attachment gives a different machine GUID, the node stops and logs why: an engine must not keep the links of
  one node under the name of a different node. A changed host name has no effect.
- **Connection.** The agent gives a link connection. The node starts a task for each connection. In that task, the
  manager does the setup of the link.
  - TLS: when the port forces TLS, the link must use TLS. When the port allows TLS, the link can use TLS or not.
    Otherwise the link has no TLS.
  - The node makes the TLS server configuration from the agent's certificate files when a connection first needs it.
    It keeps the configuration until the next attachment. When the files cannot be read, the node logs the reason and
    the path. It closes a connection that must use TLS, and gives no TLS to a connection that can use TLS. The next
    connection tries again.
  - The agent checks the stream API key, the machine GUID and the client address of each dialling node. The node asks
    in the task of the connection. The agent sends its answers and its events on one connection, so a question asked
    in the task that reads the events would wait behind those events. When the agent refuses, or does not answer, the
    node is not admitted. The reason of the agent goes only to the log of this engine.
- **Parents.** The node gives the manager its dial target from the parent that the agent streams to now:
  - The target is the address of that stream, the stream API key, TLS when the stream uses TLS, and the machine GUID
    of the parent when the agent knows it. With TLS, the trust settings of streaming apply, and the server name is the
    host of the destination.
  - When that parent cannot give links, or the agent gives no key or a bad address, there is no target.
  - When no parent is connected, the last target stays.
  - The node sends a target only when it is different from the last target sent. The manager closes its dialled link
    each time it gets a target.
- **Nodes.** The node keeps a table of the hosts that the agent receives by streaming. See below.
- **Detached.** The links, the target and the table stay. Connections stop until the agent is back.

## When the node cannot attach

The channel tries again and again to attach. The log shows each failed try like this:

- A streak is the failed tries from the start, or from the last attachment.
- The first failure of a streak goes to the log at info, with the reason. The line says that the engine tries again.
- A failure with a different reason from the failure before it also goes to the log at info.
- A failure with the same reason as the failure before it goes to the log at debug.
- An attachment ends the streak.

Two reasons are the same when they are the same kind of reason. For an I/O error, the kind of the I/O error must also
be the same. A different text in an error does not make a different reason.

The first line is info, not a warning. An agent starts its plugins before its channel listens, so the first try of a
healthy start can fail.

When an attached node becomes detached, the log shows one info line that says that the links stay. That line also
starts a new streak.

## The table of hosts and the router

For each host that the agent receives by streaming, the node knows three things:

- the machine GUID of the host;
- the next hop: the machine GUID of the agent that sends the stream of the host to this agent;
- the hops: 1 for the own host of a direct child, more for a host that came through other agents.

The table changes in these ways:

- After each attachment, the agent sends the whole set of hosts in one or more frames. The node builds a new table
  from these frames. The new table replaces the old table when the last frame of the set arrives. Until then, the old
  table stays in use.
- After the whole set, each frame gives changes: a host is new, a host has a new next hop, or a host is gone. The node
  applies each frame when it arrives.
- When the agent goes away, the table stays as it is.

The node gives the table to the link manager as its router. For a call that names a host, the router gives the next
hop of that host, and the manager sends the call on the link from that next hop. The router also gives the list of
the hosts in the table, sorted by machine GUID, each with its next hop when known (`Manager::below`). `Node::hosts`
gives a copy of the table.

The router gives no next hop, so the call is unreachable, for:

- a host that is not in the table, or a host that is gone;
- a host whose sender did not give its own machine GUID. An old agent does not give it;
- this node.

Some hosts are in the table but cannot be reached by design:

- A virtual node behind a child. The table names the child as the next hop, but the child's engine does not have the
  virtual node in its own table. The child's engine answers that the call is unreachable.
- A host behind an agent that has no engine. The call goes to that agent's link, and there is no such link.

The events of the channel are the only writer of the table. The router and `Node::hosts` read it. A lock protects the
table. The node holds the lock only to apply one frame or to replace the table, and never while it waits.

The node never writes the stream API key to a log.
