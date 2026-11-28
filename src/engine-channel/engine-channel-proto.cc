// SPDX-License-Identifier: GPL-3.0-or-later

#include "proto/channel.pb.h"

#include "engine-channel-proto.h"

using namespace netdata::engine::channel::v1;

bool engine_channel_frame_decode(const void *data, size_t len, ENGINE_CHANNEL_FRAME *frame)
{
    Frame msg;

    if (len > INT_MAX || !msg.ParseFromArray(data, (int)len))
        return false;

    memset(frame, 0, sizeof(*frame));
    frame->id = msg.id();

    switch (msg.body_case()) {
        case Frame::kHello: {
            const Hello &hello = msg.hello();
            frame->body = ENGINE_CHANNEL_BODY_HELLO;
            frame->hello.version_min = hello.version_min();
            frame->hello.version_max = hello.version_max();
            strncpyz(frame->hello.name, hello.name().c_str(), ENGINE_CHANNEL_NAME_MAX);
            frame->hello.accepts_links = hello.accepts_links();
            break;
        }

        case Frame::kWelcome:
            frame->body = ENGINE_CHANNEL_BODY_WELCOME;
            break;

        case Frame::kRefused:
            frame->body = ENGINE_CHANNEL_BODY_REFUSED;
            break;

        case Frame::kUnsupported:
            frame->body = ENGINE_CHANNEL_BODY_UNSUPPORTED;
            break;

        case Frame::kConnection:
            frame->body = ENGINE_CHANNEL_BODY_CONNECTION;
            break;

        default:
            frame->body = ENGINE_CHANNEL_BODY_NONE;
            break;
    }

    return true;
}

char *engine_channel_frame_encode(const ENGINE_CHANNEL_FRAME *frame, size_t *len)
{
    Frame msg;
    msg.set_id(frame->id);

    switch (frame->body) {
        case ENGINE_CHANNEL_BODY_WELCOME: {
            Welcome *welcome = msg.mutable_welcome();
            welcome->set_version(frame->welcome.version);
            Identity *identity = welcome->mutable_identity();
            if (frame->welcome.machine_guid)
                identity->set_machine_guid(frame->welcome.machine_guid);
            if (frame->welcome.hostname)
                identity->set_hostname(frame->welcome.hostname);
            if (frame->welcome.agent_version)
                identity->set_agent_version(frame->welcome.agent_version);
            break;
        }

        case ENGINE_CHANNEL_BODY_REFUSED: {
            Refused *refused = msg.mutable_refused();
            refused->set_reason((Refused_Reason)frame->refused.reason);
            refused->set_version_min(frame->refused.version_min);
            refused->set_version_max(frame->refused.version_max);
            break;
        }

        case ENGINE_CHANNEL_BODY_UNSUPPORTED:
            msg.mutable_unsupported();
            break;

        case ENGINE_CHANNEL_BODY_CONNECTION: {
            Connection *connection = msg.mutable_connection();
            if (frame->connection.client_ip)
                connection->set_client_ip(frame->connection.client_ip);
            if (frame->connection.client_port)
                connection->set_client_port(frame->connection.client_port);
            connection->set_tls_available(frame->connection.tls_available);
            connection->set_tls_required(frame->connection.tls_required);
            break;
        }

        // the agent never sends these
        case ENGINE_CHANNEL_BODY_HELLO:
        case ENGINE_CHANNEL_BODY_NONE:
            return NULL;
    }

    size_t size = msg.ByteSizeLong();
    if (size > UINT32_MAX - 4)
        return NULL;

    char *bin = (char *)mallocz(size + 4);
    bin[0] = (char)((size >> 24) & 0xff);
    bin[1] = (char)((size >> 16) & 0xff);
    bin[2] = (char)((size >> 8) & 0xff);
    bin[3] = (char)(size & 0xff);

    if (!msg.SerializeToArray(bin + 4, (int)size)) {
        freez(bin);
        return NULL;
    }

    *len = size + 4;
    return bin;
}
