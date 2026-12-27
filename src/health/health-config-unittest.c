// SPDX-License-Identifier: GPL-3.0-or-later

#include "health_internals.h"
#include "health-config-unittest.h"
#include "health-configuration.h"
#include "web/api/queries/query.h"
#include "web/api/queries/tg-expression.h"
#include "database/sqlite/sqlite_health.h"

// A condition the parser cannot read must leave the DEFAULT behind, never
// the part of itself it managed to read. All public callers reject it, and
// keeping a half-read `>=gap junk` would still be unsafe for an internal
// caller that uses the parser defensively.
static int test_expression_rejects_leave_the_default(int *passed) {
    static const struct {
        const char *condition;
        bool valid;
        const char *description;
    } tests[] = {
        { ">=gap junk", false, "a gap token followed by junk" },
        { "<previous and >5", false, "there are no and/or compounds" },
        { ">5 5", false, "a number followed by junk" },
        { ">nonsense", false, "a word that is not an operand" },
        { ".", false, "a lone dot is not a number" },
        { ">=gap", true, "the same condition without the junk (control)" },
        { "!:5", true, "the colon spellings countif has always accepted" },
    };

    int failed = 0;
    for(size_t i = 0; i < sizeof(tests) / sizeof(tests[0]); i++) {
        TG_EXPRESSION e = {
            .cmp = TG_EXPRESSION_GREATER,
            .operand = TG_EXPRESSION_OPERAND_PREVIOUS,
            .target = 123.0,
            .has_previous = true,
        };
        bool ok = tg_expression_parse(&e, tests[i].condition);

        if(ok != tests[i].valid) {
            fprintf(stderr, "FAILED [%s]: '%s' parsed=%s, want %s\n",
                    tests[i].description, tests[i].condition,
                    ok ? "true" : "false", tests[i].valid ? "true" : "false");
            failed++;
            continue;
        }

        if(!ok && (e.cmp != TG_EXPRESSION_EQUAL ||
                   e.operand != TG_EXPRESSION_OPERAND_NUMBER ||
                   e.target != 0.0 ||
                   tg_expression_wants_gaps(&e))) {
            fprintf(stderr, "FAILED [%s]: rejected '%s' left cmp=%d operand=%d target=%f behind, want the ==0 default\n",
                    tests[i].description, tests[i].condition,
                    (int)e.cmp, (int)e.operand, (double)e.target);
            failed++;
            continue;
        }

        (*passed)++;
    }

    return failed;
}

// Missing expression text is the historical ==0 default. When the operator
// is present but its operand is omitted, the operator itself is preserved and
// still compares against numeric zero.
static int test_expression_omitted_operand_defaults_to_zero(int *passed) {
    static const struct {
        const char *condition;
        TG_EXPRESSION_CMP expected_cmp;
        const char *description;
    } tests[] = {
        { NULL, TG_EXPRESSION_EQUAL, "an absent condition" },
        { "", TG_EXPRESSION_EQUAL, "an empty condition" },
        { "   ", TG_EXPRESSION_EQUAL, "a whitespace-only condition" },
        { ">", TG_EXPRESSION_GREATER, "greater than with no operand" },
        { "<=   ", TG_EXPRESSION_LESSEQUAL, "less-or-equal with no operand" },
        { "!", TG_EXPRESSION_NOTEQUAL, "not-equal with no operand" },
    };

    int failed = 0;
    for(size_t i = 0; i < sizeof(tests) / sizeof(tests[0]); i++) {
        TG_EXPRESSION e = {
            .cmp = TG_EXPRESSION_GREATER,
            .operand = TG_EXPRESSION_OPERAND_PREVIOUS,
            .target = 123.0,
            .has_previous = true,
        };
        bool ok = tg_expression_parse(&e, tests[i].condition);

        if(!ok || e.cmp != tests[i].expected_cmp ||
           e.operand != TG_EXPRESSION_OPERAND_NUMBER || e.target != 0.0 ||
           tg_expression_wants_gaps(&e)) {
            fprintf(stderr,
                    "FAILED [%s]: parsed=%s cmp=%d operand=%d target=%f wants_gaps=%s\n",
                    tests[i].description, ok ? "true" : "false", (int)e.cmp,
                    (int)e.operand, (double)e.target,
                    tg_expression_wants_gaps(&e) ? "true" : "false");
            failed++;
        }
        else
            (*passed)++;
    }

    return failed;
}

