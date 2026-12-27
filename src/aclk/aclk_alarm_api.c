// SPDX-License-Identifier: GPL-3.0-or-later

#include "aclk_alarm_api.h"

#include "aclk_query_queue.h"

#include "aclk_util.h"

#include "aclk.h"

#include "mqtt_websockets/mqtt_wss_client.h"

ACLK_ALARM_LOG_SEND_RESULT aclk_send_alarm_log_entry(struct alarm_log_entry *log_entry)
{
    size_t payload_size;
    char *payload = generate_alarm_log_entry(&payload_size, log_entry);

    if (!payload) {
        nd_log(NDLS_DAEMON, NDLP_ERR, "Failed to generate payload");
        return ACLK_ALARM_LOG_DROPPED;
    }

    int rc = aclk_send_bin_msg(payload, payload_size, ACLK_TOPICID_ALARM_LOG, "AlarmLogEntry");
    if (rc == MQTT_WSS_ERR_MSG_TOO_BIG) {
        nd_log(NDLS_DAEMON, NDLP_ERR, "Alert log entry of %zu bytes is too big for the server; dropping it", payload_size);
        return ACLK_ALARM_LOG_DROPPED;
    }
    if (rc)
        return ACLK_ALARM_LOG_SEND_FAILED;

    return ACLK_ALARM_LOG_SENT;
}

static char *copy_of(const void *message, size_t size)
{
    char *copy = mallocz(size + 1); // Cloud may send an empty one
    memcpy(copy, message, size);
    return copy;
}

void aclk_send_alarm_configuration(const void *message, size_t size)
{
    aclk_send_bin_msg_of_job(copy_of(message, size), size, ACLK_TOPICID_ALARM_CONFIG, "ProvideAlarmConfiguration");
}

void aclk_add_alert_message(const void *message, size_t size)
{
    aclk_query_t *query = aclk_query_new(ALERT_MESSAGE);
    query->data.bin_payload.payload = copy_of(message, size);
    query->data.bin_payload.size = size;
    aclk_add_job(query);
}

void aclk_send_alarm_snapshot(alarm_snapshot_proto_ptr_t snapshot)
{
    aclk_query_t *query = aclk_query_new(ALARM_SNAPSHOT);
    query->data.bin_payload.payload = generate_alarm_snapshot_bin(&query->data.bin_payload.size, snapshot);
    query->data.bin_payload.topic = ACLK_TOPICID_ALARM_SNAPSHOT;
    query->data.bin_payload.msg_name = "AlarmSnapshot";
    QUEUE_IF_PAYLOAD_PRESENT(query);
}
