// SPDX-License-Identifier: GPL-3.0-or-later

#include "api_v2_contexts_alerts.h"
#include "health/health_internals.h"

int contexts_v2_alert_config_to_json(struct web_client *w, const char *config_hash_id) {
    BUFFER *wb = w->response.data;
    buffer_flush(wb);
    buffer_json_initialize(wb, "\"", "\"", 0, true, BUFFER_JSON_OPTIONS_DEFAULT);
    netdata_health_found_t found = netdata_health_definition(
        nd_bytes_of_text(config_hash_id), nd_bytes_of_text(health_recipient_of(localhost)), health_place_in(wb),
        health_write_text, wb);
    buffer_json_finalize(wb);
    if(found == NETDATA_HEALTH_FOUND_YES)
        return HTTP_RESP_OK;

    buffer_flush(wb);
    wb->content_type = CT_TEXT_PLAIN;
    if(found == NETDATA_HEALTH_FOUND_NO) {
        buffer_strcat(wb, "Config is not found.");
        return HTTP_RESP_NOT_FOUND;
    }
    buffer_strcat(wb, "Failed to execute SQL query.");
    return HTTP_RESP_INTERNAL_SERVER_ERROR;
}
