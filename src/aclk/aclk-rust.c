// SPDX-License-Identifier: GPL-3.0-or-later

// Netdata Cloud for the crate `netdata-agent`. The contract of each function is in src/crates/netdata-agent/src/sys/cloud.rs.

#include "aclk.h"
#include "aclk_query_queue.h"
#include "mqtt_websockets/mqtt_wss_client.h"
#include "daemon/rust-bytes.h"

bool nd_agent_cloud_knows(const RRDHOST *host) {
    return __atomic_load_n(&host->aclk_host_config, __ATOMIC_ACQUIRE) != NULL;
}

bool nd_agent_cloud_waits_for_contexts(const RRDHOST *host) {
    return rrdhost_flag_check(host, RRDHOST_FLAG_PENDING_CONTEXT_LOAD);
}

void nd_agent_cloud_claim(uint8_t (*id)[16]) {
    ND_UUID claim = claim_id_get_uuid();
    memcpy(id, claim.uuid, sizeof(*id));
}

static enum aclk_topics topic_of(nd_agent_cloud_topic_t topic) {
    switch(topic) {
        case ND_AGENT_CLOUD_TOPIC_ALARM_LOG: return ACLK_TOPICID_ALARM_LOG;
        case ND_AGENT_CLOUD_TOPIC_ALARM_CONFIG: return ACLK_TOPICID_ALARM_CONFIG;
        case ND_AGENT_CLOUD_TOPIC_ALARM_SNAPSHOT: return ACLK_TOPICID_ALARM_SNAPSHOT;
    }
    return ACLK_TOPICID_UNKNOWN;
}

nd_agent_cloud_delivery_t nd_agent_cloud_send(nd_agent_cloud_topic_t topic, const char *name, nd_agent_bytes_t message) {
    char *copy = mallocz(message.len + 1); // it can be empty
    memcpy(copy, message.data, message.len);
    switch(aclk_send_bin_msg_of_job(copy, message.len, topic_of(topic), name)) {
        case MQTT_WSS_OK: return ND_AGENT_CLOUD_DELIVERY_TAKEN;
        case MQTT_WSS_ERR_MSG_TOO_BIG: return ND_AGENT_CLOUD_DELIVERY_NEVER;
        default: return ND_AGENT_CLOUD_DELIVERY_REFUSED;
    }
}