static int test_expression_mixed_count_previous(int *passed) {
    static const struct {
        const char *condition;
        const char *description;
        size_t points;
        struct {
            TG_POINT point;
            NETDATA_DOUBLE share;
        } steps[7];
    } tests[] = {
        { "<previous", "singleton retains the preceding window bound", 4, {
            { { .value=55, .sum=110, .min=10, .max=100, .count=2, .first=true }, 0 },
            { { .value=75, .sum=75, .min=75, .max=75, .count=1, .first=true }, 1 },
            { { .value=73, .sum=75, .min=75, .max=75, .count=1, .first=false }, 1 },
            { { .value=80, .sum=80, .min=80, .max=80, .count=1, .first=true }, 0 },
        } },
        { "<previous", "singleton does not recount the preceding reset", 7, {
            { { .value=100, .sum=200, .min=100, .max=100, .count=2, .first=true }, 0 },
            { { .value=40, .sum=120, .min=0, .max=110, .count=3, .first=true }, 1 },
            { { .value=NAN, .sum=NAN, .min=NAN, .max=NAN, .count=1, .is_gap=true, .first=true }, 0 },
            { { .value=20, .sum=20, .min=20, .max=20, .count=1, .first=true }, 0 },
            { { .value=5, .sum=20, .min=20, .max=20, .count=1, .first=false }, 0 },
            { { .value=25, .sum=25, .min=25, .max=25, .count=1, .first=true }, 0 },
            { { .value=5, .sum=5, .min=5, .max=5, .count=1, .first=true }, 1 },
        } },
        { "<previous", "ordinary samples retain exact predecessor comparisons", 3, {
            { { .value=100, .sum=100, .min=100, .max=100, .count=1, .first=true }, 0 },
            { { .value=50, .sum=50, .min=50, .max=50, .count=1, .first=true }, 1 },
            { { .value=60, .sum=60, .min=60, .max=60, .count=1, .first=true }, 0 },
        } },
        { "<previous", "anomaly-rate predecessors use the delivered value domain", 3, {
            { { .value=100, .sum=3000, .min=1000, .max=2000, .count=1, .first=true }, 0 },
            { { .value=50, .sum=3000, .min=1000, .max=2000, .count=1, .first=true }, 1 },
            { { .value=60, .sum=3000, .min=1000, .max=2000, .count=1, .first=true }, 0 },
        } },
        { ">previous", "other operators retain the preceding average", 2, {
            { { .value=55, .sum=110, .min=10, .max=100, .count=2, .first=true }, 0 },
            { { .value=75, .sum=75, .min=75, .max=75, .count=1, .first=true }, 1 },
        } },
    };

    int failed = 0;
    for(size_t i = 0; i < _countof(tests); i++) {
        TG_EXPRESSION e;
        if(!tg_expression_parse(&e, tests[i].condition)) {
            fprintf(stderr, "FAILED [%s]: cannot parse condition\n", tests[i].description);
            failed++;
            continue;
        }

        bool ok = true;
        for(size_t j = 0; j < tests[i].points; j++) {
            NETDATA_DOUBLE share = tg_expression_share(&e, &tests[i].steps[j].point);
            if(share != tests[i].steps[j].share) {
                fprintf(stderr, "FAILED [%s]: point %zu share=%f, expected %f\n",
                        tests[i].description, j, share, tests[i].steps[j].share);
                ok = false;
            }
        }
        if(ok)
            (*passed)++;
        else
            failed++;
    }

    TG_EXPRESSION e;
    bool ok = tg_expression_parse(&e, "<previous");
    ok = ok && !tg_expression_eval(&e, 55, false);
    ok = ok && !tg_expression_eval(&e, 75, false);
    ok = ok && tg_expression_eval(&e, 70, false);
    if(ok)
        (*passed)++;
    else {
        fprintf(stderr, "FAILED [delivered-sample predecessor control]\n");
        failed++;
    }
    return failed;
}

