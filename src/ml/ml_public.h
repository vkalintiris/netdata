// SPDX-License-Identifier: GPL-3.0-or-later

#ifndef NETDATA_ML_PUBLIC_H
#define NETDATA_ML_PUBLIC_H

#ifdef __cplusplus
extern "C" {
#endif

#include "database/rrd.h"
#include "web/api/queries/rrdr.h"

bool ml_capable();
bool ml_enabled(RRDHOST *rh);
bool ml_streaming_enabled();

void ml_init(void);

// Opens ml.db when ml_init() has turned the detection on.
void ml_open_models(void);

void ml_fini(void);

void ml_start_threads(void);
void ml_stop_threads(void);

// ASAN-only: releases per-worker ML resources. Must run after all producers are
// gone (see the comment on the definition in ml_public.cc).
void ml_workers_free(void);

void ml_host_new(RRDHOST *rh);
void ml_host_delete(RRDHOST *rh);

void ml_host_start(RRDHOST *RH);
void ml_host_stop(RRDHOST *RH);

void ml_host_get_info(RRDHOST *RH, BUFFER *wb);
void ml_host_get_detection_info(RRDHOST *RH, BUFFER *wb);
void ml_host_get_models(RRDHOST *RH, BUFFER *wb);

void ml_chart_new(RRDSET *rs);
void ml_chart_delete(RRDSET *rs);
bool ml_chart_update_begin(RRDSET *rs);
void ml_chart_update_end(RRDSET *rs);

void ml_dimension_new(RRDDIM *rd);
void ml_dimension_delete(RRDDIM *rd);
bool ml_dimension_is_anomalous(RRDDIM *rd, time_t curr_time, double value, bool exists);
void ml_dimension_received_anomaly(RRDDIM *rd, bool is_anomalous);

// Gives a new dimension the models that it had before. False when none can be loaded until the next start of the Agent.
typedef enum {
    ML_LOADING_DONE,    // also when there are no models of it
    ML_LOADING_NEVER,   // no models can be loaded until the next start of the Agent
    ML_LOADING_LATER,   // ml.db could not be opened yet: ask again for this dimension
} ml_loading_t;

ml_loading_t ml_dimension_load_models(RRDDIM *rd);

void ml_update_global_statistics_charts(uint64_t models_consulted,
                                        uint64_t models_received,
                                        uint64_t models_sent,
                                        uint64_t models_ignored,
                                        uint64_t models_deserialization_failures,
                                        uint64_t memory_consumption,
                                        uint64_t memory_new,
                                        uint64_t memory_delete,
                                        uint64_t memory_unmatched_free);

bool ml_host_get_host_status(RRDHOST *rh, struct ml_metrics_statistics *mlm);
bool ml_host_running(RRDHOST *rh);

bool ml_model_received_from_child(RRDHOST *host, const char *json);

void ml_host_disconnected(RRDHOST *host);

int ml_unittest(void);
int ml_queue_host_order_unittest(RRDHOST *host);
int ml_lifecycle_unittest(void);
int ml_node_removal_unittest(int which);

#ifdef __cplusplus
};
#endif

#endif /* NETDATA_ML_PUBLIC_H */
