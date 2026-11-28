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

        case Frame::kValidateStreamKey: {
            const ValidateStreamKey &v = msg.validate_stream_key();
            frame->body = ENGINE_CHANNEL_BODY_VALIDATE_STREAM_KEY;
            frame->validate_stream_key.malformed =
                v.api_key().find('\0') != std::string::npos ||
                v.machine_guid().find('\0') != std::string::npos ||
                v.client_ip().find('\0') != std::string::npos;
            frame->validate_stream_key.api_key = strdupz(v.api_key().c_str());
            frame->validate_stream_key.machine_guid = strdupz(v.machine_guid().c_str());
            frame->validate_stream_key.client_ip = strdupz(v.client_ip().c_str());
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

        case Frame::kParents:
            frame->body = ENGINE_CHANNEL_BODY_PARENTS;
            break;

        case Frame::kStreamKeyVerdict:
            frame->body = ENGINE_CHANNEL_BODY_STREAM_KEY_VERDICT;
            break;

        case Frame::kNodes:
            frame->body = ENGINE_CHANNEL_BODY_NODES;
            break;

        default:
            frame->body = ENGINE_CHANNEL_BODY_NONE;
            break;
    }

    return true;
}

void engine_channel_frame_cleanup(ENGINE_CHANNEL_FRAME *frame)
{
    if (frame->body != ENGINE_CHANNEL_BODY_VALIDATE_STREAM_KEY)
        return;

    freez(frame->validate_stream_key.api_key);
    freez(frame->validate_stream_key.machine_guid);
    freez(frame->validate_stream_key.client_ip);
    memset(&frame->validate_stream_key, 0, sizeof(frame->validate_stream_key));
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
            LinkCertificate *certificate = welcome->mutable_link_certificate();
            if (frame->welcome.certificate_path)
                certificate->set_certificate_path(frame->welcome.certificate_path);
            if (frame->welcome.key_path)
                certificate->set_key_path(frame->welcome.key_path);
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

        case ENGINE_CHANNEL_BODY_PARENTS: {
            Parents *parents = msg.mutable_parents();
            const ENGINE_CHANNEL_PARENTS *p = &frame->parents;
            if (p->api_key)
                parents->set_api_key(p->api_key);
            for (size_t i = 0; i < p->count; i++) {
                const ENGINE_CHANNEL_PARENT *src = &p->parents[i];
                Parent *dst = parents->add_parents();
                if (src->destination)
                    dst->set_destination(src->destination);
                dst->set_tls(src->tls);
                dst->set_connected(src->connected);
                if (src->address)
                    dst->set_address(src->address);
                dst->set_links((Parent_Links)src->links);
                if (src->machine_guid)
                    dst->set_machine_guid(src->machine_guid);
            }
            parents->set_verify_certificate(p->verify_certificate);
            parents->set_verify_server_name(p->verify_server_name);
            if (p->ca_file)
                parents->set_ca_file(p->ca_file);
            if (p->ca_path)
                parents->set_ca_path(p->ca_path);
            break;
        }

        case ENGINE_CHANNEL_BODY_STREAM_KEY_VERDICT: {
            StreamKeyVerdict *verdict = msg.mutable_stream_key_verdict();
            verdict->set_accepted(frame->stream_key_verdict.accepted);
            if (frame->stream_key_verdict.reason)
                verdict->set_reason(frame->stream_key_verdict.reason);
            break;
        }

        case ENGINE_CHANNEL_BODY_NODES: {
            Nodes *nodes = msg.mutable_nodes();
            const ENGINE_CHANNEL_NODES *n = &frame->nodes;
            for (size_t i = 0; i < n->count; i++) {
                const ENGINE_CHANNEL_NODE *src = &n->nodes[i];
                Node *dst = nodes->add_nodes();
                if (src->machine_guid)
                    dst->set_machine_guid(src->machine_guid);
                dst->set_present(src->present);
                if (src->via)
                    dst->set_via(src->via);
                dst->set_hops(src->hops);
            }
            nodes->set_complete(n->complete);
            break;
        }

        // the agent never sends these
        case ENGINE_CHANNEL_BODY_VALIDATE_STREAM_KEY:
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