// ---------------------------------------------------------------------------------------------------------------------
// /api/v1/alarms, /api/v1/alarms_values and the silencers list must be valid JSON whatever text an alert, a child's
// hostname or a silencer carries, and every string must read back as the stored value.

#define UNITTEST_JSON_AWKWARD "q\"b\\s</>&'t\tn\nu\xc3\xa9"

static const char *unittest_json_string(json_object *obj, const char *key) {
    json_object *v;
    if(!obj || !json_object_object_get_ex(obj, key, &v) || !json_object_is_type(v, json_type_string))
        return NULL;
    return json_object_get_string(v);
}

static int unittest_json_check_string(json_object *obj, const char *where, const char *key, const char *expected) {
    const char *got = unittest_json_string(obj, key);
    if(!got || strcmp(got, expected) != 0) {
        fprintf(stderr, "FAILED [%s]: '%s' is '%s', expected '%s'\n", where, key, got ? got : "(missing)", expected);
        return 1;
    }
    return 0;
}

static int unittest_json_check_type(json_object *obj, const char *where, const char *key, json_type type) {
    json_object *v;
    if(!json_object_object_get_ex(obj, key, &v) || json_object_get_type(v) != type) {
        fprintf(stderr, "FAILED [%s]: '%s' is not a %s\n", where, key, json_type_to_name(type));
        return 1;
    }
    return 0;
}

static void unittest_alarms_json_payload(BUFFER *wb, const char *chart) {
    buffer_flush(wb);
    buffer_json_initialize(wb, "\"", "\"", 0, true, BUFFER_JSON_OPTIONS_MINIFY);
    buffer_json_member_add_uint64(wb, "format_version", 1);
    buffer_json_member_add_array(wb, "rules");
    {
        buffer_json_add_array_item_object(wb);
        buffer_json_member_add_boolean(wb, "enabled", true);
        buffer_json_member_add_string(wb, "type", "instance");
        buffer_json_member_add_object(wb, "config");
        {
            buffer_json_member_add_string(wb, "summary", UNITTEST_JSON_AWKWARD);
            buffer_json_member_add_string(wb, "info", UNITTEST_JSON_AWKWARD);
            buffer_json_member_add_string(wb, "type", UNITTEST_JSON_AWKWARD);
            buffer_json_member_add_string(wb, "component", UNITTEST_JSON_AWKWARD);
            buffer_json_member_add_string(wb, "classification", UNITTEST_JSON_AWKWARD);

            buffer_json_member_add_object(wb, "match");
            buffer_json_member_add_string(wb, "on", chart);
            buffer_json_member_add_string(wb, "host_labels", "*");
            buffer_json_member_add_string(wb, "instance_labels", "*");
            buffer_json_object_close(wb);

            buffer_json_member_add_object(wb, "value");
            {
                buffer_json_member_add_object(wb, "database_lookup");
                buffer_json_member_add_int64(wb, "after", -60);
                buffer_json_member_add_int64(wb, "before", 0);
                buffer_json_member_add_string(wb, "time_group", "average");
                buffer_json_member_add_string(wb, "dims_group", "sum");
                buffer_json_member_add_string(wb, "data_source", "samples");
                buffer_json_member_add_array(wb, "options");
                buffer_json_array_close(wb);
                buffer_json_member_add_string(wb, "dimensions", "*");
                buffer_json_object_close(wb);
            }
            buffer_json_member_add_string(wb, "units", UNITTEST_JSON_AWKWARD);
            buffer_json_member_add_int64(wb, "update_every", 1);
            buffer_json_object_close(wb);

            buffer_json_member_add_object(wb, "conditions");
            buffer_json_member_add_string(wb, "warning_condition", "$this > 80");
            buffer_json_member_add_string(wb, "critical_condition", "");
            buffer_json_object_close(wb);

            buffer_json_member_add_object(wb, "action");
            buffer_json_member_add_string(wb, "recipient", UNITTEST_JSON_AWKWARD);
            buffer_json_object_close(wb);
        }
        buffer_json_object_close(wb); // config
        buffer_json_object_close(wb); // rule
    }
    buffer_json_array_close(wb);
    buffer_json_finalize(wb);
}

