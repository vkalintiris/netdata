// SPDX-License-Identifier: GPL-3.0-or-later

#include "health_internals.h"
#include "health-configuration.h"
#include "health-trace.h"

#ifdef NETDATA_HEALTH_TRACE

#include "aclk/aclk.h"
#include "aclk/aclk_rx_msgs.h"
#include "aclk/mqtt_websockets/mqtt_wss_client.h"
#include "claim/claim_id.h"
#include "daemon/common.h"
#include "database/contexts/rrdcontext-internal.h"
#include "database/sqlite/sqlite_aclk.h"
#include "database/sqlite/sqlite_metadata.h"
#include "nrpc/nrpc.h"
#include "streaming/stream-control.h"
#include "streaming/stream-receiver-internals.h"
#include "web/api/http_auth.h"
#include "web/api/promql/operations.h"
#include "web/api/web_api.h"
#include "web/api/v1/api_v1_calls.h"
#include "web/api/web_api_v1.h"
#include "web/mcp/mcp-tools.h"
#include "web/server/web_client.h"
#ifdef ENABLE_PROMQL
#include "netdata-promql.h"
#endif

void *health_main(void *ptr);

bool health_trace_enabled = false;

struct trace_dimension {
    RRDDIM *rd;
    NETDATA_DOUBLE stored;
    NETDATA_DOUBLE raw;
    time_t collected;
};

struct trace_chart {
    RRDSET *st;                     // NULL after it was freed
    char *id;
    size_t node;
    char *context;                  // the last record of its context, kept at the first chart of it
    bool written;                   // the data below has been written once

    time_t collected;
    uint32_t collections;
    time_t first;
    time_t last;
    bool obsolete;

    size_t dimensions;
    struct trace_dimension *dimension;

    char *alerts;                   // the last record of them
};

// what a state record shows, as of the last record of the alert
struct trace_alert {
    bool written;
    size_t pass;                    // the last one that saw it
    int32_t status, old_status;
    NETDATA_DOUBLE value, old_value, change_value;
    time_t updated, next, change, delay_until, last_repeat, after, before;
    int delay_up, delay_down, delay_last;
    uint32_t repeats;
    uint32_t flags;
    int64_t transition;             // the entry of the log that its readers are told about, -1 for none
    usec_t transition_at;
    STRING *summary, *info;
};

// The numbers of the alerts and entries of each further node start here: the ids of a node start from a random number.
#define NUMBERS_PER_NODE 1000000
// The ids that localhost begins with. The Agent takes them from the clock, which is later than this. Fixed, so that a run after a
// restart knows the numbers of the run before.
#define FIRST_ID 1000000000U

struct trace_node {
    RRDHOST *host;                  // NULL after it was freed
    char *name;
    struct receiver_state *receiver; // of a child that is connected
    netdata_health_counts_t counts;
    size_t alerts;
    struct trace_alert *alert;
};

static struct {
    char directory[FILENAME_MAX + 1];
    FILE *scenario;
    FILE *trace;
    size_t line;
    BUFFER *wb;
    struct json_object *start;
    char alert_file[FILENAME_MAX + 1];  // the one being read

    usec_t realtime_ut;
    usec_t monotonic_ut;

    // the run step being played
    struct json_object *run;
    int64_t seconds_left;
    int64_t second;
    bool is_real;                   // its seconds take a second each, and the monotonic clock goes on by itself
    ND_THREAD *stop;                // ends the Agent after some time

    struct json_object *promql;     // the last such step, or NULL
    struct json_object *free_when_told; // the same
    struct json_object *when_told;  // the same

    RRDSET_ACQUIRED *held;          // the chart that a step holds
    RRDHOST *host_of_held;

    struct json_object *asked;      // what the threads ask again and again, or NULL
    bool stop_asking;
    ND_THREAD *asking[4];

    size_t charts;
    struct trace_chart *chart;

    // ids start from a random number: they are written relative to the first one seen
    bool has_first_rule_alert;
    uint32_t first_rule_alert;

    size_t passes;
    size_t nodes;
    struct trace_node node[4];      // the first one is localhost

    bool save;                      // the database at the end of the run
    unsigned set_back;              // how often a step set the clock back
    bool has_metasync;              // the metadata thread runs
    bool decides_scans;             // it saves only when a step says so
    bool cloud_online;
    bool holds_push;                // the push to Cloud does not come, as when it is busy with other nodes
    struct {
        const char *what;           // what happens at a message to Cloud: "refuse", "offline" or "crash"; NULL when nothing is to happen
        int64_t after;              // so many messages are taken before
        int64_t times;              // how many are refused
        bool is_too_big;            // they can never be sent
    } at_message;
    bool is_busy;                   // the nodes are about to be removed: nobody can keep one
    struct asked_message *asked_later;  // the messages of Cloud that wait for that, the last one first

    netdata_mutex_t writing;        // from the begin to the end of a record, since threads write some
    bool has_threads;               // the push to Cloud and the rules of alerts.d run beside health, as in the Agent
    ND_THREAD *thread[2];
    bool has_same_numbers;          // the alerts of all nodes
} trace;

// ----------------------------------------------------------------------------
// writing

static void out_key(const char *key) {
    if(buffer_tostring(trace.wb)[buffer_strlen(trace.wb) - 1] != '{')
        buffer_putc(trace.wb, ',');
    buffer_sprintf(trace.wb, "\"%s\":", key);
}

static void out_begin(const char *record) {
    netdata_mutex_lock(&trace.writing);
    buffer_flush(trace.wb);
    buffer_sprintf(trace.wb, "{\"r\":\"%s\"", record);
}

static void out_end(void) {
    buffer_strcat(trace.wb, "}\n");
    if(fputs(buffer_tostring(trace.wb), trace.trace) == EOF)
        fatal("HEALTH TRACE: cannot write the trace");
    netdata_mutex_unlock(&trace.writing);
}

// a byte that is no UTF-8, or the start of one of the characters that stand for such bytes (U+F780 to U+F7FF)
static const char *next_byte_to_escape(const char *text) {
    const char *bad = (const char *)utf8_check((unsigned char *)text);
    for(const char *s = text; *s && s != bad; s++)
        if(s[0] == '\xef' && (s[1] == '\x9e' || s[1] == '\x9f'))
            return s;

    return bad;
}

// JSON is UTF-8, an alert file may be anything: a byte B that does not fit is written as the character U+F700 + B
static void out_characters(const char *text) {
    const char *bad;
    while((bad = next_byte_to_escape(text))) {
        char *good = strndupz(text, bad - text);
        buffer_json_strcat(trace.wb, good);
        freez(good);
        buffer_sprintf(trace.wb, "\\uf7%02x", (unsigned char)*bad);
        text = bad + 1;
    }
    buffer_json_strcat(trace.wb, text);
}

static void out_text_value(const char *text) {
    if(!text) {
        buffer_strcat(trace.wb, "null");
        return;
    }
    buffer_putc(trace.wb, '"');
    out_characters(text);
    buffer_putc(trace.wb, '"');
}

static void out_text(const char *key, const char *text) {
    out_key(key);
    out_text_value(text);
}

static void out_int(const char *key, int64_t n) {
    out_key(key);
    buffer_sprintf(trace.wb, "%" PRId64, n);
}

static void out_double_value(NETDATA_DOUBLE n) {
    if(isnan(n))
        buffer_strcat(trace.wb, "\"nan\"");
    else if(isinf(n))
        buffer_strcat(trace.wb, n > 0 ? "\"inf\"" : "\"-inf\"");
    else
        buffer_sprintf(trace.wb, "%.17g", (double)n);
}

static void out_double(const char *key, NETDATA_DOUBLE n) {
    out_key(key);
    out_double_value(n);
}

static bool same_double(NETDATA_DOUBLE a, NETDATA_DOUBLE b) {
    return (isnan(a) && isnan(b)) || (a == b && signbit(a) == signbit(b));
}

// ----------------------------------------------------------------------------
// ids

static uint32_t first_number(size_t node) {
    return trace.has_same_numbers ? 0 : node * NUMBERS_PER_NODE;
}

static uint32_t alert_number(uint32_t id) {
    // from an Agent that went on with the numbers of the alerts of alerts.d
    if(id > NETDATA_HEALTH_FIRST_OF_ALERTS_D)
        return NUMBERS_PER_NODE / 100 + (id - NETDATA_HEALTH_FIRST_OF_ALERTS_D);

    return id - FIRST_ID;
}

static uint32_t entry_number(uint32_t id) {
    return id - FIRST_ID;
}

static size_t node_number(RRDHOST *host) {
    for(size_t i = 0; i < trace.nodes; i++)
        if(trace.node[i].host == host)
            return i;

    fatal("HEALTH TRACE: unknown node '%s'", rrdhost_hostname(host));
}

// only if it is not the first one
static void out_node(size_t node) {
    if(node)
        out_text("node", rrdhost_hostname(trace.node[node].host));
}

#ifdef ENABLE_PROMQL
static void out_bytes(const char *key, netdata_health_bytes_t text) {
    CLEAN_CHAR_P *copy = strndupz(text.len ? (const char *)text.data : "", text.len);
    out_text(key, copy);
}

static const char *level_name(netdata_alerts_level_t level) {
    return level == NETDATA_ALERTS_LEVEL_CRITICAL ? "critical" : level == NETDATA_ALERTS_LEVEL_WARNING ? "warning" : "clear";
}

void health_trace_rule_problem(const char *text) {
    // without the directory, which is another one in each run
    size_t len = strlen(trace.directory);
    if(strncmp(text, trace.directory, len) == 0 && text[len] == '/')
        text += len + 1;

    out_begin("alert_rule_problem");
    out_text("text", text);
    out_end();
}

// the shell command that runs the notification script
void health_trace_rule_message(netdata_health_bytes_t command) {
    out_begin("alert_rule_message");
    out_int("now", now_realtime_sec());
    out_bytes("command", command);
    out_end();
}

void health_trace_rule_transition(const netdata_alerts_transition_t *t, netdata_health_bytes_t because) {
    if(!trace.has_first_rule_alert) {
        trace.has_first_rule_alert = true;
        trace.first_rule_alert = t->alert;
    }

    out_begin("alert_rule");
    out_int("now", t->time_ms / (int64_t)MSEC_PER_SEC);
    out_int("a", t->alert - trace.first_rule_alert);
    out_bytes("name", t->about.name);
    // the own node has another GUID in each run
    char own[UUID_STR_LEN];
    strncpyz(own, localhost->machine_guid, sizeof(own) - 1);
    if(t->about.node.len != strlen(own) || memcmp(t->about.node.data, own, t->about.node.len) != 0) {
        CLEAN_CHAR_P *guid = strndupz((const char *)t->about.node.data, t->about.node.len);
        RRDHOST *host = rrdhost_find_by_guid(guid);
        out_text("node", host ? rrdhost_hostname(host) : guid);
    }
    out_bytes("context", t->about.context);
    out_bytes("chart", t->about.chart);
    out_bytes("chart_name", t->about.chart_name);
    out_text("from", level_name(t->from));
    out_text("to", level_name(t->to));
    out_bytes("because", because);
    out_double("value", t->value);
    out_double("old_value", t->old_value);
    out_int("duration", t->duration_ms / (int64_t)MSEC_PER_SEC);
    out_bytes("unit", t->about.unit);
    out_bytes("summary", t->about.summary);
    out_bytes("info", t->about.info);
    out_bytes("recipient", t->about.recipient);
    out_end();
}
#endif

static int64_t chart_number(RRDSET *st) {
    for(size_t i = 0; i < trace.charts; i++)
        if(trace.chart[i].st == st)
            return (int64_t)i;

    return -1;
}

// ----------------------------------------------------------------------------
// what the engine reads

struct label_list {
    size_t used, size;
    struct label { const char *name, *value; } *label;
};

static int collect_label_cb(const char *name, const char *value, RRDLABEL_SRC ls __maybe_unused, void *data) {
    struct label_list *list = data;
    if(list->used == list->size) {
        list->size = list->size ? list->size * 2 : 16;
        list->label = reallocz(list->label, list->size * sizeof(*list->label));
    }
    list->label[list->used++] = (struct label){ strdupz(name), strdupz(value) };
    return 1;
}

