// SPDX-License-Identifier: GPL-3.0-or-later

#include "api_v1_calls.h"
#include "health/health_internals.h"

static int web_client_api_request_v1_alarms_select(char *url) {
    int all = 0;
    while(url) {
        char *value = strsep_skip_consecutive_separators(&url, "&");
        if (!value || !*value) continue;

        if(!strcmp(value, "all") || !strcmp(value, "all=true")) all = 1;
        else if(!strcmp(value, "active") || !strcmp(value, "active=true")) all = 0;
    }

    return all;
}

int api_v1_alarms(RRDHOST *host, struct web_client *w, char *url) {
    int all = web_client_api_request_v1_alarms_select(url);

    buffer_flush(w->response.data);
    w->response.data->content_type = CT_APPLICATION_JSON;
    netdata_health_alarms(host->health_engine, host, all, false, health_write_text, w->response.data);
    buffer_no_cacheable(w->response.data);
    return HTTP_RESP_OK;
}

int api_v1_alarms_values(RRDHOST *host, struct web_client *w, char *url) {
    int all = web_client_api_request_v1_alarms_select(url);

    buffer_flush(w->response.data);
    w->response.data->content_type = CT_APPLICATION_JSON;
    netdata_health_alarms(host->health_engine, host, all, true, health_write_text, w->response.data);
    buffer_no_cacheable(w->response.data);
    return HTTP_RESP_OK;
}

int api_v1_alarm_count(RRDHOST *host, struct web_client *w, char *url) {
    netdata_health_status_t status = NETDATA_HEALTH_STATUS_RAISED;
    BUFFER *contexts = NULL;

    buffer_flush(w->response.data);

    char *name, *value;
    while(web_api_query_next_param(&url, &name, &value)) {
        char* p = value;
        if(!strcmp(name, "status")) {
            while ((*p = (char)toupper((uint8_t)*p))) p++;
            if (!strcmp("CRITICAL", value)) status = NETDATA_HEALTH_STATUS_CRITICAL;
            else if (!strcmp("WARNING", value)) status = NETDATA_HEALTH_STATUS_WARNING;
            else if (!strcmp("UNINITIALIZED", value)) status = NETDATA_HEALTH_STATUS_UNINITIALIZED;
            else if (!strcmp("UNDEFINED", value)) status = NETDATA_HEALTH_STATUS_UNDEFINED;
            else if (!strcmp("REMOVED", value)) status = NETDATA_HEALTH_STATUS_REMOVED;
            else if (!strcmp("CLEAR", value)) status = NETDATA_HEALTH_STATUS_CLEAR;
        }
        else if(!strcmp(name, "context") || !strcmp(name, "ctx")) {
            if(!contexts) contexts = buffer_create(255, &netdata_buffers_statistics.buffers_api);
            buffer_strcat(contexts, "|");
            buffer_strcat(contexts, value);
        }
    }

    size_t count = netdata_health_count_alarms(
        host->health_engine, status, nd_bytes_of_text(contexts ? buffer_tostring(contexts) : NULL));
    buffer_sprintf(w->response.data, "[%zu]\n", count);
    w->response.data->content_type = CT_APPLICATION_JSON;
    buffer_no_cacheable(w->response.data);

    buffer_free(contexts);
    return 200;
}

int api_v1_alarm_log(RRDHOST *host, struct web_client *w, char *url) {
    time_t after = 0;
    char *chart = NULL;

    char *name, *value;
    while(web_api_query_next_param(&url, &name, &value)) {
        if (!strcmp(name, "after")) after = (time_t) strtoul(value, NULL, 0);
        else if (!strcmp(name, "chart")) chart = value;
    }

    buffer_flush(w->response.data);
    w->response.data->content_type = CT_APPLICATION_JSON;
    buffer_no_cacheable(w->response.data);
    if(netdata_health_alarm_log(
           host->health_engine, host, after, nd_bytes_of_text(chart), health_write_text, w->response.data))
        return HTTP_RESP_OK;

    buffer_flush(w->response.data);
    w->response.data->content_type = CT_TEXT_PLAIN;
    buffer_strcat(w->response.data, "Failed to execute SQL query.");
    return HTTP_RESP_INTERNAL_SERVER_ERROR;
}