static int test_alarms_json_escapes_alert_text(int *passed) {
    static const char *name = "unittest-alarms\"json\\<&>\xc3\xa9";
    static const char *chart_type = "unittest_alarms_json";
    static const char *chart_id = "c1";

    if(!localhost) {
        fprintf(stderr, "FAILED [alarms json]: no localhost\n");
        return 1;
    }

    CLEAN_BUFFER *payload = buffer_create(0, NULL);
    CLEAN_BUFFER *result = buffer_create(0, NULL);
    CLEAN_BUFFER *wb = buffer_create(0, NULL);
    char dyncfg_id[256];
    char chart[256];
    snprintfz(chart, sizeof(chart), "%s.%s", chart_type, chart_id);
    snprintfz(dyncfg_id, sizeof(dyncfg_id), "health:alert:prototype:%s", name);

    // linking an alert writes a health log entry, so the health log allocator must exist
    health_plugin_init();

    int failed = 0;
    bool added = false;

    unittest_alarms_json_payload(payload, chart);
    int code = dyncfg_health_cb(NULL, "health:alert:prototype", DYNCFG_CMD_ADD, name,
                                payload, NULL, NULL, result, HTTP_ACCESS_NONE, "unittest", NULL);
    if(code != DYNCFG_RESP_ACCEPTED) {
        fprintf(stderr, "FAILED [alarms json]: DYNCFG ADD code=%d response='%s'\n", code, buffer_tostring(result));
        failed++;
        goto cleanup;
    }
    added = true;

    RRDSET *st = rrdset_create_localhost(chart_type, chart_id, NULL, "family", "unittest.alarms_json", "title",
                                         "units", "unittest", NULL, 1, 1, RRDSET_TYPE_LINE);
    RRDDIM *rd = rrddim_add(st, "d1", NULL, 1, 1, RRD_ALGORITHM_ABSOLUTE);
    rrddim_set_by_pointer(st, rd, 1);
    rrdset_done(st);
    health_prototype_alerts_for_rrdset_incrementally(st);

    // what the serializers must reproduce: the stored values
    char key[1024] = "", alert_name[512] = "", summary[512] = "", info[512] = "", units[512] = "";
    char recipient[512] = "", classification[512] = "", component[512] = "", type[512] = "", warn[512] = "";
    RRDCALC *rc;
    foreach_rrdcalc_in_rrdhost_read(localhost, rc) {
        if(rc->rrdset != st)
            continue;

        CLEAN_STRING *s = NULL, *i = NULL;
        rrdcalc_runtime_strings_acquire(rc, &s, &i);
        snprintfz(key, sizeof(key), "%s.%s", rrdcalc_chart_name(rc), rrdcalc_name(rc));
        strncpyz(alert_name, rrdcalc_name(rc), sizeof(alert_name) - 1);
        strncpyz(summary, string2str(s), sizeof(summary) - 1);
        strncpyz(info, string2str(i), sizeof(info) - 1);
        strncpyz(units, rrdcalc_units(rc), sizeof(units) - 1);
        strncpyz(recipient, rrdcalc_recipient(rc), sizeof(recipient) - 1);
        strncpyz(classification, rrdcalc_classification(rc), sizeof(classification) - 1);
        strncpyz(component, rrdcalc_component(rc), sizeof(component) - 1);
        strncpyz(type, rrdcalc_type(rc), sizeof(type) - 1);
        strncpyz(warn, string2str(rc->config.warning.source), sizeof(warn) - 1);
    }
    foreach_rrdcalc_in_rrdhost_done(rc);

    if(!*key) {
        fprintf(stderr, "FAILED [alarms json]: the alert was not linked to %s\n", chart);
        failed++;
        goto cleanup_chart;
    }

    // the test is only meaningful if the awkward characters survived into the stored values
    if(!strchr(alert_name, '"') || !strchr(summary, '"') || !strchr(summary, '\\') || !strchr(info, '\n')) {
        fprintf(stderr, "FAILED [alarms json]: stored values lost the characters under test: name='%s' summary='%s'\n",
                alert_name, summary);
        failed++;
        goto cleanup_chart;
    }

    STRING *saved_hostname = localhost->hostname;
    localhost->hostname = string_strdupz(UNITTEST_JSON_AWKWARD);

    for(size_t v = 0; v < 2; v++) {
        const char *where = v ? "alarms_values json" : "alarms json";
        buffer_flush(wb);
        if(v)
            health_alarms_values2json(localhost, wb, 1);
        else
            health_alarms2json(localhost, wb, 1);

        json_object *root = json_tokener_parse(buffer_tostring(wb));
        if(!root) {
            fprintf(stderr, "FAILED [%s]: output is not valid JSON:\n%s\n", where, buffer_tostring(wb));
            failed++;
            continue;
        }

        int errors = unittest_json_check_string(root, where, "hostname", UNITTEST_JSON_AWKWARD);

        json_object *alarms = NULL, *alert = NULL;
        if(!json_object_object_get_ex(root, "alarms", &alarms) || !json_object_object_get_ex(alarms, key, &alert)) {
            fprintf(stderr, "FAILED [%s]: no alarms member '%s'\n", where, key);
            errors++;
        }
        else if(v) {
            errors += unittest_json_check_type(alert, where, "id", json_type_int);
            errors += unittest_json_check_type(alert, where, "status", json_type_string);
        }
        else {
            errors += unittest_json_check_string(alert, where, "name", alert_name);
            errors += unittest_json_check_string(alert, where, "chart", chart);
            errors += unittest_json_check_string(alert, where, "summary", summary);
            errors += unittest_json_check_string(alert, where, "info", info);
            errors += unittest_json_check_string(alert, where, "units", units);
            errors += unittest_json_check_string(alert, where, "recipient", recipient);
            errors += unittest_json_check_string(alert, where, "class", classification);
            errors += unittest_json_check_string(alert, where, "component", component);
            errors += unittest_json_check_string(alert, where, "type", type);
            errors += unittest_json_check_string(alert, where, "warn", warn);
            errors += unittest_json_check_string(alert, where, "warn", "$this > 80");

            // member types that clients rely on, including the three that have always been strings
            errors += unittest_json_check_type(alert, where, "id", json_type_int);
            errors += unittest_json_check_type(alert, where, "active", json_type_boolean);
            errors += unittest_json_check_type(alert, where, "update_every", json_type_int);
            errors += unittest_json_check_type(alert, where, "delay_multiplier", json_type_double);
            errors += unittest_json_check_type(alert, where, "warn_repeat_every", json_type_string);
            errors += unittest_json_check_type(alert, where, "crit_repeat_every", json_type_string);
            errors += unittest_json_check_type(alert, where, "last_repeat", json_type_string);
            errors += unittest_json_check_type(alert, where, "green", json_type_null);
            errors += unittest_json_check_type(alert, where, "lookup_options", json_type_string);
        }

        json_object_put(root);

        if(errors)
            failed++;
        else
            (*passed)++;
    }

    string_freez(localhost->hostname);
    localhost->hostname = saved_hostname;

cleanup_chart:
    health_rust_detach_chart(st);
    rrdset_is_obsolete___safe_from_collector_thread(st);

cleanup:
    if(added) {
        buffer_flush(result);
        code = dyncfg_health_cb(NULL, dyncfg_id, DYNCFG_CMD_REMOVE, NULL, NULL, NULL, NULL, result,
                                HTTP_ACCESS_NONE, "unittest", NULL);
        if(code != HTTP_RESP_OK) {
            fprintf(stderr, "FAILED [alarms json cleanup]: code=%d response='%s'\n", code, buffer_tostring(result));
            failed++;
        }
    }

    return failed;
}