static int compare_labels(const void *a, const void *b) {
    const struct label *la = a, *lb = b;
    int by_name = strcmp(la->name, lb->name);
    return by_name ? by_name : strcmp(la->value, lb->value);
}

// Sorted: the order of the labels in memory changes from run to run, and the engine does not depend on it.
static void out_labels(RRDLABELS *labels) {
    struct label_list list = { 0 };
    rrdlabels_walkthrough_read(labels, collect_label_cb, &list);
    if(list.used)
        qsort(list.label, list.used, sizeof(*list.label), compare_labels);

    out_key("labels");
    buffer_putc(trace.wb, '{');
    for(size_t i = 0; i < list.used; i++) {
        if(i)
            buffer_putc(trace.wb, ',');
        out_text_value(list.label[i].name);
        buffer_putc(trace.wb, ':');
        out_text_value(list.label[i].value);
        freez((void *)list.label[i].name);
        freez((void *)list.label[i].value);
    }
    buffer_putc(trace.wb, '}');
    freez(list.label);
}

static void write_host(RRDHOST *host) {
    out_begin("host");
    out_text("name", rrdhost_hostname(host));
    out_labels(host->rrdlabels);
    out_end();
}

static void write_chart(size_t c) {
    RRDSET *st = trace.chart[c].st;

    out_begin("chart");
    out_int("c", (int64_t)c);
    out_node(node_number(st->rrdhost));
    out_text("id", rrdset_id(st));
    out_text("name", rrdset_name(st));
    out_text("context", rrdset_context(st));
    out_text("family", rrdset_family(st));
    out_text("units", rrdset_units(st));
    out_int("every", st->update_every);
    out_int("labels_version", rrdlabels_version(st->rrdlabels));
    out_labels(st->rrdlabels);
    out_key("dims");
    buffer_putc(trace.wb, '[');
    for(size_t d = 0; d < trace.chart[c].dimensions; d++) {
        RRDDIM *rd = trace.chart[c].dimension[d].rd;
        buffer_strcat(trace.wb, d ? ",[" : "[");
        out_text_value(rrddim_id(rd));
        buffer_putc(trace.wb, ',');
        out_text_value(rrddim_name(rd));
        buffer_putc(trace.wb, ']');
    }
    buffer_putc(trace.wb, ']');
    out_end();
}

static const char *name_of_file(const char *path) {
    const char *slash = strrchr(path, '/');
    return slash ? slash + 1 : path;
}

void health_trace_file(const char *filename) {
    snprintfz(trace.alert_file, FILENAME_MAX, "%s", filename);

    struct stat st;
    FILE *fp = fopen(filename, "r");
    if(!fp || fstat(fileno(fp), &st) != 0)
        fatal("HEALTH TRACE: cannot read '%s'", filename);
    char *text = callocz(1, (size_t)st.st_size + 1);
    size_t size = fread(text, 1, (size_t)st.st_size, fp);
    fclose(fp);

    out_begin("file");
    out_text("name", name_of_file(filename));
    out_key("text");
    buffer_putc(trace.wb, '"');
    for(const char *s = text; ; ) {
        out_characters(s);
        s += strlen(s);
        if(s >= &text[size])
            break;
        buffer_strcat(trace.wb, "\\u0000");
        s++;
    }
    buffer_putc(trace.wb, '"');
    out_end();
    freez(text);
}

// a message about an alert file, with the name of the file instead of its path
void health_trace_problem(const char *text) {
    CLEAN_CHAR_P *message = strdupz(text);
    char *path = strstr(message, trace.alert_file);
    if(path) {
        const char *name = name_of_file(trace.alert_file);
        memmove(path, &path[name - trace.alert_file], strlen(&path[name - trace.alert_file]) + 1);
    }

    out_begin("problem");
    out_text("text", message);
    out_end();
}

static void out_health_bytes(const char *key, netdata_health_bytes_t text) {
    CLEAN_CHAR_P *copy = strndupz(text.len ? (const char *)text.data : "", text.len);
    out_text(key, copy);
}

static void out_hash(const netdata_health_definition_t *d) {
    nd_uuid_t hash_id;
    memcpy(hash_id, d->hash, sizeof(hash_id));
    char hash[UUID_STR_LEN];
    uuid_unparse_lower(hash_id, hash);
    out_text("hash", hash);
}

// a rule as it was read, before the defaults are filled in
void health_trace_definition(const netdata_health_definition_t *d, size_t line, const char *hashed_text, const char *why) {
    out_begin(why ? "rejected" : "config");
    if(line)
        out_int("line", (int64_t)line);

    if(why) {
        out_health_bytes("name", d->name);
        out_text("why", why);
    }
    else {
        out_hash(d);
        out_text("text", hashed_text);
        // what the text does not say, or not with all digits
        out_int("options", (int64_t)d->options);
        out_double("operand", d->operand);
        out_double("multiplier", d->delay_multiplier);
    }
    out_end();
}

static void write_settings(bool restart) {
    BUFFER *silencers = buffer_create(0, NULL);
    netdata_health_test_silencers(health_write_text, silencers);
    struct json_object *json = json_tokener_parse(buffer_tostring(silencers));

    const netdata_health_settings_t *settings = netdata_health_settings();
    out_begin("settings");
    out_int("run_at_least_every", settings->round_every);
    out_int("postpone_after_suspend", settings->pause_after_sleep);
    out_int("repeat_warning", settings->repeat_warning);
    out_int("repeat_critical", settings->repeat_critical);
    out_text("enabled_alarms", inicfg_get(&netdata_config, CONFIG_SECTION_HEALTH, "enabled alarms", "*"));
    out_text("exec", health_setting(settings->script));
    out_text("recipient", health_setting(settings->recipient));
    out_int("use_summary", settings->is_summary_used);
    if(restart)
        out_int("restart", 1); // the log has entries of the run before
    out_key("silencers");
    buffer_strcat(trace.wb, json_object_to_json_string_ext(json, JSON_C_TO_STRING_PLAIN));
    out_end();

    json_object_put(json);
    buffer_free(silencers);
}

static void write_rule(void *context __maybe_unused, const netdata_health_definition_t *d) {
    out_begin("rule");
    out_health_bytes("name", d->name);
    out_text("kind", d->is_template ? "template" : "alarm");
    out_health_bytes("on", d->on);
    out_hash(d);
    out_end();
}

static void write_rules(void) {
    out_begin("rules");
    out_end();
    netdata_health_test_rules(write_rule, NULL);
}

static int add_chart_of_context(RRDSET *st, void *data) {
    BUFFER *numbers = data;
    buffer_sprintf(numbers, "%s%" PRId64, buffer_strlen(numbers) ? "," : "", chart_number(st));
    return 1;
}

// The charts of a context in the order in which an expression sees them: that of joining it.
static void write_changed_context(size_t c) {
    RRDSET *st = trace.chart[c].st;
    for(size_t i = 0; i < c; i++)
        if(trace.chart[i].st && trace.chart[i].st->context == st->context && trace.chart[i].st->rrdhost == st->rrdhost)
            return;

    CLEAN_BUFFER *numbers = buffer_create(0, NULL);
    rrdcontext_foreach_instance_with_rrdset_in_context(st->rrdhost, rrdset_context(st), add_chart_of_context, numbers);

    // with its name: the first chart of a context may move to another one
    CLEAN_BUFFER *context = buffer_create(0, NULL);
    buffer_sprintf(context, "%s %s", rrdset_context(st), buffer_tostring(numbers));
    if(trace.chart[c].context && strcmp(trace.chart[c].context, buffer_tostring(context)) == 0)
        return;

    freez(trace.chart[c].context);
    trace.chart[c].context = strdupz(buffer_tostring(context));

    out_begin("context");
    out_node(node_number(st->rrdhost));
    out_text("name", rrdset_context(st));
    out_key("charts");
    buffer_sprintf(trace.wb, "[%s]", buffer_tostring(numbers));
    out_end();
}

// The chart state that the coming pass will see. Nothing else changes it during the pass.
static void write_changed_data(void) {
    for(size_t c = 0; c < trace.charts; c++) {
        struct trace_chart *tc = &trace.chart[c];
        RRDSET *st = tc->st;
        if(!st)
            continue;

        write_changed_context(c);

        time_t collected = st->last_collected_time.tv_sec;
        time_t first = rrdset_first_entry_s(st), last = rrdset_last_entry_s(st);
        bool obsolete = rrdset_flag_check(st, RRDSET_FLAG_OBSOLETE);

        bool changed = !tc->written || collected != tc->collected || st->counter_done != tc->collections ||
                       first != tc->first || last != tc->last || obsolete != tc->obsolete;

        for(size_t d = 0; d < tc->dimensions; d++) {
            struct trace_dimension *td = &tc->dimension[d];
            NETDATA_DOUBLE stored = td->rd->collector.last_stored_value;
            NETDATA_DOUBLE raw = rrddim_last_collected_as_double(td->rd);
            time_t t = td->rd->collector.last_collected_time.tv_sec;

            if(!same_double(stored, td->stored) || !same_double(raw, td->raw) || t != td->collected)
                changed = true;

            td->stored = stored;
            td->raw = raw;
            td->collected = t;
        }

        if(!changed)
            continue;

        tc->written = true;
        tc->collected = collected;
        tc->collections = st->counter_done;
        tc->first = first;
        tc->last = last;
        tc->obsolete = obsolete;

        out_begin("data");
        out_int("c", (int64_t)c);
        out_int("collected", collected);
        out_int("collections", st->counter_done);
        out_int("first", first);
        out_int("last", last);
        if(obsolete)
            out_int("obsolete", 1);
        out_key("dims");
        buffer_putc(trace.wb, '[');
        for(size_t d = 0; d < tc->dimensions; d++) {
            buffer_strcat(trace.wb, d ? ",[" : "[");
            out_double_value(tc->dimension[d].stored);
            buffer_putc(trace.wb, ',');
            out_double_value(tc->dimension[d].raw);
            buffer_sprintf(trace.wb, ",%" PRId64 "]", (int64_t)tc->dimension[d].collected);
        }
        buffer_putc(trace.wb, ']');
        out_end();
    }
}

void health_trace_pass(time_t now, bool resumed) {
    out_begin("pass");
    out_int("now", now);
    if(resumed)
        out_int("resumed", 1);
    out_end();
}

void health_trace_changed(RRDSET *st, bool labels) {
    out_begin("changed");
    out_int("c", chart_number(st));
    if(labels)
        out_int("labels", 1);
    out_end();
}

void health_trace_lookup(uint32_t alert, int code, const netdata_health_answer_t *answer) {
    out_begin("lookup");
    out_int("a", alert_number(alert));
    if(code != 200)
        out_int("code", code);
    if(answer->is_empty)
        out_int("null", 1);
    out_double("v", answer->value);
    out_int("after", answer->after);
    out_int("before", answer->before);
    out_end();
}

// ----------------------------------------------------------------------------
// what the engine decides

void health_trace_variable(uint32_t alert, const char *name, NETDATA_DOUBLE value, const char *source, RRDSET *st) {
    out_begin("var");
    out_int("a", alert_number(alert));
    out_text("name", name);
    if(source) {
        out_double("v", value);
        out_text("from", source);
        out_int("c", chart_number(st));
    }
    out_end();
}

void health_trace_expression(uint32_t alert, const char *part, NETDATA_DOUBLE value, const char *error) {
    out_begin("eval");
    out_int("a", alert_number(alert));
    out_text("x", part);
    if(error)
        out_text("error", error);
    else
        out_double("v", value);
    out_end();
}

static void out_string(const char *key, netdata_health_bytes_t text) {
    CLEAN_STRING *string = health_string_of(text);
    out_text(key, string2str(string));
}

static void out_value(const char *key, NETDATA_DOUBLE value, netdata_health_bytes_t units) {
    CLEAN_STRING *string = health_string_of(units);
    char text[101];
    out_text(key, format_value_and_unit(text, sizeof(text) - 1, value, string2str(string), -1));
}

