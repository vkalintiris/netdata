# netdata-engine-rt

An engine uses this crate to become a node. The crate joins two parts:

- the local channel to the agent (`netdata-engine-channel`);
- the link manager (`netdata-engine-link`).

The link crate does not use the channel crate. This crate uses both.

## How an engine uses it

1. Make a `NodeConfig`: the path of the agent's channel socket, a short name for the agent's logs, and a
   `ManagerConfig` for the links.
2. Call `Node::spawn` with the config and the gRPC services that the engine gives to other engines. Call it inside a
   tokio runtime. The node attaches to the agent and says that it accepts links.
3. Call `Node::wait_manager` to get the link manager. Use it to call other engines (`Manager::channel`) and to see
   the links (`Manager::links`).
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
- **Nodes.** The node does not use them yet.
- **Detached.** The links and the target stay. Connections stop until the agent is back.

The node never writes the stream API key to a log.