// a new alert may need its id from the database; that lookup must not keep alert walkers out
// (the 3600 s rw-spinlock deadlock: /api/v1/info waiting behind HEALTH in SQLite I/O)
static struct {
    RRDHOST *host;
    ND_THREAD *walker;
    size_t lookups;
    bool walker_started;
    bool walk_done;
    bool walk_done_during_lookup;
} alarm_id_probe;

static int alarm_id_probe_walk_cb(const DICTIONARY_ITEM *item __maybe_unused, void *value __maybe_unused,
                                  void *data __maybe_unused) {
    return 0;
}

static void alarm_id_probe_walker(void *arg __maybe_unused) {
    dictionary_walkthrough_read(alarm_id_probe.host->rrdcalc_root_index, alarm_id_probe_walk_cb, NULL);
    __atomic_store_n(&alarm_id_probe.walk_done, true, __ATOMIC_RELEASE);
}

static void alarm_id_probe_hook(RRDHOST *host) {
    if(host != alarm_id_probe.host || alarm_id_probe.lookups++)
        return;

    alarm_id_probe.walker = nd_thread_create("HLTEST_WALK", NETDATA_THREAD_OPTION_DONT_LOG, alarm_id_probe_walker, NULL);
    if(!alarm_id_probe.walker)
        return;
    alarm_id_probe.walker_started = true;

    // a walker that is not blocked finishes at once; the limit only bounds a blocked one
    usec_t started = now_monotonic_usec();
    while(!__atomic_load_n(&alarm_id_probe.walk_done, __ATOMIC_ACQUIRE) &&
          now_monotonic_usec() - started < 10 * USEC_PER_SEC)
        sleep_usec(USEC_PER_MS);

    alarm_id_probe.walk_done_during_lookup = __atomic_load_n(&alarm_id_probe.walk_done, __ATOMIC_ACQUIRE);
}