void health_trace_entry(const netdata_health_entry_t *entry) {
    out_begin("entry");
    out_int("e", entry_number(entry->number));
    out_int("a", alert_number(entry->alert));
    out_int("event", entry->event);
    if(entry->old_status == NETDATA_HEALTH_STATUS_REMOVED) {
        nd_uuid_t uuid;
        memcpy(uuid, entry->hash, sizeof(uuid));
        char hash[UUID_STR_LEN];
        uuid_unparse_lower(uuid, hash);
        out_string("name", entry->name);
        out_string("chart", entry->chart);
        out_text("hash", hash);
    }
    out_int("when", entry->when);
    out_string("from", netdata_health_status_name(entry->old_status));
    out_string("to", netdata_health_status_name(entry->status));
    out_double("old", entry->old_value);
    out_double("new", entry->value);
    out_value("old_text", entry->old_value, entry->units);
    out_value("new_text", entry->value, entry->units);
    out_int("delay", entry->delay);
    out_int("delay_until", entry->due);
    out_int("duration", entry->duration);
    out_int("raised_for", entry->raised_for);
    if(entry->replaces)
        out_int("replaces", entry_number(entry->replaces));
    out_int("flags", entry->flags);
    out_end();
}

static void write_loaded_entry(void *context __maybe_unused, const netdata_health_entry_t *entry) {
    out_begin("loaded");
    out_int("e", entry_number(entry->number));
    out_int("a", alert_number(entry->alert));
    out_int("event", entry->event);
    out_string("name", entry->name);
    out_string("chart", entry->chart);
    out_int("when", entry->when);
    out_string("from", netdata_health_status_name(entry->old_status));
    out_string("to", netdata_health_status_name(entry->status));
    out_int("delay_until", entry->due);
    out_int("sent", entry->sent_at);
    out_int("last_repeat", entry->last_repeat);
    out_int("flags", entry->flags);
    out_end();
}

// the engine begins with the host: the log that it starts with, newest first
void health_trace_loaded(RRDHOST *host) {
    size_t node = node_number(host);
    // after a restart it goes on where its log ends
    netdata_health_test_set_numbers(host->health_engine, FIRST_ID + first_number(node), NUMBERS_PER_NODE);

    out_begin("begin");
    out_node(node);
    out_end();
    netdata_health_test_log(host->health_engine, write_loaded_entry, NULL);
}

void health_trace_last_sent(uint32_t entry, bool has_failed, bool is_found, int32_t status) {
    out_begin("last_notified");
    out_int("e", entry_number(entry));
    if(is_found)
        out_string("status", netdata_health_status_name(status));
    else if(has_failed)
        out_int("failed", 1);
    out_end();
}

void health_trace_notification(uint32_t entry, const char *outcome) {
    out_begin("notify");
    out_int("e", entry_number(entry));
    out_text("outcome", outcome);
    out_end();
}

static const char *member_text(struct json_object *step, const char *key, const char *fallback);
static struct json_object *member(struct json_object *step, const char *key);
static void play_free(struct json_object *step);
static void play_step(struct json_object *step);
static void write_saved_entries(void);

void health_trace_message(const netdata_health_message_t *message) {
    out_begin("message");
    out_int("e", entry_number(message->entry));
    out_health_bytes("exec", message->script);
    out_health_bytes("to", message->recipient);
    out_health_bytes("summary", message->summary);
    out_string("info", message->info);
    out_health_bytes("expression", message->expression);
    out_health_bytes("error", message->details);
    out_int("raised_for", message->raised_for);
    out_int("warning_count", message->warning_count);
    out_int("critical_count", message->critical_count);
    out_health_bytes("warnings", message->warnings);
    out_health_bytes("criticals", message->criticals);
    out_end();

    CLEAN_STRING *name = health_string_of(message->name);
    if(trace.when_told && strcmp(string2str(name), member_text(trace.when_told, "alert", "")) == 0) {
        struct json_object *told = trace.when_told, *steps = member(told, "steps");
        trace.when_told = NULL;
        for(size_t i = 0; steps && i < json_object_array_length(steps); i++)
            play_step(json_object_array_get_idx(steps, i));
        json_object_put(told);
    }

    if(trace.free_when_told && strcmp(string2str(name), member_text(trace.free_when_told, "alert", "")) == 0) {
        struct json_object *step = trace.free_when_told;
        trace.free_when_told = NULL;
        play_free(step);
        json_object_put(step);
    }
}

struct wanted_transition {
    const netdata_health_recorded_t *seen;
    int64_t number;
};

static void find_transition(void *context, const netdata_health_entry_t *entry) {
    struct wanted_transition *wanted = context;
    if(wanted->number < 0 && entry->global_id == wanted->seen->global_id &&
       memcmp(entry->transition, wanted->seen->transition, sizeof(entry->transition)) == 0)
        wanted->number = entry_number(entry->number);
}

// The entry of the log with the transition that the readers of an alert are told about, -1 for none.
static int64_t published_transition(RRDHOST *host, const netdata_health_recorded_t *seen) {
    struct wanted_transition wanted = { .seen = seen, .number = -1 };
    netdata_health_test_log(host->health_engine, find_transition, &wanted);
    return wanted.number;
}

