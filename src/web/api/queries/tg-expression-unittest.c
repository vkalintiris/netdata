// SPDX-License-Identifier: GPL-3.0-or-later

#include "database/rrd.h"
#include "query.h"
#include "tg-expression.h"

#ifdef ENABLE_UNITTESTS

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

int tg_expression_unittest(void) {
    int passed = 0;
    int failed = 0;

    time_grouping_init();

    failed += test_expression_rejects_leave_the_default(&passed);
    failed += test_expression_omitted_operand_defaults_to_zero(&passed);
    failed += test_expression_mixed_count_previous(&passed);

    fprintf(stderr, "Conditions of time groupings: %d passed, %d failed\n", passed, failed);
    return failed;
}

#endif // ENABLE_UNITTESTS