static int test_alarm_id_lookup_does_not_block_alert_walkers(int *passed) {
    static const char *name = "unittest_alarm_id_lookup";
    static const char *chart_type = "unittest_alarm_id_lookup";
    char chart_id[64];
    char chart[256];
    char dyncfg_id[256];

    if(!localhost) {
        fprintf(stderr, "FAILED [alarm id lookup]: no localhost\n");
        return 1;
    }

    // a chart id never seen before, so the alert misses the in-memory health log and goes to the database
    snprintfz(chart_id, sizeof(chart_id), "c%"PRIu64, (uint64_t)now_realtime_usec());
    snprintfz(chart, sizeof(chart), "%s.%s", chart_type, chart_id);
    snprintfz(dyncfg_id, sizeof(dyncfg_id), "health:alert:prototype:%s", name);

    health_plugin_init();

    CLEAN_BUFFER *payload = buffer_create(0, NULL);
    CLEAN_BUFFER *result = buffer_create(0, NULL);
    int failed = 0;

    unittest_alarms_json_payload(payload, chart);
    int code = dyncfg_health_cb(NULL, "health:alert:prototype", DYNCFG_CMD_ADD, name,
                                payload, NULL, NULL, result, HTTP_ACCESS_NONE, "unittest", NULL);
    if(code != DYNCFG_RESP_ACCEPTED) {
        fprintf(stderr, "FAILED [alarm id lookup]: DYNCFG ADD code=%d response='%s'\n", code, buffer_tostring(result));
        return 1;
    }

    RRDSET *st = rrdset_create_localhost(chart_type, chart_id, NULL, "family", "unittest.alarm_id_lookup", "title",
                                         "units", "unittest", NULL, 1, 1, RRDSET_TYPE_LINE);
    RRDDIM *rd = rrddim_add(st, "d1", NULL, 1, 1, RRD_ALGORITHM_ABSOLUTE);
    rrddim_set_by_pointer(st, rd, 1);
    rrdset_done(st);

    memset(&alarm_id_probe, 0, sizeof(alarm_id_probe));
    alarm_id_probe.host = localhost;
    __atomic_store_n(&sql_get_alarm_id_test_hook, alarm_id_probe_hook, __ATOMIC_RELEASE);
    health_prototype_alerts_for_rrdset_incrementally(st);
    __atomic_store_n(&sql_get_alarm_id_test_hook, NULL, __ATOMIC_RELEASE);

    // the alert is linked by now, so the walker is no longer blocked either way
    if(alarm_id_probe.walker)
        nd_thread_join(alarm_id_probe.walker);

    uint32_t alarm_id = 0;
    RRDCALC *rc;
    foreach_rrdcalc_in_rrdhost_read(localhost, rc) {
        if(rc->rrdset == st)
            alarm_id = rc->id;
    }
    foreach_rrdcalc_in_rrdhost_done(rc);

    if(alarm_id_probe.lookups != 1) {
        fprintf(stderr, "FAILED [alarm id lookup]: the alert looked up its id in the database %zu times, expected 1\n",
                alarm_id_probe.lookups);
        failed++;
    }
    else if(!alarm_id_probe.walker_started) {
        fprintf(stderr, "FAILED [alarm id lookup]: cannot start the walker thread\n");
        failed++;
    }
    else if(!alarm_id_probe.walk_done_during_lookup) {
        fprintf(stderr, "FAILED [alarm id lookup]: an alert walker was blocked during the database lookup\n");
        failed++;
    }
    else if(!alarm_id) {
        fprintf(stderr, "FAILED [alarm id lookup]: the alert was not linked to %s with an id\n", chart);
        failed++;
    }
    else
        (*passed)++;

    health_rust_detach_chart(st);
    rrdset_is_obsolete___safe_from_collector_thread(st);

    buffer_flush(result);
    code = dyncfg_health_cb(NULL, dyncfg_id, DYNCFG_CMD_REMOVE, NULL, NULL, NULL, NULL, result,
                            HTTP_ACCESS_NONE, "unittest", NULL);
    if(code != HTTP_RESP_OK) {
        fprintf(stderr, "FAILED [alarm id lookup cleanup]: code=%d response='%s'\n", code, buffer_tostring(result));
        failed++;
    }

    return failed;
}

