// SPDX-License-Identifier: GPL-3.0-or-later

// What the engine in Rust needs of the connection to Netdata Cloud, and of what the Agent keeps about its nodes for it. The contract
// of each function is in src/crates/netdata-health/src/interface.rs, and what is done with them in cloud.rs beside it.

#include "health.h"
#include "health_internals.h"
#include "health-trace.h"
#include "aclk/aclk.h"
#include "aclk/aclk_query_queue.h"
#include "aclk/mqtt_websockets/mqtt_wss_client.h"

static struct aclk_sync_cfg_t *cloud_config_of(RRDHOST *host) {
    return __atomic_load_n(&host->aclk_host_config, __ATOMIC_ACQUIRE);
}

bool nd_health_is_in_cloud(RRDHOST *host) {
    return cloud_config_of(host) != NULL;
}

bool nd_health_is_cloud_online(void) {
    return aclk_online_for_alerts();
}

void nd_health_cloud_node(RRDHOST *host, netdata_health_cloud_node_visitor_t visit, void *context) {
    if(!host)
        host = localhost;

    char id[UUID_STR_LEN] = "", id_of_events[UUID_STR_LEN] = "";
    struct aclk_sync_cfg_t *config = cloud_config_of(host);
    if(config)
        aclk_node_id_copy(config, id);
    if(!UUIDiszero(host->node_id))
        uuid_unparse_lower(host->node_id.uuid, id_of_events);

    CLAIM_ID claim_id = claim_id_get();
    RRDHOST_TZ tz = rrdhost_tz_get(host);
    // a child that connects again can change its name meanwhile
    RRDHOST_IDENTITY identity = rrdhost_identity_acquire(host);
    netdata_health_cloud_node_t node = {
        .is_in_cloud = config != NULL,
        .is_loading = rrdhost_flag_check(host, RRDHOST_FLAG_PENDING_CONTEXT_LOAD),
        .is_archived = rrdhost_flag_check(host, RRDHOST_FLAG_ARCHIVED),
        .id = health_bytes_of(id),
        .id_of_events = health_bytes_of(id_of_events),
        .claim = health_bytes_of(claim_id_is_set(claim_id) ? claim_id.str : NULL),
        .name = health_bytes_of(string2str(identity.hostname)),
        .timezone = health_bytes_of(tz.abbrev_timezone),
        .utc_offset = tz.utc_offset,
    };
    visit(context, &node);
    rrdhost_identity_release(&identity);
    rrdhost_tz_free(&tz);
}

static char *copy_of(netdata_health_bytes_t message) {
    char *copy = mallocz(message.len + 1); // Cloud may send an empty one
    memcpy(copy, message.data, message.len);
    return copy;
}

netdata_health_delivery_t nd_health_send_to_cloud(netdata_health_outgoing_t what, netdata_health_bytes_t message) {
    static const struct {
        const char *name;
        enum aclk_topics topic;
    } messages[] = {
        [NETDATA_HEALTH_OUTGOING_EVENT] = { "AlarmLogEntry", ACLK_TOPICID_ALARM_LOG },
        [NETDATA_HEALTH_OUTGOING_SNAPSHOT] = { "AlarmSnapshot", ACLK_TOPICID_ALARM_SNAPSHOT },
        [NETDATA_HEALTH_OUTGOING_DEFINITION] = { "ProvideAlarmConfiguration", ACLK_TOPICID_ALARM_CONFIG },
    };

    switch(aclk_send_bin_msg_of_job(copy_of(message), message.len, messages[what].topic, messages[what].name)) {
        case MQTT_WSS_OK:
            return NETDATA_HEALTH_DELIVERY_TAKEN;
        case MQTT_WSS_ERR_MSG_TOO_BIG:
            return NETDATA_HEALTH_DELIVERY_NEVER;
        default:
            return NETDATA_HEALTH_DELIVERY_REFUSED;
    }
}

void nd_health_ask_later(const char *name, netdata_health_bytes_t message) {
#ifdef NETDATA_HEALTH_TRACE
    // here a job is done at once
    if(health_trace_enabled && health_trace_ask_later(name, message))
        return;
#endif
    aclk_add_alert_message(name, message.data, message.len);
}

void nd_health_lookup_options(int32_t options, netdata_health_text_visitor_t visit, void *context) {
    CLEAN_BUFFER *names = buffer_create(0, &netdata_buffers_statistics.buffers_sqlite);
    rrdr_options_to_buffer(names, options);
    visit(context, (netdata_health_bytes_t){ .data = (const uint8_t *)buffer_tostring(names), .len = buffer_strlen(names) });
}