static void write_changed_state(void *data, const netdata_health_whole_alert_t *alert) {
    struct trace_node *tn = data;
    size_t node = tn - trace.node;
    size_t n = alert_number(alert->number) - first_number(node);

    if(n >= tn->alerts) {
        size_t alerts = MAX(n + 1, tn->alerts * 2);
        tn->alert = reallocz(tn->alert, alerts * sizeof(*tn->alert));
        memset(&tn->alert[tn->alerts], 0, (alerts - tn->alerts) * sizeof(*tn->alert));
        tn->alerts = alerts;
    }

    const netdata_health_alert_state_t *seen = &alert->state;
    struct trace_alert *old = &tn->alert[n];
    struct trace_alert now = {
        .written = true,
        .pass = trace.passes,
        .status = seen->status,
        .old_status = seen->old_status,
        .value = seen->value,
        .old_value = seen->old_value,
        .change_value = seen->changed_value,
        .updated = seen->updated,
        .next = seen->next,
        .change = seen->changed,
        .delay_until = seen->delay_until,
        .last_repeat = seen->last_repeat,
        .after = seen->after,
        .before = seen->before,
        .delay_up = seen->delay_up,
        .delay_down = seen->delay_down,
        .delay_last = seen->last_delay,
        .repeats = seen->repeats,
        .flags = seen->flags,
        .transition = old->transition,
        .transition_at = alert->last.global_id,
        .summary = health_string_of(alert->summary),
        .info = health_string_of(alert->info),
    };
    // later the log may not have it any more
    if(!old->written || now.transition_at != old->transition_at)
        now.transition = published_transition(tn->host, &alert->last);

    bool all = !old->written, begun = false;

#define BEGIN_STATE() do { if(!begun) { begun = true; out_begin("state"); out_int("a", (int64_t)(n + node * NUMBERS_PER_NODE)); } } while(0)
#define STATE_INT(field) do { if(all || now.field != old->field) { BEGIN_STATE(); out_int(#field, now.field); } } while(0)
#define STATE_DOUBLE(field) \
    do { if(all || !same_double(now.field, old->field)) { BEGIN_STATE(); out_double(#field, now.field); } } while(0)
#define STATE_STATUS(field) \
    do { if(all || now.field != old->field) { BEGIN_STATE(); out_string(#field, netdata_health_status_name(now.field)); } } while(0)
#define STATE_STRING(field) \
    do { if(all || now.field != old->field) { BEGIN_STATE(); out_text(#field, string2str(now.field)); } } while(0)

    STATE_STATUS(status);
    STATE_STATUS(old_status);
    STATE_DOUBLE(value);
    STATE_DOUBLE(old_value);
    STATE_DOUBLE(change_value);
    STATE_INT(change);
    STATE_INT(updated);
    STATE_INT(next);
    STATE_INT(after);
    STATE_INT(before);
    STATE_INT(delay_until);
    STATE_INT(delay_up);
    STATE_INT(delay_down);
    STATE_INT(delay_last);
    STATE_INT(last_repeat);
    STATE_INT(repeats);
    STATE_INT(flags);
    STATE_INT(transition);
    STATE_STRING(summary);
    STATE_STRING(info);

#undef STATE_STRING
#undef STATE_STATUS
#undef STATE_DOUBLE
#undef STATE_INT
#undef BEGIN_STATE

    if(begun)
        out_end();

    string_freez(old->summary);
    string_freez(old->info);
    *old = now;
}

static void write_changed_states_of(size_t node) {
    struct trace_node *tn = &trace.node[node];
    if(!tn->host)
        return;

    netdata_health_test_alerts(tn->host->health_engine, write_changed_state, tn);

    for(size_t n = 0; n < tn->alerts; n++) {
        if(tn->alert[n].written && tn->alert[n].pass != trace.passes) {
            tn->alert[n].written = false;
            out_begin("gone");
            out_int("a", (int64_t)(n + node * NUMBERS_PER_NODE));
            out_end();
        }
    }

    netdata_health_counts_t counts = netdata_health_test_counts(tn->host->health_engine);
    if(memcmp(&counts, &tn->counts, sizeof(counts)) != 0) {
        tn->counts = counts;
        out_begin("counts");
        out_node(node);
        out_int("clear", counts.clear);
        out_int("warning", counts.warning);
        out_int("critical", counts.critical);
        out_int("undefined", counts.undefined);
        out_int("uninitialized", counts.uninitialized);
        out_end();
    }
}

// the alerts of each chart, as its readers find them
static void write_changed_lists(void) {
    CLEAN_BUFFER *names = buffer_create(0, NULL);

    for(size_t c = 0; c < trace.charts; c++) {
        struct trace_chart *tc = &trace.chart[c];
        if(!tc->st)
            continue;

        buffer_flush(names);
        buffer_strcat(names, tc->st->health ? "linked:" : "");
        CLEAN_HEALTH_ALERTS alerts = health_alerts_of_chart(tc->st);
        health_foreach_alert(alerts, alert) {
            buffer_strcat(names, " ");
            health_write_text(names, alert->name);
        }

        if(strcmp(buffer_tostring(names), tc->alerts ? tc->alerts : "") == 0)
            continue;

        freez(tc->alerts);
        tc->alerts = strdupz(buffer_tostring(names));
        out_begin("alerts");
        out_int("c", (int64_t)c);
        out_text("names", tc->alerts);
        out_end();
    }
}

static void write_changed_states(void) {
    trace.passes++;
    for(size_t node = 0; node < trace.nodes; node++)
        write_changed_states_of(node);

    write_changed_lists();
}

// ----------------------------------------------------------------------------
// playing the scenario

static struct json_object *member(struct json_object *step, const char *key) {
    struct json_object *value = NULL;
    return json_object_object_get_ex(step, key, &value) ? value : NULL;
}

static const char *member_text(struct json_object *step, const char *key, const char *fallback) {
    struct json_object *value = member(step, key);
    return value ? json_object_get_string(value) : fallback;
}

static int64_t member_int(struct json_object *step, const char *key, int64_t fallback) {
    struct json_object *value = member(step, key);
    return value ? json_object_get_int64(value) : fallback;
}

#define scenario_fatal(fmt, ...) fatal("HEALTH TRACE: %s/scenario.jsonl:%zu: " fmt, trace.directory, trace.line, ##__VA_ARGS__)

static struct json_object *read_step(void) {
    static char *text = NULL;
    static size_t size = 0;

    while(getline(&text, &size, trace.scenario) > 0) {
        trace.line++;
        if(*text == '\n' || *text == '#')
            continue;

        struct json_object *step = json_tokener_parse(text);
        if(!step || !json_object_is_type(step, json_type_object) || !member(step, "do"))
            scenario_fatal("not a JSON object with a member 'do'");

        return step;
    }

    return NULL;
}

static void set_clock(usec_t realtime_ut, usec_t monotonic_ut) {
    trace.realtime_ut = realtime_ut;
    trace.monotonic_ut = monotonic_ut;
    // each reading moves the clock on, so a second that comes again starts where it was not yet
    test_clock_set(realtime_ut + trace.set_back * 10 * USEC_PER_MS, monotonic_ut);
}

static size_t find_node(const char *name) {
    for(size_t i = 0; i < trace.nodes; i++)
        if(trace.node[i].host && (!name || strcmp(rrdhost_hostname(trace.node[i].host), name) == 0))
            return i;

    scenario_fatal("unknown node '%s'", name);
}

// a chart of another node than the first is "node:chart"
static size_t find_chart(const char *id) {
    if(id) {
        const char *colon = strchr(id, ':');
        CLEAN_CHAR_P *name = colon ? strndupz(id, colon - id) : NULL;
        RRDHOST *host = trace.node[find_node(name)].host;
        for(size_t c = 0; c < trace.charts; c++)
            if(trace.chart[c].st && trace.chart[c].st->rrdhost == host &&
               strcmp(rrdset_id(trace.chart[c].st), colon ? colon + 1 : id) == 0)
                return c;
    }

    scenario_fatal("unknown chart '%s'", id ? id : "");
}

static struct trace_dimension *find_dimension(struct trace_chart *tc, const char *id) {
    for(size_t d = 0; d < tc->dimensions; d++)
        if(strcmp(rrddim_id(tc->dimension[d].rd), id) == 0)
            return &tc->dimension[d];

    scenario_fatal("unknown dimension '%s' of chart '%s'", id, rrdset_id(tc->st));
}

static RRDLABELS *labels_from_json(struct json_object *members) {
    RRDLABELS *labels = rrdlabels_create();
    if(members) {
        json_object_object_foreach(members, name, value)
            rrdlabels_add(labels, name, json_object_get_string(value), RRDLABEL_SRC_AUTO);
    }
    return labels;
}

static void play_host_labels(struct json_object *step) {
    RRDHOST *host = trace.node[find_node(member_text(step, "node", NULL))].host;
    RRDLABELS *labels = labels_from_json(member(step, "labels"));
    rrdlabels_migrate_to_these(host->rrdlabels, labels);
    rrdlabels_destroy(labels);
    netdata_health_host_relabeled(host->health_engine);
    write_host(host);
}

// where the node is, as it says when it connects
static void play_timezone(struct json_object *step) {
    rrdhost_update_timezone(trace.node[find_node(member_text(step, "node", NULL))].host, member_text(step, "name", "UTC"),
                            member_text(step, "short", "UTC"), (int32_t)member_int(step, "offset", 0));
}

// a virtual node, which counts as online without a connection
static void play_node(struct json_object *step) {
    if(trace.nodes == _countof(trace.node))
        scenario_fatal("too many nodes");

    const char *name = member_text(step, "node", "");
    char guid[UUID_STR_LEN];
    snprintfz(guid, sizeof(guid), "00000000-0000-4000-8000-%012zu", trace.nodes);
    struct rrdhost_system_info *info = rrdhost_system_info_create();
    RRDHOST *host = rrdhost_find_or_create(
        name, name, guid, "linux", "UTC", "UTC", 0, "netdata", "v1", 1, default_rrd_history_entries, RRD_DB_MODE_RAM,
        false, NULL, NULL, NULL, false, 0, 0, info, false);
    rrdhost_system_info_free(info);
    if(!host)
        scenario_fatal("cannot make node '%s'", name);

    object_state_activate_if_not_activated(&host->state_id);
    netdata_health_switch_host(host->health_engine, true);
    rrdhost_flag_set(host, RRDHOST_FLAG_VIRTUAL_HOST | RRDHOST_FLAG_COLLECTOR_ONLINE);

    trace.node[trace.nodes++] = (struct trace_node){ .host = host, .name = strdupz(name) };
    rrdhost_pin_release(host);
    play_host_labels(step);
}

static void end_connection(struct trace_node *tn) {
    rrdhost_clear_receiver(tn->receiver, STREAM_HANDSHAKE_DISCONNECT_SIGNALED_TO_STOP);
    freez(tn->receiver);
    tn->receiver = NULL;
}

// A child connects, for the first time or again: what its receiver does before the first line, with what stream.conf says about it.
static void play_connect(struct json_object *step) {
    const char *name = member_text(step, "node", "");
    size_t node = 0;
    while(node < trace.nodes && (!trace.node[node].name || strcmp(trace.node[node].name, name) != 0))
        node++;
    if(node == _countof(trace.node))
        scenario_fatal("too many nodes");
    struct trace_node *tn = &trace.node[node];
    bool takes_over = member_int(step, "takes_over", 0), is_refused = member_int(step, "refused", 0);
    if(!!tn->receiver != takes_over)
        scenario_fatal("'%s' is %s", name, takes_over ? "not connected" : "connected");

    char guid[UUID_STR_LEN];
    snprintfz(guid, sizeof(guid), "00000000-0000-4000-8000-%012zu", node);
    stream_conf_load();
    struct receiver_state *rpt = callocz(1, sizeof(*rpt));
    rpt->sock.fd = -1;
    rpt->hostname = rpt->machine_guid = rpt->remote_ip = rpt->remote_port = "";
    rpt->config.update_every = 1;
    stream_conf_receiver_config(rpt, &rpt->config, "health-trace", guid);

    struct rrdhost_system_info *info = rrdhost_system_info_create();
    rrdhost_system_info_hops_set(info, 1);
    RRDHOST *host = rrdhost_find_or_create(
        name, name, guid, "linux", "UTC", "UTC", 0, "netdata", "v1", 1, rpt->config.history, RRD_DB_MODE_RAM,
        false, NULL, NULL, NULL, false, 0, 0, info, false);
    rrdhost_system_info_free(info);
    if(!host)
        scenario_fatal("'%s' cannot connect", name);
    if(takes_over)
        end_connection(tn);
    if(is_refused)
        rrdhost_flag_set(host, RRDHOST_FLAG_OBSOLETE_ALL_IN_PROGRESS);
    if(rrdhost_set_receiver(host, rpt) != (is_refused ? RRDHOST_SET_RECEIVER_CLEANUP_BUSY : RRDHOST_SET_RECEIVER_OK))
        scenario_fatal("'%s' cannot connect", name);
    rrdhost_flag_clear(host, RRDHOST_FLAG_OBSOLETE_ALL_IN_PROGRESS);
    rrdhost_pin_release(host);
    if(is_refused) {
        freez(rpt);
        return;
    }

    if(node == trace.nodes) {
        trace.nodes++;
        tn->name = strdupz(name);
    }
    tn->host = host;
    tn->receiver = rpt;
    play_host_labels(step);
}

// the connection ends: that of a child, or as it were that of the first node, which stays online
static void play_disconnect(struct json_object *step) {
    const char *name = member_text(step, "node", NULL);
    if(name) {
        struct trace_node *tn = &trace.node[find_node(name)];
        if(!tn->receiver)
            scenario_fatal("'%s' is not connected", name);
        end_connection(tn);
    }
    else
        health_rust_disconnected(localhost);

    out_begin("disconnected");
    if(name)
        out_text("node", name);
    out_int("now", now_realtime_sec());
    out_end();
}

static void forget_chart(struct trace_chart *tc) {
    freez(tc->id);
    freez(tc->dimension);
    freez(tc->context);
    freez(tc->alerts);
    *tc = (struct trace_chart){ 0 };
}

// Nodes and charts that others freed meanwhile, as the metadata thread does it with those that are away for long.
static void forget_what_is_gone(void) {
    for(size_t node = 0; node < trace.nodes; node++) {
        char guid[UUID_STR_LEN];
        snprintfz(guid, sizeof(guid), "00000000-0000-4000-8000-%012zu", node);
        struct trace_node *tn = &trace.node[node];
        if(node && tn->host && rrdhost_find_by_guid(guid) != tn->host) {
            tn->host = NULL;
            tn->alerts = 0;
            freez(tn->alert);
            tn->alert = NULL;
            out_begin("gone_node");
            out_text("node", tn->name);
            out_end();
        }
    }

    for(size_t c = 0; c < trace.charts; c++) {
        struct trace_chart *tc = &trace.chart[c];
        RRDHOST *host = trace.node[tc->node].host;
        if(tc->st && (!host || rrdset_find(host, tc->id, true) != tc->st))
            forget_chart(tc);
    }
}

// the metadata thread saves what waits
static void play_metasync(void) {
    if(!trace.has_metasync)
        scenario_fatal("this run has no metadata thread");

    out_begin("metasync");
    out_int("now", now_realtime_sec());
    out_end();
    metadata_scan_for_scenario();
    forget_what_is_gone();
}

// as "netdatacli remove-stale-node" does it with a node that is offline
static void play_remove_node(struct json_object *step) {
    RRDHOST *host = trace.node[find_node(member_text(step, "node", NULL))].host;
    if(!rw_spinlock_trywrite_lock(&host->metadata_lifetime_lock))
        scenario_fatal("the node is in use");
    rrdhost_free___consume_metadata_lifetime_writelock(host);
    forget_what_is_gone();
}

// as the service thread does it with a node that is offline for long: it keeps nothing but its history
static void play_archive(struct json_object *step) {
    RRDHOST *host = trace.node[find_node(member_text(step, "node", NULL))].host;
    rrd_wrlock();
    rrdhost_cleanup_data_collection_and_health(host);
    rrd_wrunlock();
    forget_what_is_gone();
}

static void run_sql_in(sqlite3 *db, const char *sql) {
    char *error = NULL;
    if(sqlite3_exec(db, sql, NULL, NULL, &error) != SQLITE_OK)
        scenario_fatal("%s: %s", sql, error);
}

static void run_sql(const char *sql) {
    run_sql_in(db_meta, sql);
}

// the database of alerts.d has another connection of its own, as in the Agent
static void run_sql_in_alerts_d(const char *sql) {
    char filename[FILENAME_MAX + 1];
    snprintfz(filename, FILENAME_MAX, "%s/alerts.db", netdata_configured_cache_dir);

    sqlite3 *db = NULL;
    if(sqlite3_open_v2(filename, &db, SQLITE_OPEN_READWRITE, NULL) != SQLITE_OK)
        scenario_fatal("cannot open %s", filename);
    sqlite3_busy_timeout(db, 1000);
    run_sql_in(db, sql);
    sqlite3_close(db);
}

static int64_t pages_of_database(void) {
    sqlite3_stmt *res = NULL;
    if(sqlite3_prepare_v2(db_meta, "PRAGMA page_count", -1, &res, NULL) != SQLITE_OK || sqlite3_step(res) != SQLITE_ROW)
        fatal("HEALTH TRACE: cannot read the size of the database: %s", sqlite3_errmsg(db_meta));
    int64_t pages = sqlite3_column_int64(res, 0);
    sqlite3_finalize(res);
    return pages;
}

// What the database refuses from now on: "writes", "growth" as on a full disk, or nothing. Or SQL to run in it.
static void play_database(struct json_object *step) {
    const char *own = member_text(step, "sql", NULL);
    if(own) {
        if(strcmp(member_text(step, "in", ""), "alerts.d") == 0)
            run_sql_in_alerts_d(own);
        else
            run_sql(own);
        return;
    }

    const char *refuses = member_text(step, "refuses", "");
    char sql[100];
    snprintfz(sql, sizeof(sql), "PRAGMA max_page_count = %" PRId64,
              strcmp(refuses, "growth") == 0 ? pages_of_database() : (int64_t)INT32_MAX - 1);
    run_sql(sql);
    run_sql(strcmp(refuses, "writes") == 0 ? "PRAGMA query_only = 1" : "PRAGMA query_only = 0");
}

static void write_entry_in_memory(void *context __maybe_unused, const netdata_health_entry_t *entry) {
    out_begin("in_memory");
    out_int("e", entry_number(entry->number));
    out_int("a", alert_number(entry->alert));
    out_string("status", netdata_health_status_name(entry->status));
    out_int("when", entry->when);
    if(entry->replaced_by)
        out_int("replaced_by", entry_number(entry->replaced_by));
    out_int("flags", entry->flags);
    out_end();
}

// the entries that are in memory, newest first, and the rows of the tables
static void play_log(void) {
    out_begin("log");
    out_int("now", now_realtime_sec());
    out_end();

    for(size_t node = 0; node < trace.nodes; node++) {
        RRDHOST *host = trace.node[node].host;
        if(!host)
            continue;

        netdata_health_test_log(host->health_engine, write_entry_in_memory, NULL);
    }

    write_saved_entries();
    out_begin("log_ends");
    out_end();
}

static void play_chart(struct json_object *step) {
    char type[RRD_ID_LENGTH_MAX + 1];
    strncpyz(type, member_text(step, "id", ""), sizeof(type) - 1);
    char *id = strchr(type, '.');
    if(!id)
        scenario_fatal("a chart needs an id with a dot");
    *id++ = '\0';

    RRDSET *st = rrdset_create(
        trace.node[find_node(member_text(step, "node", NULL))].host, type, id, member_text(step, "name", NULL), member_text(step, "family", "family"),
        member_text(step, "context", NULL), "title", member_text(step, "units", "units"),
        "health-trace", member_text(step, "module", NULL), 1, (int)member_int(step, "every", 1), RRDSET_TYPE_LINE);

    RRDLABELS *labels = labels_from_json(member(step, "labels"));
    rrdset_update_rrdlabels(st, labels);
    rrdlabels_destroy(labels);

    int64_t c = chart_number(st);
    if(c < 0) {
        c = (int64_t)trace.charts++;
        trace.chart = reallocz(trace.chart, trace.charts * sizeof(*trace.chart));
        trace.chart[c] = (struct trace_chart){ .st = st, .id = strdupz(rrdset_id(st)), .node = node_number(st->rrdhost) };

        struct json_object *dims = member(step, "dims");
        size_t used = dims ? json_object_array_length(dims) : 0;
        trace.chart[c].dimensions = used;
        trace.chart[c].dimension = callocz(used ? used : 1, sizeof(struct trace_dimension));
        for(size_t d = 0; d < used; d++) {
            struct json_object *dim = json_object_array_get_idx(dims, d);
            trace.chart[c].dimension[d].rd = rrddim_add(
                st, member_text(dim, "id", ""), member_text(dim, "name", NULL),
                (collected_number)member_int(dim, "mul", 1), (collected_number)member_int(dim, "div", 1),
                rrd_algorithm_id(member_text(dim, "algo", "absolute")));
        }
    }

    write_chart((size_t)c);
}

// as a collector does it that does not ask for a new look at the alerts of the chart
static void play_label(struct json_object *step) {
    size_t c = find_chart(member_text(step, "chart", NULL));
    RRDSET *st = trace.chart[c].st;
    rrdlabels_add(st->rrdlabels, member_text(step, "name", ""), member_text(step, "value", ""), RRDLABEL_SRC_AUTO);
    write_chart(c);
}

// as the service thread does it with a chart that is obsolete for long
static void play_free(struct json_object *step) {
    size_t c = find_chart(member_text(step, "chart", NULL));
    struct trace_chart *tc = &trace.chart[c];
    RRDHOST *host = tc->st->rrdhost;
    rrdset_flag_set(tc->st, RRDSET_FLAG_OBSOLETE);
    rrdset_free(tc->st);
    dictionary_garbage_collect(host->rrdset_root_index_name);
    dictionary_garbage_collect(host->rrdset_root_index);
    forget_chart(tc);

    out_begin("freed");
    out_int("c", (int64_t)c);
    out_int("now", now_realtime_sec());
    out_end();
}

// Somebody uses a chart, as a query does: when it is deleted now, it stays in memory until the step let_go.
static void play_hold(struct json_object *step) {
    if(trace.held)
        scenario_fatal("a chart is held already");

    trace.host_of_held = trace.chart[find_chart(member_text(step, "chart", NULL))].st->rrdhost;
    const char *id = member_text(step, "chart", ""), *colon = strchr(id, ':');
    trace.held = rrdset_acquire(trace.host_of_held, colon ? colon + 1 : id);
}

static void play_let_go(void) {
    if(!trace.held)
        scenario_fatal("no chart is held");

    rrdset_acquired_release(trace.held);
    trace.held = NULL;
    dictionary_garbage_collect(trace.host_of_held->rrdset_root_index_name);
    dictionary_garbage_collect(trace.host_of_held->rrdset_root_index);
}

// a user switches an alert off or on in the dashboard
static void play_switch(struct json_object *step) {
    const char *name = member_text(step, "alert", "");
    bool on = json_object_get_boolean(member(step, "on"));

    char id[FILENAME_MAX + 1];
    snprintfz(id, FILENAME_MAX, "health:alert:prototype:%s", name);
    CLEAN_BUFFER *result = buffer_create(0, NULL);
    int code = dyncfg_health_cb("health-trace", id, on ? DYNCFG_CMD_ENABLE : DYNCFG_CMD_DISABLE, NULL, NULL,
                                NULL, NULL, result, HTTP_ACCESS_ALL, "health-trace", NULL);

    out_begin("switched");
    out_text("alert", name);
    // refused for an alert that does not exist, or has no rule to switch on
    if(DYNCFG_RESP_SUCCESS(code))
        out_int("on", on);
    out_int("now", now_realtime_sec());
    out_end();
}

static void play_variable(struct json_object *step) {
    const char *name = member_text(step, "name", ""), *chart = member_text(step, "chart", NULL);
    NETDATA_DOUBLE value = json_object_get_double(member(step, "value"));

    out_begin("setvar");

    if(chart) {
        size_t c = find_chart(chart);
        RRDSET *st = trace.chart[c].st;
        const RRDVAR_ACQUIRED *rva = rrdvar_chart_variable_add_and_acquire(st, name);
        rrdvar_chart_variable_set(st, rva, value);
        rrdvar_chart_variable_release(st, rva);
        out_int("c", (int64_t)c);
    }
    else {
        size_t node = find_node(member_text(step, "node", NULL));
        RRDHOST *host = trace.node[node].host;
        const RRDVAR_ACQUIRED *rva = rrdvar_host_variable_add_and_acquire(host, name);
        rrdvar_host_variable_set(host, rva, value);
        rrdvar_host_variable_release(host, rva);
        out_node(node);
    }

    out_text("name", name);
    out_double("v", value);
    out_end();
}

// what users have to know to silence alerts
#define API_TOKEN "health-trace"

static void set_api_token(void) {
    if(!api_secret)
        api_secret = strdupz(API_TOKEN);
}

// the query of an API call to /api/v1/manage/health, as a user sends it
static void play_silence(struct json_object *step) {
    const char *query = member_text(step, "query", "");
    char *url = strdupz(query);

    set_api_token();

    struct web_client *w = callocz(1, sizeof(*w));
    w->response.data = buffer_create(0, NULL);
    w->auth_bearer_token = api_secret;
    if(api_v1_manage_health(w, url) != HTTP_RESP_OK)
        scenario_fatal("the silencers API refused '%s'", query);
    buffer_free(w->response.data);
    freez(w);
    freez(url);

    out_begin("silence");
    out_text("query", query);
    out_end();
}

// ----------------------------------------------------------------------------
// Netdata Cloud

bool health_trace_is_cloud_online(void) {
    return __atomic_load_n(&trace.cloud_online, __ATOMIC_ACQUIRE);
}

static void set_cloud_online(bool is_online) {
    __atomic_store_n(&trace.cloud_online, is_online, __ATOMIC_RELEASE);
}

static void crash(void);

// what a step wants for the next message: 0 to take it
static int error_of_message(void) {
    if(!trace.at_message.what || strcmp(trace.at_message.what, "refuse") != 0 || trace.at_message.after > 0)
        return 0;

    if(--trace.at_message.times <= 0)
        trace.at_message.what = NULL;
    return trace.at_message.is_too_big ? MQTT_WSS_ERR_MSG_TOO_BIG : MQTT_WSS_ERR_CANT_DO;
}

int health_trace_to_cloud(const char *name, char *message, size_t size) {
    if(!health_trace_is_cloud_online()) {
        freez(message);
        return MQTT_WSS_ERR_CONN_DROP;
    }

    int error = error_of_message();

    out_begin(error ? "cloud_refused" : "cloud");
    out_int("now", now_realtime_sec());
    out_text("name", name);
    if(error)
        out_int("error", error);
    else {
        out_key("hex");
        buffer_putc(trace.wb, '"');
        for(size_t i = 0; i < size; i++)
            buffer_sprintf(trace.wb, "%02x", (unsigned char)message[i]);
        buffer_putc(trace.wb, '"');
    }
    out_end();
    freez(message);

    if(!error && trace.at_message.what && trace.at_message.after > 0 && --trace.at_message.after == 0) {
        // the message is out, and the Agent has not noted that yet
        if(strcmp(trace.at_message.what, "crash") == 0)
            crash();
        if(strcmp(trace.at_message.what, "offline") == 0) {
            set_cloud_online(false);
            trace.at_message.what = NULL;
        }
    }
    // the other threads go on while a message is on its way
    health_trace_pause();
    return error;
}

static void push_to_cloud(void) {
    if(health_trace_is_cloud_online() && !trace.has_threads && !trace.holds_push)
        netdata_health_tell_cloud();
}

// The ids that Cloud gives to the nodes: that of the first one is another in each run, and a scenario writes FIRST_NODE for it.
#define CLAIM_ID_OF_AGENT "00000000-0000-4000-9000-000000000000"
#define FIRST_NODE "ff000000-0000-4000-8000-000000000000"

static void node_id_of(RRDHOST *host, nd_uuid_t id) {
    uuid_copy(id, host->host_id.uuid);
    id[0] ^= 0xff;
}

// the parts of a message of Protocol Buffers; what has its default is left out
static void put_varint(BUFFER *message, uint64_t n) {
    for(; n > 127; n >>= 7)
        buffer_putc(message, (char)(n | 128));
    buffer_putc(message, (char)n);
}

static void put_number(BUFFER *message, unsigned field, uint64_t n) {
    if(!n)
        return;
    put_varint(message, field << 3);
    put_varint(message, n);
}

static void put_text(BUFFER *message, unsigned field, const char *text) {
    put_varint(message, field << 3 | 2);
    put_varint(message, strlen(text));
    buffer_strcat(message, text);
}

static void take_from_cloud(const char *name, BUFFER *message) {
    aclk_handle_new_cloud_msg(name, buffer_tostring(message), buffer_strlen(message), "");
}

// Cloud asks for each configuration when it sees the first alert that has it: here at once for all that there are
static void ask_for_configs(void) {
    sqlite3_stmt *res = NULL;
    if(sqlite3_prepare_v2(db_meta, "SELECT hash_id FROM alert_hash", -1, &res, NULL) != SQLITE_OK)
        fatal("HEALTH TRACE: cannot read the configurations: %s", sqlite3_errmsg(db_meta));

    while(sqlite3_step(res) == SQLITE_ROW) {
        char hash[UUID_STR_LEN];
        uuid_unparse_lower(*(const nd_uuid_t *)sqlite3_column_blob(res, 0), hash);
        CLEAN_BUFFER *message = buffer_create(0, NULL);
        put_text(message, 1, hash);
        take_from_cloud("SendAlarmConfiguration", message);
    }
    sqlite3_finalize(res);
}

// a message of Cloud as it is, with the id of the first node put into it
static void play_message(struct json_object *step) {
    CLEAN_BUFFER *message = buffer_create(0, NULL);
    const char *hex = member_text(step, "hex", "");
    for(unsigned byte; sscanf(hex, "%2x", &byte) == 1; hex += 2)
        buffer_putc(message, (char)byte);

    nd_uuid_t node;
    node_id_of(localhost, node);
    char id[UUID_STR_LEN], *bytes = (char *)buffer_tostring(message);
    uuid_unparse_lower(node, id);
    for(size_t i = 0; i + strlen(id) <= buffer_strlen(message); i++)
        if(memcmp(&bytes[i], FIRST_NODE, strlen(id)) == 0)
            memcpy(&bytes[i], id, strlen(id));

    take_from_cloud(member_text(step, "name", ""), message);
}

// what `netdatacli aclk-state json` says
static void write_state(void) {
    CLEAN_CHAR_P *state = aclk_state_json();
    out_begin("cloud_state");
    out_text("answer", state);
    out_end();
}

struct asked_message {
    const char *name;
    BUFFER *message;
    struct asked_message *before;
};

bool health_trace_ask_later(const char *name, netdata_health_bytes_t message) {
    if(!trace.is_busy)
        return false;

    struct asked_message *later = callocz(1, sizeof(*later));
    later->name = name;
    later->message = buffer_create(message.len, NULL);
    buffer_memcat(later->message, message.data, message.len);
    later->before = trace.asked_later;
    trace.asked_later = later;

    out_begin("cloud_later");
    out_text("name", name);
    out_end();
    return true;
}

static void ask_now(struct asked_message *later) {
    if(!later)
        return;

    ask_now(later->before);
    take_from_cloud(later->name, later->message);
    buffer_free(later->message);
    freez(later);
}

// Somebody tries to remove the nodes, until they stay after all.
static void play_busy(bool is_busy) {
    if(is_busy == trace.is_busy)
        return;

    trace.is_busy = is_busy;
    for(size_t i = 0; i < trace.nodes; i++) {
        if(is_busy)
            rw_spinlock_write_lock(&trace.node[i].host->metadata_lifetime_lock);
        else
            rw_spinlock_write_unlock(&trace.node[i].host->metadata_lifetime_lock);
    }
    if(!is_busy) {
        struct asked_message *later = trace.asked_later;
        trace.asked_later = NULL;
        ask_now(later);
    }
}

void health_trace_pause(void) {
    if(__atomic_load_n(&trace.has_threads, __ATOMIC_ACQUIRE))
        sleep_usec(USEC_PER_MS / 2);
}

// events that should have gone on to Cloud, or to the next queue, some seconds ago
static int64_t count_late(void) {
    sqlite3_stmt *res = NULL;
    const char *sql = "SELECT (SELECT COUNT(*) FROM alert_queue WHERE date_scheduled < unixepoch() - 3) + "
                      "(SELECT COUNT(*) FROM aclk_queue WHERE date_created < unixepoch() - 3)";
    if(sqlite3_prepare_v2(db_meta, sql, -1, &res, NULL) != SQLITE_OK || sqlite3_step(res) != SQLITE_ROW)
        fatal("HEALTH TRACE: cannot read the queues: %s", sqlite3_errmsg(db_meta));

    int64_t count = sqlite3_column_int64(res, 0);
    sqlite3_finalize(res);
    return count;
}

static void write_late(void) {
    int64_t count = count_late();
    // the push does not go by the test clock, and is slow while the disk is busy
    for(size_t tries = 0; count && trace.has_threads && tries < 200; tries++) {
        sleep_usec(10 * USEC_PER_MS);
        count = count_late();
    }
    out_begin("cloud_late");
    out_int("now", now_realtime_sec());
    out_int("events", count);
    out_end();
}

static void push_again_and_again(void *data __maybe_unused) {
    while(__atomic_load_n(&trace.has_threads, __ATOMIC_ACQUIRE)) {
        if(health_trace_is_cloud_online())
            netdata_health_tell_cloud();
        // a reading moves the test clock a little: not so often that it comes to the next second
        sleep_usec(USEC_PER_MS / 2);
    }
}

#ifdef ENABLE_PROMQL
static void evaluate_again_and_again(void *data __maybe_unused) {
    while(__atomic_load_n(&trace.has_threads, __ATOMIC_ACQUIRE)) {
        netdata_alerts_tick();
        sleep_usec(USEC_PER_MS);
    }
}
#endif

// The push to Cloud, and the rules of alerts.d, in threads of their own. They do not wait for the test clock, so no two runs are the same.
static void run_threads(bool run) {
    if(run == trace.has_threads)
        return;

    __atomic_store_n(&trace.has_threads, run, __ATOMIC_RELEASE);
    if(!run) {
        for(size_t i = 0; i < _countof(trace.thread); i++)
            nd_thread_join(trace.thread[i]);
        return;
    }

    trace.thread[0] = nd_thread_create("PUSH", NETDATA_THREAD_OPTION_DONT_LOG | NETDATA_THREAD_OPTION_MANUAL_JOIN, push_again_and_again, NULL);
#ifdef ENABLE_PROMQL
    trace.thread[1] = nd_thread_create("RULES", NETDATA_THREAD_OPTION_DONT_LOG | NETDATA_THREAD_OPTION_MANUAL_JOIN, evaluate_again_and_again, NULL);
#endif
}

// What Cloud does with the Agent, for all nodes. `versions` are those that Cloud has, by node: without them, as the Agent.
static void play_cloud(struct json_object *step) {
    const char *what = member_text(step, "what", "");
    struct json_object *versions = member(step, "versions");

    if(strcmp(what, "know") == 0 && !claim_id_set_str(CLAIM_ID_OF_AGENT))
        scenario_fatal("cannot claim");
    else if(strcmp(what, "online") == 0)
        set_cloud_online(true);
    else if(strcmp(what, "offline") == 0 && !member(step, "after"))
        set_cloud_online(false);
    else if(strcmp(what, "offline") == 0 || strcmp(what, "refuse") == 0 || strcmp(what, "crash") == 0) {
        trace.at_message.what = *what == 'o' ? "offline" : *what == 'r' ? "refuse" : "crash";
        trace.at_message.after = member_int(step, "after", 0);
        trace.at_message.times = member_int(step, "times", 1);
        trace.at_message.is_too_big = member_int(step, "too_big", 0);
        if(!trace.at_message.after && trace.at_message.times <= 0)
            trace.at_message.what = NULL;
    }
    else if(strcmp(what, "configs") == 0)
        ask_for_configs();
    else if(strcmp(what, "message") == 0)
        play_message(step);
    else if(strcmp(what, "state") == 0)
        write_state();
    else if(strcmp(what, "late") == 0)
        write_late();
    else if(strcmp(what, "hold") == 0)
        trace.holds_push = member_int(step, "on", 1);
    else if(strcmp(what, "busy") == 0)
        play_busy(member_int(step, "on", 1));
    else if(strcmp(what, "threads") == 0)
        run_threads(member_int(step, "on", 1));

    for(size_t i = 0; i < trace.nodes; i++) {
        RRDHOST *host = trace.node[i].host;
        if(!host)
            continue;

        nd_uuid_t node;
        node_id_of(host, node);
        char node_id[UUID_STR_LEN];
        uuid_unparse_lower(node, node_id);
        uint64_t own = netdata_health_cloud_version(host->health_engine);
        uint64_t asked = versions ? json_object_get_uint64(json_object_array_get_idx(versions, i)) : own;
        CLEAN_BUFFER *message = buffer_create(0, NULL);
        put_text(message, 1, node_id);

        if(strcmp(what, "know") == 0 && member_int(step, "only_ids", 0))
            uuid_copy(host->node_id.uuid, node);
        else if(strcmp(what, "know") == 0) {
            create_aclk_config(host, &host->host_id.uuid, &node);
            out_begin("cloud_node");
            out_text("node", rrdhost_hostname(host));
            out_text("guid", host->machine_guid);
            out_text("id", node_id);
            out_end();
        }
        else if(strcmp(what, "stream") == 0) {
            put_number(message, 5, asked);
            take_from_cloud("StartAlarmStreaming", message);
        }
        else if(strcmp(what, "check") == 0) {
            put_text(message, 2, CLAIM_ID_OF_AGENT);
            put_number(message, 3, asked);
            take_from_cloud("SendAlarmCheckpoint", message);
        }
        else if(strcmp(what, "snapshot") == 0) {
            put_text(message, 2, CLAIM_ID_OF_AGENT);
            put_text(message, 5, CLAIM_ID_OF_AGENT);
            take_from_cloud("SendAlarmSnapshot", message);
        }
        else if(strcmp(what, "version") == 0) {
            out_begin("cloud_version");
            out_int("now", now_realtime_sec());
            out_text("id", node_id);
            out_int("version", (int64_t)own);
            out_end();
        }
    }
}

// ----------------------------------------------------------------------------
// the API

// what the API answers now
struct client {
    int gone; // from which look at it on; 0 for never
    int looks;
    int held; // the most nodes that nobody could remove during a look
};

// there is no connection, which would make the configuration drop the request
static bool is_client_gone(struct web_client *w __maybe_unused, void *data) {
    struct client *client = data;
    if(!client->gone)
        return false;

    int held = 0;
    for(size_t i = 0; i < trace.nodes; i++) {
        RW_SPINLOCK *lock = &trace.node[i].host->metadata_lifetime_lock;
        if(rw_spinlock_trywrite_lock(lock))
            rw_spinlock_write_unlock(lock);
        else
            held++;
    }
    client->held = MAX(client->held, held);
    return ++client->looks >= client->gone;
}

// "anonymous": what the Agent gives to who is not signed in; "none": the same when it is protected with tokens
static void set_rights(struct web_client *w, const char *rights) {
    if(!rights)
        web_client_set_permissions(w, HTTP_ACCESS_ALL, HTTP_USER_ROLE_ADMIN, USER_AUTH_METHOD_GOD);
    else
        web_client_set_permissions(w, HTTP_ACCESS_NONE, HTTP_USER_ROLE_NONE, USER_AUTH_METHOD_NONE);
}

static struct web_client *ask(struct json_object *step, struct client *client, int *code) {
    CLEAN_CHAR_P *path = strdupz(member_text(step, "path", ""));
    static size_t memory = 0;
    struct web_client *w = web_client_create(&memory);
    w->interrupt.callback = is_client_gone;
    *client = (struct client){ .gone = member_int(step, "gone", 0) };
    w->interrupt.callback_data = client;
    w->mode = HTTP_REQUEST_MODE_GET;
    w->port_acl = w->acl = HTTP_ACL_ALL_FEATURES;
    set_rights(w, member_text(step, "rights", NULL));
    const char *token = member_text(step, "token", NULL);
    if(token) {
        set_api_token();
        w->auth_bearer_token = strdupz(token);
    }
    const char *query = member_text(step, "query", "");
    struct json_object *payload = member(step, "payload");
    if(payload) {
        w->mode = HTTP_REQUEST_MODE_POST;
        w->payload = buffer_create(0, NULL);
        // with the length: a request may have a zero byte
        const char *text = json_object_get_string(payload);
        buffer_memcat(w->payload, text, (size_t)json_object_get_string_len(payload));
        w->payload->content_type = CT_APPLICATION_JSON;
    }
    buffer_sprintf(w->url_as_received, "%s?%s", path, query);
    buffer_strcat(w->url_path_decoded, path);
    buffer_strcat(w->url_query_string_decoded, query);
    now_realtime_timeval(&w->timings.tv_in);
    *code = web_client_api_request_with_node_selection(localhost, w, path);
    return w;
}

// Each look at the clock takes slow_ms, until the answer is there. Returns when it began.
static usec_t slow_clock(struct json_object *step) {
    usec_t begin_ut = now_monotonic_usec();
    test_clock_set_step(1 + (usec_t)member_int(step, "slow_ms", 0) * USEC_PER_MS);
    return begin_ut;
}

static void normal_clock(struct json_object *step, usec_t begin_ut) {
    test_clock_set_step(1);
    if(member(step, "slow_ms"))
        test_clock_set(now_realtime_usec(), begin_ut);
}

static void play_get(struct json_object *step) {
    bool was_protected = netdata_bearer_protection_is_enabled();
    netdata_bearer_protection_set_enabled(strcmp(member_text(step, "rights", ""), "none") == 0);
    usec_t begin_ut = slow_clock(step);

    int code;
    struct client client;
    struct web_client *w = ask(step, &client, &code);

    normal_clock(step, begin_ut);
    netdata_bearer_protection_set_enabled(was_protected);

    out_begin("get");
    out_int("now", now_realtime_sec());
    out_text("path", member_text(step, "path", ""));
    out_text("query", member_text(step, "query", ""));
    out_int("code", code);
    out_text("type", content_type_id2string(w->response.data->content_type));
    if(w->response.data->expires) // else the web server decides
        out_int("expires_in", w->response.data->expires - now_realtime_sec());
    if(w->response.data->options & WB_CONTENT_NO_CACHEABLE)
        out_int("no_cache", 1);
    if(buffer_strlen(w->response.header))
        out_text("header", buffer_tostring(w->response.header));
    out_text("answer", buffer_tostring(w->response.data));
    if(client.gone) {
        out_int("looks", client.looks);
        out_int("held", client.held);
    }
    out_end();
    web_client_free(w);
}

// what a tool of the MCP server answers; the step has the members `name` and `arguments` of such a request
static void play_tool(struct json_object *step) {
    MCP_CLIENT *client = mcp_create_client(MCP_TRANSPORT_HTTP, NULL);
    mcp_client_prepare_response(client);
    usec_t begin_ut = slow_clock(step);
    MCP_RETURN_CODE code = mcp_tools_route(client, "call", step, 0);
    normal_clock(step, begin_ut);

    out_begin("tool");
    out_int("now", now_realtime_sec());
    out_text("name", member_text(step, "name", ""));
    struct json_object *arguments = member(step, "arguments");
    out_text("arguments", arguments ? json_object_to_json_string_ext(arguments, JSON_C_TO_STRING_PLAIN) : "");
    out_int("code", code);
    out_text("error", buffer_tostring(client->error));
    out_text("answer", client->result ? buffer_tostring(client->result) : "");
    out_end();
    mcp_free_client(client);
}

static void ask_again_and_again(void *first) {
    struct json_object *questions = member(trace.asked, "questions");
    size_t count = json_object_array_length(questions);

    // each has another place to begin, so that different questions meet
    for(size_t i = (size_t)first; !__atomic_load_n(&trace.stop_asking, __ATOMIC_ACQUIRE); i++) {
        int code;
        struct client client;
        web_client_free(ask(json_object_array_get_idx(questions, i % count), &client, &code));
        // each question moves the test clock a little: not so often that it comes to the next second
        sleep_usec(USEC_PER_MS / 2);
    }
}

// Threads that ask the API while the next steps are played, until a step without questions. Their answers are not looked at.
static void play_ask(struct json_object *step) {
    __atomic_store_n(&trace.stop_asking, true, __ATOMIC_RELEASE);
    for(size_t i = 0; trace.asked && i < _countof(trace.asking); i++)
        nd_thread_join(trace.asking[i]);
    json_object_put(trace.asked);
    trace.asked = NULL;

    if(!member(step, "questions"))
        return;

    trace.asked = json_object_get(step);
    __atomic_store_n(&trace.stop_asking, false, __ATOMIC_RELEASE);
    for(size_t i = 0; i < _countof(trace.asking); i++)
        trace.asking[i] = nd_thread_create("ASK", NETDATA_THREAD_OPTION_DONT_LOG | NETDATA_THREAD_OPTION_MANUAL_JOIN, ask_again_and_again, (void *)(i * 7));
}

// The memory of the process. Only the difference between two such steps says something: what repeats must not need more each time.
static void play_memory(void) {
    unsigned long long size = 0, resident = 0;
    mallocz_release_as_much_memory_to_the_system();
    FILE *fp = fopen("/proc/self/statm", "r");
    if(!fp || fscanf(fp, "%llu %llu", &size, &resident) != 2)
        scenario_fatal("cannot read the memory of the process");
    fclose(fp);

    // equal texts are in memory once, so one that is not released may need nothing more
    size_t users = 0;
    string_statistics(NULL, NULL, NULL, NULL, &users, NULL, NULL, NULL, NULL);

    out_begin("memory");
    out_int("bytes", (int64_t)(resident * (unsigned long long)sysconf(_SC_PAGESIZE)));
    out_int("users_of_texts", (int64_t)users);
    out_end();
}

// changes a file, or without a text deletes it; the engine sees that of an alert file at the next reload
static void play_file(struct json_object *step) {
    char filename[FILENAME_MAX + 1];
    snprintfz(filename, FILENAME_MAX, "%s/%s/%s", trace.directory,
              member_text(step, "in", "health.d"), member_text(step, "name", ""));

    const char *text = member_text(step, "text", NULL);
    if(!text) {
        if(remove(filename) != 0)
            scenario_fatal("cannot delete '%s'", filename);
        return;
    }

    FILE *fp = fopen(filename, "w");
    if(!fp || fputs(text, fp) == EOF || fclose(fp) != 0)
        scenario_fatal("cannot write '%s'", filename);
}

static void write_played(void *context __maybe_unused, const netdata_health_played_t *played) {
    if(!played->is_expression) {
        out_int("at", (int64_t)played->stopped_at);
        return;
    }

    out_health_bytes("source", played->source);
    out_health_bytes("printed", played->printed);
    if(played->has_value)
        out_double("v", played->value);
    out_health_bytes("log", played->log);
}

// parses, prints and evaluates an expression that belongs to no alert
static void play_expression(struct json_object *step) {
    struct json_object *constants = member(step, "constants"), *values = member(step, "values");

    out_begin("expression");
    out_text("text", member_text(step, "text", ""));
    if(constants) {
        out_key("constants");
        buffer_strcat(trace.wb, json_object_to_json_string_ext(constants, JSON_C_TO_STRING_PLAIN));
    }
    if(values) {
        out_key("values");
        buffer_strcat(trace.wb, json_object_to_json_string_ext(values, JSON_C_TO_STRING_PLAIN));
    }

    const char *text = json_object_to_json_string_ext(step, JSON_C_TO_STRING_PLAIN);
    netdata_health_test_expression((netdata_health_bytes_t){ .data = (const uint8_t *)text, .len = strlen(text) },
                                   write_played, NULL);
    out_end();
}

#ifdef ENABLE_PROMQL
static bool write_promql_answer(void *context __maybe_unused, netdata_promql_bytes_t text, const nd_agent_poll_t *poll __maybe_unused) {
    out_key("answer");
    buffer_memcat(trace.wb, text.data, text.len);
    return true;
}

// the queries of the last promql step, at this second and with the data that an alert sees now
static void ask_promql(void) {
    time_t now = now_realtime_sec();
    if(!trace.promql || now % member_int(trace.promql, "every", 1) != 0)
        return;

    struct json_object *queries = member(trace.promql, "queries");
    for(size_t i = 0; queries && i < json_object_array_length(queries); i++) {
        CLEAN_CHAR_P *query = url_encode(json_object_get_string(json_object_array_get_idx(queries, i)));
        CLEAN_BUFFER *url = buffer_create(1024, NULL);
        buffer_sprintf(url, "/api/v1/query?time=%lld&query=%s", (long long)now, query);

        const bool stop = false;
        const netdata_promql_request_t request = {
            .endpoint = NETDATA_PROMQL_ENDPOINT_QUERY, .method = NETDATA_PROMQL_METHOD_GET,
            .url = {(const uint8_t *)buffer_tostring(url), buffer_strlen(url)},
            .settings = {.lookback_ms = 5 * 60 * MSEC_PER_SEC, .subquery_step_ms = 60 * MSEC_PER_SEC},
            .tiers = nd_profile.storage_tiers, .timeout_us = UINT64_MAX, .stop = &stop,
        };
        const netdata_promql_response_t response = {.write = write_promql_answer};
        out_begin("promql");
        out_int("now", now);
        out_int("query", (int64_t)i);
        netdata_promql_respond(&request, &response);
        out_end();
    }
}
#endif

// The database of the run, in memory, to or from DIR/state.db: a later run that loads it continues as after a restart.
static bool copy_database(bool save) {
    char filename[FILENAME_MAX + 1];
    snprintfz(filename, FILENAME_MAX, "%s/state.db", trace.directory);

    sqlite3 *file = NULL;
    bool ok = sqlite3_open(filename, &file) == SQLITE_OK;
    if(ok) {
        sqlite3_backup *copy = sqlite3_backup_init(save ? file : db_meta, "main", save ? db_meta : file, "main");
        ok = copy && sqlite3_backup_step(copy, -1) == SQLITE_DONE;
        ok = sqlite3_backup_finish(copy) == SQLITE_OK && ok;
    }
    sqlite3_close(file);

    if(!ok)
        fprintf(stderr, "cannot %s %s\n", save ? "write" : "read", filename);
    return ok;
}

// the Agent ends without a word; what follows is for the run after it
static void crash(void) {
    if(trace.save)
        copy_database(true);
    fclose(trace.trace);
    _exit(0);
}

static void set_real(bool is_real) {
    if(is_real == trace.is_real)
        return;

    trace.is_real = is_real;
    test_clock_let_go(is_real);
    trace.monotonic_ut = now_monotonic_usec();
}

static void stop_agent(void *after_ms) {
    sleep_usec((usec_t)(uintptr_t)after_ms * USEC_PER_MS);
    exit_initiated_set(EXIT_REASON_SIGTERM);
}

// the Agent is told to end, after some real time
static void play_stop(struct json_object *step) {
    trace.stop = nd_thread_create("STOP", NETDATA_THREAD_OPTION_DONT_LOG | NETDATA_THREAD_OPTION_MANUAL_JOIN, stop_agent, (void *)(uintptr_t)member_int(step, "after_ms", 0));
}

#ifdef ENABLE_PROMQL
// as `netdatacli reload-alerts`
static void play_reload_alerts(void) {
    CLEAN_BUFFER *problems = buffer_create(0, NULL);
    alert_rules_load(problems);
    out_begin("reload_alerts");
    out_int("now", now_realtime_sec());
    out_text("problems", buffer_tostring(problems));
    out_end();
}
#endif

static void play_step(struct json_object *step) {
    const char *what = member_text(step, "do", "");

    if(strcmp(what, "run") == 0) {
        trace.run = json_object_get(step);
        trace.seconds_left = member_int(step, "n", 1);
        trace.second = 0;
        set_real(member_int(step, "real", 0));
    }
    else if(strcmp(what, "chart") == 0)
        play_chart(step);

    else if(strcmp(what, "node") == 0)
        play_node(step);

    else if(strcmp(what, "online") == 0) {
        RRDHOST *host = trace.node[find_node(member_text(step, "node", NULL))].host;
        if(member_int(step, "on", 1))
            rrdhost_flag_set(host, RRDHOST_FLAG_COLLECTOR_ONLINE);
        else
            rrdhost_flag_clear(host, RRDHOST_FLAG_COLLECTOR_ONLINE);
    }
    // what the database knows of a node is not read yet, as after a start
    else if(strcmp(what, "unread") == 0) {
        RRDHOST *host = trace.node[find_node(member_text(step, "node", NULL))].host;
        RRD_CONTEXT_LOAD_STATE state = member_int(step, "on", 1) ? RRD_CONTEXT_LOAD_LOADING : RRD_CONTEXT_LOAD_COMPLETE;
        __atomic_store_n(&host->rrdctx.initial_load, state, __ATOMIC_RELEASE);
    }
    else if(strcmp(what, "labels") == 0)
        play_host_labels(step);

    else if(strcmp(what, "variable") == 0)
        play_variable(step);

    else if(strcmp(what, "obsolete") == 0)
        rrdset_is_obsolete___safe_from_collector_thread(trace.chart[find_chart(member_text(step, "chart", NULL))].st);

    else if(strcmp(what, "label") == 0)
        play_label(step);

    else if(strcmp(what, "free") == 0)
        play_free(step);

    // the chart is deleted while the message of an alert is sent
    else if(strcmp(what, "free_when_told") == 0)
        trace.free_when_told = json_object_get(step);

    else if(strcmp(what, "switch") == 0)
        play_switch(step);

    else if(strcmp(what, "connect") == 0)
        play_connect(step);

    else if(strcmp(what, "disconnect") == 0)
        play_disconnect(step);

    else if(strcmp(what, "remove_node") == 0)
        play_remove_node(step);

    else if(strcmp(what, "archive") == 0)
        play_archive(step);

    else if(strcmp(what, "load_nodes") == 0)
        aclk_load_archived_hosts();

    else if(strcmp(what, "timezone") == 0)
        play_timezone(step);

    else if(strcmp(what, "metasync") == 0)
        play_metasync();

    else if(strcmp(what, "database") == 0)
        play_database(step);

    else if(strcmp(what, "log") == 0)
        play_log();

    // other work of the Agent makes health wait
    else if(strcmp(what, "busy") == 0) {
        if(json_object_get_boolean(member(step, "on")))
            stream_control_backfill_query_started();
        else
            stream_control_backfill_query_finished();
    }

    // steps while the message of an alert is sent
    else if(strcmp(what, "when_told") == 0)
        trace.when_told = json_object_get(step);

    else if(strcmp(what, "file") == 0)
        play_file(step);

    else if(strcmp(what, "expression") == 0)
        play_expression(step);

#ifdef ENABLE_PROMQL
    else if(strcmp(what, "promql") == 0) {
        json_object_put(trace.promql);
        trace.promql = json_object_get(step);
    }
    else if(strcmp(what, "reload_alerts") == 0)
        play_reload_alerts();
    else if(strcmp(what, "end_queries") == 0)
        promql_operations_shutdown();
#endif
    else if(strcmp(what, "reload") == 0) {
        out_begin("reload");
        out_int("now", now_realtime_sec());
        out_end();
        health_plugin_reload();
        write_rules();
    }
    else if(strcmp(what, "suspend") == 0) {
        int64_t seconds = member_int(step, "seconds", 0);
        if(seconds < 0)
            trace.set_back++;
        // each reading moves the test clock on, and this one never goes back
        set_clock(trace.realtime_ut + (usec_t)seconds * USEC_PER_SEC, now_monotonic_usec());
    }

    else if(strcmp(what, "crash") == 0)
        crash();
    else if(strcmp(what, "stop") == 0)
        play_stop(step);

    else if(strcmp(what, "silence") == 0)
        play_silence(step);

    else if(strcmp(what, "cloud") == 0)
        play_cloud(step);

    else if(strcmp(what, "get") == 0)
        play_get(step);

    else if(strcmp(what, "tool") == 0)
        play_tool(step);

    else if(strcmp(what, "ask") == 0)
        play_ask(step);

    else if(strcmp(what, "memory") == 0)
        play_memory();

    else if(strcmp(what, "hold") == 0)
        play_hold(step);

    else if(strcmp(what, "let_go") == 0)
        play_let_go();

    else
        scenario_fatal("unknown step '%s'", what);
}

static void collect(struct trace_chart *tc, struct json_object *values, time_t now) {
    int64_t sample = trace.second / tc->st->update_every;
    bool any = false;

    json_object_object_foreach(values, id, value) {
        if(json_object_is_type(value, json_type_array)) {
            size_t samples = json_object_array_length(value);
            if(!samples)
                scenario_fatal("no values for dimension '%s'", id);
            value = json_object_array_get_idx(value, (size_t)sample % samples);
        }

        if(value) {
            rrddim_set_by_pointer(tc->st, find_dimension(tc, id)->rd, (collected_number)json_object_get_int64(value));
            any = true;
        }
    }

    if(any)
        rrdset_timed_done(tc->st, (struct timeval){ .tv_sec = now }, tc->st->counter_done != 0);
}

// one second of a run step: the clock moves, then the charts that are due collect
static void play_second(void) {
    if(trace.is_real)
        sleep_usec(USEC_PER_SEC);
    else if(trace.has_threads)
        // they do some rounds in each second
        sleep_usec(2 * USEC_PER_MS);
    set_clock(trace.realtime_ut + USEC_PER_SEC, trace.is_real ? now_monotonic_usec() : trace.monotonic_ut + USEC_PER_SEC);
    time_t now = (time_t)(trace.realtime_ut / USEC_PER_SEC);

    struct json_object *set = member(trace.run, "set");
    if(set) {
        json_object_object_foreach(set, id, values) {
            struct trace_chart *tc = &trace.chart[find_chart(id)];
            if(now % tc->st->update_every == 0)
                collect(tc, values, now);
        }
    }

    // a thread of the Agent does this every second; without it the host never counts as online, and health skips it
    for(size_t i = 0; i < trace.nodes; i++)
        if(trace.node[i].host)
            rrdcontext_post_process_queued_contexts(trace.node[i].host);

#ifdef ENABLE_PROMQL
    ask_promql();
    if(!trace.has_threads)
        netdata_alerts_tick();
#endif
    push_to_cloud();

    trace.second++;
    if(--trace.seconds_left <= 0) {
        json_object_put(trace.run);
        trace.run = NULL;
    }
}

bool health_trace_is_real(void) {
    return trace.is_real;
}

bool health_trace_decides_scans(void) {
    return trace.decides_scans;
}

// Without a metadata thread this is the one that saves what waits.
static void save_waiting(void) {
    if(!trace.has_metasync)
        netdata_health_save_waiting(false);
}

bool health_trace_wait(time_t next_run) {
    write_changed_states();

    out_begin("sleep");
    out_int("until", next_run);
    out_end();

    while((time_t)(trace.realtime_ut / USEC_PER_SEC) < next_run) {
        if(trace.run && !exit_initiated_get()) {
            play_second();
            continue;
        }

        struct json_object *step = exit_initiated_get() ? NULL : read_step();
        if(!step) {
            write_changed_data();
            return false;
        }

        play_step(step);
        save_waiting();
        json_object_put(step);
    }

    write_changed_data();
    return true;
}

// ----------------------------------------------------------------------------
// entry points

bool health_trace_open(const char *directory) {
    char filename[FILENAME_MAX + 1];
    strncpyz(trace.directory, directory, sizeof(trace.directory) - 1);

    snprintfz(filename, FILENAME_MAX, "%s/scenario.jsonl", directory);
    trace.scenario = fopen(filename, "r");
    if(!trace.scenario) {
        fprintf(stderr, "cannot read %s\n", filename);
        return false;
    }

    snprintfz(filename, FILENAME_MAX, "%s/trace.jsonl", directory);
    trace.trace = fopen(filename, "w");
    if(!trace.trace) {
        fprintf(stderr, "cannot write %s\n", filename);
        return false;
    }

    trace.start = read_step();
    if(!trace.start || strcmp(member_text(trace.start, "do", ""), "start") != 0) {
        fprintf(stderr, "the first step of %s/scenario.jsonl has to be 'start'\n", directory);
        return false;
    }

    set_clock((usec_t)member_int(trace.start, "at", 1700000000) * USEC_PER_SEC, 86400 * USEC_PER_SEC);
    netdata_start_time = now_realtime_sec();
    default_rrd_history_entries = (int)member_int(trace.start, "history", 3600);
    // a build without DBengine reads it again
    inicfg_set_duration_seconds(&netdata_config, CONFIG_SECTION_DB, "retention", default_rrd_history_entries);
    return true;
}

// SQLite reads the clock of the system
static void sql_unixepoch(sqlite3_context *context, int argc __maybe_unused, sqlite3_value **argv __maybe_unused) {
    sqlite3_result_int64(context, now_realtime_sec());
}

// what the run leaves for the next start: the log as it is in the database
static void write_saved_entries(void) {
    sqlite3_stmt *res = NULL;
    if(sqlite3_prepare_v2(db_meta,
                          "SELECT unique_id, alarm_id, new_status, when_key, updated_by_id, flags, exec_run_timestamp, "
                          "exec_code, delay_up_to_timestamp, last_repeat FROM health_log_detail WHERE health_log_id NOT IN "
                          "(SELECT health_log_id FROM health_log WHERE kind IS 1) ORDER BY unique_id, rowid",
                          -1, &res, NULL) != SQLITE_OK)
        fatal("HEALTH TRACE: cannot read the log: %s", sqlite3_errmsg(db_meta));

    while(sqlite3_step(res) == SQLITE_ROW) {
        out_begin("saved");
        out_int("e", entry_number((uint32_t)sqlite3_column_int64(res, 0)));
        out_int("a", alert_number((uint32_t)sqlite3_column_int64(res, 1)));
        out_string("status", netdata_health_status_name(sqlite3_column_int(res, 2)));
        out_int("when", sqlite3_column_int64(res, 3));
        if(sqlite3_column_int64(res, 4))
            out_int("replaced_by", entry_number((uint32_t)sqlite3_column_int64(res, 4)));
        out_int("flags", sqlite3_column_int64(res, 5));
        out_int("sent", sqlite3_column_int64(res, 6));
        out_int("exit_code", sqlite3_column_int64(res, 7));
        out_int("delay_until", sqlite3_column_int64(res, 8));
        out_int("last_repeat", sqlite3_column_int64(res, 9));
        out_end();
    }
    sqlite3_finalize(res);
}

// The end of the Agent: the alerts go, and that is no event. An entry that something still holds would never leave memory.
static void play_exit(void) {
    exit_initiated_set(EXIT_REASON_API_QUIT);
    for(size_t node = 0; node < trace.nodes; node++) {
        RRDHOST *host = trace.node[node].host;
        if(!host)
            continue;

        if(netdata_health_is_open(host->health_engine))
            health_rust_close(host);
        // with what the database refused
        health_rust_free(host);
    }

    // an Agent that is told to end leaves the scripts that still run, with their entries
    if(!trace.stop && netdata_health_log_memory())
        fatal("HEALTH TRACE: %zu bytes of the log are still held", netdata_health_log_memory());
}

int health_trace_run(void) {
    char filename[FILENAME_MAX + 1];
    snprintfz(filename, FILENAME_MAX, "%s/health.d", trace.directory);
    inicfg_set(&netdata_config, CONFIG_SECTION_DIRECTORIES, "health config", filename);
    snprintfz(filename, FILENAME_MAX, "%s/alerts.d", trace.directory);
    inicfg_set(&netdata_config, CONFIG_SECTION_DIRECTORIES, "alerts config", filename);
    snprintfz(filename, FILENAME_MAX, "%s/stock.d", trace.directory);
    inicfg_set(&netdata_config, CONFIG_SECTION_DIRECTORIES, "stock health config", filename);
    inicfg_set(&netdata_config, CONFIG_SECTION_HEALTH, "enable stock health configuration", access(filename, F_OK) == 0 ? "yes" : "no");
    if(!inicfg_exists(&netdata_config, CONFIG_SECTION_HEALTH, "script to execute on alarm"))
        inicfg_set(&netdata_config, CONFIG_SECTION_HEALTH, "script to execute on alarm", "/bin/true");

    // what the Agent sets up before health starts
    nd_web_api_init();
    nrpc_inflight_calls_create();
    // what an earlier run of the scenario in this directory changed
    dyncfg_init(true);
    health_set_silencers_file();

    // the common code of the unit tests turns these off or on; the engine has to run as it does in the Agent
    unittest_running = false;
    netdata_health_switch(true);
    netdata_health_switch_host(localhost->health_engine, true);

    // until then the API refuses some questions
    netdata_ready_store(true);

    trace.wb = buffer_create(0, NULL);
    netdata_mutex_init(&trace.writing);
    aclk_init_rx_msg_handlers();
    trace.node[trace.nodes++].host = localhost;
    health_trace_enabled = true;

    play_host_labels(trace.start);
    trace.save = member_int(trace.start, "save", 0);
    bool is_file = member_int(trace.start, "file", 0);
    const char *metasync = member_text(trace.start, "metasync", NULL);
    trace.has_metasync = metasync != NULL;
    trace.decides_scans = metasync && strcmp(metasync, "steps") == 0;
    bool restart = member_int(trace.start, "restart", 0);
    bool pause __maybe_unused = member_int(trace.start, "pause", 0);
    trace.has_same_numbers = member_int(trace.start, "same_numbers", 0);
    json_object_put(trace.start);

    if(is_file) {
        // what the Agent opens; it stays from run to run
        sqlite3_close_v2(db_meta);
        if(sql_init_meta_database(DB_CHECK_NONE, 0) != 0) {
            fprintf(stderr, "cannot open the database in %s\n", netdata_configured_cache_dir);
            return 1;
        }
        // it was stored in the database that is closed now
        store_host_info_and_metadata(localhost);
    }

    if(sqlite3_create_function(db_meta, "unixepoch", 0, SQLITE_UTF8, NULL, sql_unixepoch, NULL, NULL) != SQLITE_OK) {
        fprintf(stderr, "cannot set the clock of SQLite\n");
        return 1;
    }

    if(restart && !is_file && !copy_database(false))
        return 1;

    if(trace.has_metasync) {
#ifdef ENABLE_DBENGINE
        // nobody started it, and the thread would ask it whether a deleted dimension has data
        dbengine_enabled = false;
#endif
        metadata_sync_init();
    }

    health_plugin_init();
    save_waiting();
    // for the tests; not in the trace, which is the same as that of the C engine
    fprintf(stderr, "alert engine: rust\n");
    write_settings(restart);
    write_rules();
#ifdef ENABLE_PROMQL
    alert_rules_load(NULL);
    if(pause)
        netdata_alerts_pause();
#endif

    health_main(NULL);
    run_threads(false);
#ifdef ENABLE_PROMQL
    netdata_alerts_stop();
#endif
    nd_thread_join(trace.stop);
    if(trace.has_metasync)
        metadata_sync_shutdown();

    write_saved_entries();
    play_exit();
    health_trace_enabled = false;
    if(trace.save && !copy_database(true))
        return 1;

    // without this, a trace that was cut off looks like a shorter one
    out_begin("end");
    out_end();
    if(fclose(trace.trace) != 0) {
        fprintf(stderr, "cannot write %s/trace.jsonl\n", trace.directory);
        return 1;
    }

    fclose(trace.scenario);
    dyncfg_shutdown();
    unittest_running = true;
    return 0;
}

#endif // NETDATA_HEALTH_TRACE