// the silencers list is also the silencers file: what is saved must load back unchanged
static int test_silencers_json_round_trip(int *passed) {
    static const char *selectors[][2] = {
        { HEALTH_ALARM_KEY, "a\"l\\a<r>m&\xc3\xa9 *x" },
        { HEALTH_CHART_KEY, "c\"h\\a\trt" },
        { HEALTH_CONTEXT_KEY, "co\"nt\\ext" },
        { HEALTH_HOST_KEY, "h\"o\\st" },
    };

    int failed = 0;
    SILENCERS *saved_silencers = silencers;
    STRING *saved_filename = health_globals.config.silencers_filename;

    const char *tmpdir = getenv("TMPDIR");
    if(!tmpdir || !*tmpdir)
        tmpdir = P_tmpdir;
    char filename[FILENAME_MAX + 1];
    snprintfz(filename, sizeof(filename), "%s/netdata-silencers-XXXXXX", tmpdir);
    int fd = mkstemp(filename);
    if(fd == -1) {
        fprintf(stderr, "FAILED [silencers json]: cannot create a file in '%s'\n", tmpdir);
        return 1;
    }
    close(fd);
    health_globals.config.silencers_filename = string_strdupz(filename);

    CLEAN_BUFFER *saved = buffer_create(0, NULL);
    CLEAN_BUFFER *loaded = buffer_create(0, NULL);

    health_initialize_global_silencers();
    SILENCER *s = NULL;
    for(size_t i = 0; i < _countof(selectors); i++) {
        char key[64], value[256];
        strncpyz(key, selectors[i][0], sizeof(key) - 1);
        strncpyz(value, selectors[i][1], sizeof(value) - 1);
        s = health_silencers_addparam(s, key, value);
    }
    health_silencers_add(s);
    silencers->stype = STYPE_SILENCE_NOTIFICATIONS;

    health_silencers2json(saved);
    json_object *root = json_tokener_parse(buffer_tostring(saved));
    json_object *list = NULL;
    if(!root || !json_object_object_get_ex(root, "silencers", &list) || json_object_array_length(list) != 1) {
        fprintf(stderr, "FAILED [silencers json]: the list is not valid JSON:\n%s\n", buffer_tostring(saved));
        failed++;
    }
    else {
        json_object *entry = json_object_array_get_idx(list, 0);
        int errors = 0;
        for(size_t i = 0; i < _countof(selectors); i++)
            errors += unittest_json_check_string(entry, "silencers json", selectors[i][0], selectors[i][1]);
        errors += unittest_json_check_string(root, "silencers json", "type", "SILENCE");
        if(errors)
            failed++;
        else
            (*passed)++;
    }
    if(root)
        json_object_put(root);

    // save, start over, load
    health_silencers2file(saved);
    struct stat st;
    if(stat(filename, &st) != 0 || (size_t)st.st_size != buffer_strlen(saved)) {
        fprintf(stderr, "FAILED [silencers file round trip]: '%s' was not written\n", filename);
        failed++;
    }
    free_silencers(silencers->silencers);
    freez(silencers);
    health_initialize_global_silencers();
    health_silencers_init();
    health_silencers2json(loaded);

    if(strcmp(buffer_tostring(saved), buffer_tostring(loaded)) != 0) {
        fprintf(stderr, "FAILED [silencers file round trip]: saved:\n%s\nloaded:\n%s\n",
                buffer_tostring(saved), buffer_tostring(loaded));
        failed++;
    }
    else
        (*passed)++;

    unlink(filename);
    free_silencers(silencers->silencers);
    freez(silencers);
    silencers = saved_silencers;
    string_freez(health_globals.config.silencers_filename);
    health_globals.config.silencers_filename = saved_filename;

    return failed;
}

int health_config_unittest(void) {
    int passed = 0;
    int failed = 0;

    // initialize time grouping before running tests
    time_grouping_init();

    fprintf(stderr, "\nStarting health unit tests\n");
    fprintf(stderr, "===================================================\n\n");

    failed += test_alarms_json_escapes_alert_text(&passed);
    failed += test_alarm_id_lookup_does_not_block_alert_walkers(&passed);
    failed += test_silencers_json_round_trip(&passed);
    failed += test_expression_rejects_leave_the_default(&passed);
    failed += test_expression_omitted_operand_defaults_to_zero(&passed);
    failed += test_expression_mixed_count_previous(&passed);

    // counted BEFORE the summary, or a failure here
    // is printed above a line claiming nothing failed
    failed += sql_alert_config_unittest();

    fprintf(stderr, "\n===================================================\n");
    fprintf(stderr, "Health unit tests: %d passed, %d failed\n\n", passed, failed);

    return failed;
}