int api_v1_variable(RRDHOST *host, struct web_client *w, char *url) {
    int ret = HTTP_RESP_BAD_REQUEST;
    char *chart = NULL;
    char *variable = NULL;
    RRDSET_ACQUIRED *rsa = NULL;

    buffer_flush(w->response.data);

    char *name, *value;
    while(web_api_query_next_param(&url, &name, &value)) {
        if(!strcmp(name, "chart")) chart = value;
        else if(!strcmp(name, "variable")) variable = value;
    }

    if(!chart || !*chart || !variable || !*variable) {
        buffer_sprintf(w->response.data, "A chart= and a variable= are required.");
        goto cleanup;
    }

    rsa = rrdset_find_and_acquire(host, chart, false);
    if(!rsa) rsa = rrdset_find_byname_and_acquire(host, chart);

    RRDSET *st = rrdset_acquired_to_rrdset(rsa);
    if(!st) {
        buffer_strcat(w->response.data, "Chart is not found: ");
        buffer_strcat_htmlescape(w->response.data, chart);
        ret = HTTP_RESP_NOT_FOUND;
        goto cleanup;
    }

    w->response.data->content_type = CT_APPLICATION_JSON;
    rrdset_touch_last_accessed_time_s(st);
    health_rust_explain(st, variable, w->response.data);

    ret = HTTP_RESP_OK;

cleanup:
    rrdset_acquired_release(rsa);
    return ret;
}

