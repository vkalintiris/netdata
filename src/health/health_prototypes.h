// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_HEALTH_PROTOTYPES_H
#define NETDATA_HEALTH_PROTOTYPES_H

#include "../web/api/queries/rrdr.h"

typedef enum __attribute__((packed)) {
    ALERT_LOOKUP_DATA_SOURCE_SAMPLES = 0,
    ALERT_LOOKUP_DATA_SOURCE_PERCENTAGES,
    ALERT_LOOKUP_DATA_SOURCE_ANOMALIES,
} ALERT_LOOKUP_DATA_SOURCE;
ALERT_LOOKUP_DATA_SOURCE alerts_data_sources2id(const char *source);
const char *alerts_data_source_id2source(ALERT_LOOKUP_DATA_SOURCE source);

typedef enum __attribute__((packed)) {
    ALERT_LOOKUP_DIMS_SUM = 0,
    ALERT_LOOKUP_DIMS_MIN,
    ALERT_LOOKUP_DIMS_MAX,
    ALERT_LOOKUP_DIMS_AVERAGE,
    ALERT_LOOKUP_DIMS_MIN2MAX,
} ALERT_LOOKUP_DIMS_GROUPING;
ALERT_LOOKUP_DIMS_GROUPING alerts_dims_grouping2id(const char *group);
const char *alerts_dims_grouping_id2group(ALERT_LOOKUP_DIMS_GROUPING grouping);

typedef enum __attribute__((packed)) {
    ALERT_LOOKUP_TIME_GROUP_CONDITION_EQUAL,
    ALERT_LOOKUP_TIME_GROUP_CONDITION_NOT_EQUAL,
    ALERT_LOOKUP_TIME_GROUP_CONDITION_GREATER,
    ALERT_LOOKUP_TIME_GROUP_CONDITION_LESS,
    ALERT_LOOKUP_TIME_GROUP_CONDITION_GREATER_EQUAL,
    ALERT_LOOKUP_TIME_GROUP_CONDITION_LESS_EQUAL,
} ALERT_LOOKUP_TIME_GROUP_CONDITION;
ALERT_LOOKUP_TIME_GROUP_CONDITION alerts_group_condition2id(const char *source);
const char *alerts_group_conditions_id2txt(ALERT_LOOKUP_TIME_GROUP_CONDITION source);

// What C needs of a rule: for the query, and for the API.
struct rrd_alert_config {
    nd_uuid_t hash_id;

    STRING *name;                   // the name of this alarm

    STRING *recipient;              // the recipient of the alarm

    STRING *classification;         // the class that this alarm belongs
    STRING *component;              // the component that this alarm refers to
    STRING *type;                   // type of the alarm

    STRING *source;                 // the source of this alarm
    STRING *summary;                // a short alert summary
    STRING *info;                   // a description of the alarm

    int update_every;               // update frequency for the alarm

    // ------------------------------------------------------------------------
    // database lookup settings

    STRING *dimensions;             // the chart dimensions
    RRDR_TIME_GROUPING time_group;  // grouping method: average, max, etc.
    ALERT_LOOKUP_TIME_GROUP_CONDITION time_group_condition;
    NETDATA_DOUBLE time_group_value;
    STRING *time_group_options;     // condition-group expression with outer whitespace trimmed
    int before;                     // ending point in time-series
    int after;                      // starting point in time-series
    RRDR_OPTIONS options;           // configuration options
};
typedef struct rrd_alert_config RRD_ALERT_CONFIG;

#include "health.h"

#endif //NETDATA_HEALTH_PROTOTYPES_H
