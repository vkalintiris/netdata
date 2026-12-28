// SPDX-License-Identifier: GPL-3.0-or-later

// The C side of the alert rules, which are in src/crates/netdata-alerts.

#include "alert-rules.h"
#include "health_internals.h"
#include "health-trace.h"
#include "netdata-alerts.h"
#include "netdata-health-engine.h"
#include "streaming/stream-control.h"
#include "web/api/promql/api.h"

// ----------------------------------------------------------------------------
// what the API shows

static int respond(struct web_client *w, bool wants_rules) {
    const char *query = strchr(buffer_tostring(w->url_as_received), '?');
    BUFFER *wb = w->response.data;
    buffer_flush(wb);
    wb->content_type = CT_APPLICATION_JSON;
    buffer_no_cacheable(wb);
    // of all nodes, unless the path names one
    return netdata_alerts_respond(wants_rules, nd_bytes_of_text(w->promql_scoped ? w->promql_host_guid : ""),
                                  nd_bytes_of_text(query ? query + 1 : ""), health_write_text, wb);
}

int api_v1_rules(RRDHOST *host __maybe_unused, struct web_client *w, char *url __maybe_unused) {
    return respond(w, true);
}

int api_v1_alerts(RRDHOST *host __maybe_unused, struct web_client *w, char *url __maybe_unused) {
    return respond(w, false);
}

// ----------------------------------------------------------------------------
// files

static void forget_text(void *context __maybe_unused, nd_agent_bytes_t text __maybe_unused) { }

void alert_rules_load(BUFFER *problems) {
    if(!netdata_health_is_on()) {
        if(problems)
            buffer_strcat(problems, "The alerts are disabled in netdata.conf.");
        return;
    }

    char user[FILENAME_MAX + 1], stock[FILENAME_MAX + 1];
    snprintfz(user, FILENAME_MAX, "%s/alerts.d", netdata_configured_user_config_dir);
    snprintfz(stock, FILENAME_MAX, "%s/alerts.d", netdata_configured_stock_config_dir);
    netdata_alerts_options_t options = {
        .user = nd_bytes_of_text(inicfg_get_path(&netdata_config, CONFIG_SECTION_DIRECTORIES, "alerts config", user)),
        .stock = nd_bytes_of_text(inicfg_get_path(&netdata_config, CONFIG_SECTION_DIRECTORIES, "stock alerts config", stock)),
        .cache = nd_bytes_of_text(netdata_configured_cache_dir),
    };

    netdata_alerts_load(&options, promql_settings(), problems ? health_write_text : forget_text, problems);
}

static void alert_rules_main_cleanup(void *pptr) {
    struct netdata_static_thread *static_thread = CLEANUP_FUNCTION_GET_PTR(pptr);
    if(!static_thread)
        return;

    netdata_alerts_stop();
    worker_unregister();
    static_thread->enabled = NETDATA_MAIN_THREAD_EXITED;
}

void alert_rules_main(void *ptr) {
    CLEANUP_FUNCTION_REGISTER(alert_rules_main_cleanup) cleanup_ptr = ptr;
    worker_register("ALERTRULES");
    worker_register_job_name(0, "run"); // `RUN` of entry.rs

    health_plugin_init();
    if(!netdata_health_is_on())
        return;

    alert_rules_load(NULL);
    // until the collectors run and the nodes are back, missing data says nothing
    netdata_alerts_pause();

    heartbeat_t hb;
    heartbeat_init(&hb, USEC_PER_SEC);
    while(service_running(SERVICE_HEALTH)) {
        if(!stream_control_health_should_be_running()) {
            stream_control_throttle();
            continue;
        }

        heartbeat_next(&hb);
        netdata_alerts_tick();
    }
}