void api_v1_alarm_variables2json(RRDSET *st, BUFFER *wb) {

    // FIXME this list is incomplete
    // alerts can also access {context}.{dimension} from the entire host database

    RRDHOST *host = st->rrdhost;

    buffer_json_initialize(wb, "\"", "\"", 0, true, BUFFER_JSON_OPTIONS_DEFAULT);

    CLEAN_STRING *chart_name = rrdset_text_dup(st, &st->name);
    CLEAN_STRING *context = rrdset_text_dup(st, &st->context);
    CLEAN_STRING *family = rrdset_text_dup(st, &st->family);
    buffer_json_member_add_string(wb, "chart", rrdset_id(st));
    buffer_json_member_add_string(wb, "chart_name", string2str(chart_name));
    buffer_json_member_add_string(wb, "chart_context", string2str(context));
    buffer_json_member_add_string(wb, "family", string2str(family));
    RRDHOST_IDENTITY identity = rrdhost_identity_acquire(host);
    buffer_json_member_add_string(wb, "host", string2str(identity.hostname));
    rrdhost_identity_release(&identity);

    time_t now = now_realtime_sec();

    buffer_json_member_add_object(wb, "current_alert_values");
    {
        buffer_json_member_add_double(wb, "this", NAN);
        buffer_json_member_add_double(wb, "after", (NETDATA_DOUBLE)now - 1);
        buffer_json_member_add_double(wb, "before", (NETDATA_DOUBLE)now);
        buffer_json_member_add_double(wb, "now", (NETDATA_DOUBLE)now);
        buffer_json_member_add_double(wb, "status", (NETDATA_DOUBLE)NETDATA_HEALTH_STATUS_REMOVED);
        buffer_json_member_add_double(wb, "REMOVED", (NETDATA_DOUBLE)NETDATA_HEALTH_STATUS_REMOVED);
        buffer_json_member_add_double(wb, "UNDEFINED", (NETDATA_DOUBLE)NETDATA_HEALTH_STATUS_UNDEFINED);
        buffer_json_member_add_double(wb, "UNINITIALIZED", (NETDATA_DOUBLE)NETDATA_HEALTH_STATUS_UNINITIALIZED);
        buffer_json_member_add_double(wb, "CLEAR", (NETDATA_DOUBLE)NETDATA_HEALTH_STATUS_CLEAR);
        buffer_json_member_add_double(wb, "WARNING", (NETDATA_DOUBLE)NETDATA_HEALTH_STATUS_WARNING);
        buffer_json_member_add_double(wb, "CRITICAL", (NETDATA_DOUBLE)NETDATA_HEALTH_STATUS_CRITICAL);
        buffer_json_member_add_double(wb, "green", NAN);
        buffer_json_member_add_double(wb, "red", NAN);
    }
    buffer_json_object_close(wb);

    buffer_json_member_add_object(wb, "dimensions_last_stored_values");
    {
        RRDDIM *rd;
        dfe_start_read(st->rrddim_root_index, rd) {
            buffer_json_member_add_double(wb, string2str(rd->id), rd->collector.last_stored_value);
            if(rd->name != rd->id)
                buffer_json_member_add_double(wb, string2str(rd->name), rd->collector.last_stored_value);
        }
        dfe_done(rd);
    }
    buffer_json_object_close(wb);

    buffer_json_member_add_object(wb, "dimensions_last_collected_values");
    {
        char name[RRD_ID_LENGTH_MAX + 1 + 100];
        RRDDIM *rd;
        dfe_start_read(st->rrddim_root_index, rd) {
            snprintfz(name, sizeof(name), "%s_raw", string2str(rd->id));
            if(rrddim_is_float(rd))
                buffer_json_member_add_double(wb, name, rrddim_last_collected_as_double(rd));
            else
                buffer_json_member_add_int64(wb, name, rd->collector.collected.i.last_collected_value);
            if(rd->name != rd->id) {
                snprintfz(name, sizeof(name), "%s_raw", string2str(rd->name));
                if(rrddim_is_float(rd))
                    buffer_json_member_add_double(wb, name, rrddim_last_collected_as_double(rd));
                else
                    buffer_json_member_add_int64(wb, name, rd->collector.collected.i.last_collected_value);
            }
        }
        dfe_done(rd);
    }
    buffer_json_object_close(wb);

    buffer_json_member_add_object(wb, "dimensions_last_collected_time");
    {
        char name[RRD_ID_LENGTH_MAX + 1 + 100];
        RRDDIM *rd;
        dfe_start_read(st->rrddim_root_index, rd) {
            snprintfz(name, sizeof(name), "%s_last_collected_t", string2str(rd->id));
            buffer_json_member_add_int64(wb, name, rd->collector.last_collected_time.tv_sec);
            if(rd->name != rd->id) {
                snprintfz(name, sizeof(name), "%s_last_collected_t", string2str(rd->name));
                buffer_json_member_add_int64(wb, name, rd->collector.last_collected_time.tv_sec);
            }
        }
        dfe_done(rd);
    }
    buffer_json_object_close(wb);

    buffer_json_member_add_object(wb, "chart_variables");
    {
        buffer_json_member_add_int64(wb, "update_every", st->update_every);
        buffer_json_member_add_uint64(wb, "last_collected_t", st->last_collected_time.tv_sec);

        rrdvar_to_json_members(st->rrdvars, wb);
    }
    buffer_json_object_close(wb);

    buffer_json_member_add_object(wb, "host_variables");
    {
        rrdvar_to_json_members(st->rrdhost->rrdvars, wb);
    }
    buffer_json_object_close(wb);

    netdata_health_chart_variables(st->rrdhost->health_engine, st, health_place_in(wb), health_write_text, wb);

    buffer_json_finalize(wb);
}

int api_v1_alarm_variables(RRDHOST *host, struct web_client *w, char *url) {
    return api_v1_single_chart_helper(host, w, url, api_v1_alarm_variables2json);
}

