// SPDX-License-Identifier: GPL-3.0-or-later

#include "metadata-sync.h"
#include "health/health_internals.h"
#include "netdata-health-engine.h"
#include "netdata-database.h"
#include "daemon/daemon-shutdown-watcher.h"
#include "daemon/rust-bytes.h"

#ifdef ENABLE_PROMQL
#include "web/api/promql/operations.h"
#endif

#define COMPUTE_DURATION(var_name, unit, start, end)      \
    char var_name[64];                                    \
    duration_snprintf(var_name, sizeof(var_name),         \
                      (int64_t)((end) - (start)), unit, true)

#define SHUTDOWN_REQUESTED(config) (__atomic_load_n(&(config)->shutdown_requested, __ATOMIC_RELAXED))

#define METADATA_MAINTENANCE_FIRST_CHECK (1800)     // Maintenance first run after agent startup in seconds
#define METADATA_MAINTENANCE_CTX_CLEAN_REPEAT (300) // Repeat the clean-up of contexts that were deleted
#define METADATA_HEALTH_LOG_INTERVAL (3600)         // Repeat maintenance for health

#define METADATA_HOST_CHECK_FIRST_CHECK (5)         // First check for pending metadata
#define METADATA_HOST_CHECK_INTERVAL (5)            // Repeat check for pending metadata

enum metadata_opcode {
    METADATA_DATABASE_NOOP = 0,
    METADATA_DEL_DIMENSION,
    METADATA_STORE_CLAIM_ID,
    METADATA_STORE,
    METADATA_LOAD_HOST_CONTEXT,
    METADATA_ADD_CTX_CLEANUP,
    METADATA_SYNC_SHUTDOWN,
    METADATA_UNITTEST,
    METADATA_STORE_FOR_SCENARIO,
    // leave this last
    // we need it to check for worker utilization
    METADATA_MAX_ENUMERATIONS_DEFINED
};

struct judy_list_t {
    Pvoid_t JudyL;
    Word_t count;
};

struct meta_config_s {
    ND_THREAD *thread;
    uv_loop_t loop;
    uv_async_t async;
    uv_timer_t timer_req;
#ifdef ENABLE_PROMQL
    uv_timer_t promql_timer;
#endif
    time_t metadata_check_after __attribute__((aligned(8)));
    bool initialized;
    bool ctx_load_running;
    bool metadata_running;
    bool store_metadata;
    bool shutdown_requested;
    struct completion start_stop_complete;
    CmdPool cmd_pool;
    WorkerPool worker_pool;
} meta_config;

//
// For unittest
//
struct thread_unittest {
    int join;
    unsigned added;
    unsigned processed;
    unsigned *done;
};

static inline void set_host_node_id(RRDHOST *host, nd_uuid_t *node_id)
{
    if (unlikely(!host))
        return;

    if (unlikely(!node_id)) {
        host->node_id = UUID_ZERO;
        return;
    }

    struct aclk_sync_cfg_t *aclk_host_config = __atomic_load_n(&host->aclk_host_config, __ATOMIC_ACQUIRE);

    uuid_copy(host->node_id.uuid, *node_id);

    if (unlikely(!aclk_host_config)) {
        create_aclk_config(host, &host->host_id.uuid, node_id);
        // re-load: create_aclk_config() returns without writing node_id when it loses the publish
        // CAS to a concurrent creator, and that creator may have built the config while
        // host->node_id was still null - leaving the string empty for good
        aclk_host_config = __atomic_load_n(&host->aclk_host_config, __ATOMIC_ACQUIRE);
    }

    if (likely(aclk_host_config)) {
        bool node_id_changed = aclk_node_id_set(aclk_host_config, *node_id);

        // The manifest is keyed by node_id at the cloud, and no function-registry event fires when
        // the node_id itself changes - so without this a host that gets (or changes) its node_id
        // keeps a manifest filed under the previous id until some unrelated function is registered.
        //
        // A CHANGED id SETS the deadline rather than arming it, because a request armed before the
        // change does not satisfy one made after it: aclk_arm_node_manifest() keeps the earlier
        // deadline, which a worker that already snapshotted the OLD node_id would then claim -
        // publishing the stale id and consuming the only pending request. Replacing the deadline
        // instead makes that worker's claim CAS fail, so it re-snapshots and sends the new id on a
        // later pass.
        //
        // The test is on the string aclk_node_id_set() stores, NOT on host->node_id: host->node_id
        // is not the id this publishes - the aclk config string is, and a child can have the two
        // disagree (command-nodeid.c assigns host->node_id from the parent without ever touching the
        // config), so "host->node_id unchanged" does not mean the transmitted id is unchanged.
        //
        // An UNCHANGED id only arms. There is no stale snapshot to invalidate, and setting would
        // push an already-pending deadline out: if the cloud re-sends CreateNodeInstanceResult more
        // often than the coalescing window - server-side behaviour this repository cannot verify -
        // repeated sets would keep the window from ever elapsing and strand the manifest entirely.
        // Arming still gives an unarmed host its request (create_aclk_config() stores the node_id it
        // is given, so the first call for a new config reports unchanged and this is the path that
        // arms it - the redundancy create_aclk_config() documents), and a request that survives to
        // publish is a second chance for a manifest the cloud never received. Redundant publishes
        // are dropped by the content-hash check in build_node_manifest(); the cost kept here is one
        // manifest build plus hash per cloud reply.
        if (node_id_changed)
            aclk_send_timestamp_set(&aclk_host_config->node_manifest_send_time, now_realtime_sec());
        else
            aclk_send_timestamp_arm(&aclk_host_config->node_manifest_send_time, now_realtime_sec());
    }

    stream_receiver_send_node_and_claim_id_to_child(host);
    stream_path_node_id_updated(host);
}

struct host_ctx_cleanup_s {
    nd_uuid_t host_uuid;
    STRING *context;
};

bool sql_set_host_label(nd_uuid_t *host_id, const char *label_key, const char *label_value)
{
    netdata_database_label_t label = {
        .key = nd_bytes_of_text(label_key),
        .value = nd_bytes_of_text(label_value),
        .source = RRDLABEL_SRC_AUTO,
    };
    bool is_stored = netdata_database_store_node_label(*host_id, &label);
    if (unlikely(!is_stored))
        error_report("Failed to store a host label");
    return is_stored;
}

// The caller MUST hold a pin on the host (see metadata_lifetime_lock)
void sql_update_node_id(RRDHOST *host, nd_uuid_t *node_id)
{
    set_host_node_id(host, node_id);

    if (unlikely(!netdata_database_set_node_id(host->host_id.uuid, *node_id)))
        error_report("Failed to store node instance information");
}

void sql_load_node_id(RRDHOST *host)
{
    nd_uuid_t node_id;
    if (netdata_database_node_id(host->host_id.uuid, node_id))
        set_host_node_id(host, &node_id);
}

// Init

bool sql_init_meta_database(bool in_memory, netdata_database_trouble_t *trouble)
{
    return netdata_database_open_meta(nd_bytes_of_text(in_memory ? NULL : netdata_configured_cache_dir), trouble);
}

// Metadata functions

// Structure to hold a single label entry for collection
struct label_entry {
    STRING *name;
    STRING *value;
    RRDLABEL_SRC ls;
};

// Context for label collection callback (no I/O, just data collection)
struct label_collect_ctx {
    struct label_entry *entries;
    size_t count;
    size_t capacity;
};

#define LABEL_COLLECT_INITIAL_CAPACITY 64

// Callback to collect labels into an array (no SQLite I/O while spinlock is held)
static int collect_label_callback(STRING *name, STRING *value, RRDLABEL_SRC ls, void *data)
{
    struct label_collect_ctx *ctx = data;

    if (unlikely(!name || !value))
        return 1;

    // Grow array if needed
    if (ctx->count >= ctx->capacity) {
        ctx->capacity *= 2;
        ctx->entries = reallocz(ctx->entries, ctx->capacity * sizeof(*ctx->entries));
    }

    // Keep a reference to the interned label strings (no copies)
    ctx->entries[ctx->count].name = string_dup(name);
    ctx->entries[ctx->count].value = string_dup(value);
    ctx->entries[ctx->count].ls = ls;
    ctx->count++;

    return 1;
}

static bool store_claim_id(const uint8_t *host_id, const uint8_t *claim_id)
{
    bool is_stored = netdata_database_store_claim(host_id, claim_id);
    if (unlikely(!is_stored))
        error_report("Failed to store host claim id");
    return is_stored;
}

//
// Store host and host system info information in the database
static bool store_host_metadata(RRDHOST *host)
{
    RRDHOST_METADATA_IDENTITY identity = rrdhost_metadata_identity_acquire(host);
    RRDHOST_TZ host_tz = rrdhost_tz_get(host);

    netdata_database_node_t node = {
        .hostname = nd_bytes_of_string(identity.common.hostname),
        .registry_hostname = nd_bytes_of_string(identity.registry_hostname),
        .os = nd_bytes_of_string(identity.os),
        .timezone = nd_bytes_of_text(host_tz.timezone),
        .abbrev_timezone = nd_bytes_of_text(host_tz.abbrev_timezone),
        .program_name = nd_bytes_of_string(identity.common.prog_name),
        .program_version = nd_bytes_of_string(identity.common.prog_version),
        .update_every = host->rrd_update_every,
        .utc_offset = host_tz.utc_offset,
        .hops = rrdhost_ingestion_hops(host),
        .memory_mode = host->rrd_memory_mode,
        .entries = host->rrd_history_entries,
        .has_health = netdata_health_is_host_on(host),
        .last_connected_s = host->stream.snd.status.last_connected,
    };
    uuid_copy(node.uuid, host->host_id.uuid);
    bool is_stored = netdata_database_store_node(&node);

    rrdhost_metadata_identity_release(&identity);
    rrdhost_tz_free(&host_tz);
    return is_stored;
}

struct host_sysinfo {
    netdata_database_info_t info[RRDHOST_SYSTEM_INFO_KEY_COUNT];
    size_t count;
};

static int add_host_sysinfo_key_value(const char *name, const char *value, void *data)
{
    struct host_sysinfo *all = data;
    if (unlikely(all->count == RRDHOST_SYSTEM_INFO_KEY_COUNT))
        return 0;

    all->info[all->count++] = (netdata_database_info_t){
        .key = nd_bytes_of_text(name),
        .value = nd_bytes_of_text(value ? value : "unknown"),
    };
    return 1;
}

static bool store_host_systeminfo(RRDHOST *host)
{
    spinlock_lock(&host->rrdhost_update_lock);
    struct rrdhost_system_info *system_info = rrdhost_system_info_dup(host->system_info);
    spinlock_unlock(&host->rrdhost_update_lock);

    if (unlikely(!system_info))
        return true;

    struct host_sysinfo all = { .count = 0 };
    bool are_all = rrdhost_system_info_foreach(system_info, add_host_sysinfo_key_value, &all) == RRDHOST_SYSTEM_INFO_KEY_COUNT;
    bool is_stored = netdata_database_store_node_info(host->host_id.uuid, all.info, all.count);
    rrdhost_system_info_free(system_info);

    return are_all && is_stored;
}

static bool clean_up_goes_on(void)
{
    return !SHUTDOWN_REQUESTED(&meta_config);
}

static void clean_up_leftovers(void)
{
    static const size_t events[] = {
        [NETDATA_DATABASE_LEFTOVER_DIMENSIONS] = UV_EVENT_DIMENSION_CLEANUP,
        [NETDATA_DATABASE_LEFTOVER_CHARTS] = UV_EVENT_CHART_CLEANUP,
        [NETDATA_DATABASE_LEFTOVER_CHART_LABELS] = UV_EVENT_CHART_LABEL_CLEANUP,
    };

    netdata_database_leftover_t what;
    if (!netdata_database_clean_up_is_due(&what))
        return;

    worker_is_busy(events[what]);
    netdata_database_clean_up(what, clean_up_goes_on);
    worker_is_idle();
}

static void cleanup_health_log(struct meta_config_s *config)
{
    static time_t next_execution_t = 0;

    time_t now = now_realtime_sec();

    if (!next_execution_t)
        next_execution_t = nd_time_t_add_saturating(now, METADATA_MAINTENANCE_FIRST_CHECK);

    if (next_execution_t && next_execution_t > now)
        return;

    next_execution_t = nd_time_t_add_saturating(now, METADATA_HEALTH_LOG_INTERVAL);

    RRDHOST *host;
    worker_is_busy(UV_EVENT_HEALTH_LOG_CLEANUP);

    dfe_start_reentrant(rrdhost_root_index, host)
    {
        // the walk keeps the item, not the host, see nd_agent_host_pin()
        rrd_rdlock();
        bool pinned = rrdhost_find_by_guid(host_dfe.name) == host && rrdhost_pin_try(host);
        rrd_rdunlock();
        if (likely(pinned)) {
            netdata_health_clean_log(host);
            rrdhost_pin_release(host);
        }
        if (unlikely(SHUTDOWN_REQUESTED(config)))
            break;
    }
    dfe_done(host);

    if (unlikely(SHUTDOWN_REQUESTED(config))) {
        worker_is_idle();
        return;
    }

    netdata_database_clean_health();
    worker_is_idle();
}

//
// EVENT LOOP STARTS HERE
//


static bool metadata_enq_cmd(cmd_data_t *cmd, bool wait_on_full)
{
    if(unlikely(!__atomic_load_n(&meta_config.initialized, __ATOMIC_RELAXED)))
        return false;

    bool added = push_cmd(&meta_config.cmd_pool, (void *)cmd, wait_on_full);
    if (added)
        (void) uv_async_send(&meta_config.async);
    return added;
}

static cmd_data_t metadata_deq_cmd()
{
    cmd_data_t ret;
    ret.opcode = METADATA_DATABASE_NOOP;
    (void) pop_cmd(&meta_config.cmd_pool, (cmd_data_t *) &ret);
    return ret;
}

static void async_cb(uv_async_t *handle __maybe_unused)
{
    ;
}

#define TIMER_INITIAL_PERIOD_MS (1000)
#define TIMER_REPEAT_PERIOD_MS (1000)

#ifdef ENABLE_PROMQL
static void promql_timer_cb(uv_timer_t *handle __maybe_unused) { promql_operations_tick(); }
#endif

static void timer_cb(uv_timer_t *handle)
{
    struct meta_config_s *config = handle->data;
    if (__atomic_load_n(&config->metadata_check_after, __ATOMIC_RELAXED) < now_realtime_sec())
        config->store_metadata = true;
}

void run_metadata_cleanup(struct meta_config_s *config)
{
    static time_t next_context_list_cleanup = 0;

    time_t now = now_realtime_sec();

    if (!next_context_list_cleanup)
        next_context_list_cleanup = nd_time_t_add_saturating(now, 5);

    if (next_context_list_cleanup < now && netdata_database_log_is_short()) {
        RRDHOST *host;
        worker_is_busy(UV_EVENT_CTX_CLEANUP);
        dfe_start_reentrant(rrdhost_root_index, host) {
            netdata_database_clean_contexts(host->host_id.uuid, clean_up_goes_on);
            if (SHUTDOWN_REQUESTED(config) || !netdata_database_log_is_short())
                break;
        }
        dfe_done(host);
        worker_is_idle();
        next_context_list_cleanup = nd_time_t_add_saturating(now_realtime_sec(), METADATA_MAINTENANCE_CTX_CLEAN_REPEAT);
    }

    if (unlikely(SHUTDOWN_REQUESTED(config)))
        return;

    clean_up_leftovers();

    cleanup_health_log(config);

    if (unlikely(SHUTDOWN_REQUESTED(config)))
        return;

    netdata_database_shrink_meta();

    netdata_database_ask_for_checkpoint();
}

struct host_context_load_thread {
    ND_THREAD *thread;
    RRDHOST *host;
    bool busy;
    bool finished;
};

extern uv_sem_t ctx_sem;
static void restore_host_context(void *arg)
{
    struct host_context_load_thread *hclt = arg;
    RRDHOST *host = hclt->host;

    if (!host)
        return;

    if (unlikely(exit_initiated_get())) {
        __atomic_store_n(&hclt->finished, true, __ATOMIC_RELEASE);
        return;
    }

    usec_t started_ut = now_monotonic_usec(); (void)started_ut;
    rrdhost_load_rrdcontext_data(host, false);
    usec_t ended_ut = now_monotonic_usec(); (void)ended_ut;

    char load_duration[64];
    duration_snprintf(load_duration, sizeof(load_duration), (int64_t)(ended_ut - started_ut), "us", true);
    nd_log_daemon(NDLP_DEBUG, "Contexts for host %s loaded in %s", rrdhost_hostname(host), load_duration);

    rrdhost_flag_clear(host, RRDHOST_FLAG_PENDING_CONTEXT_LOAD);
    pulse_host_status(host, 0, 0); // this will detect the receiver status

    aclk_queue_node_info(host, false);

    if (IS_VIRTUAL_HOST_OS(host)) {
        uv_sem_post(&ctx_sem);
    }

    __atomic_store_n(&hclt->finished, true, __ATOMIC_RELEASE);
}

// freez() is a macro under NETDATA_TRACE_ALLOCATIONS, so it cannot be passed
// as a function pointer directly
static void judy_value_freez(void *value)
{
    freez(value);
}

static void judy_list_free(struct judy_list_t *list, void (*free_value)(void *value))
{
    if (!list)
        return;

    Word_t Index = 0;
    bool first = true;
    Pvoid_t *Pvalue;
    while ((Pvalue = JudyLFirstThenNext(list->JudyL, &Index, &first))) {
        if (*Pvalue)
            free_value(*Pvalue);
    }
    (void)JudyLFreeArray(&list->JudyL, PJE0);
    freez(list);
}

static void host_ctx_cleanup_free(void *value)
{
    struct host_ctx_cleanup_s *ctx_cleanup = value;
    string_freez(ctx_cleanup->context);
    freez(ctx_cleanup);
}

// Callback after scan of hosts is done
static void after_ctx_hosts_load(uv_work_t *req, int status __maybe_unused)
{
    worker_data_t *worker = req->data;
    struct meta_config_s *config = worker->config;
    config->ctx_load_running = false;
    return_worker(&config->worker_pool, worker);
}

static bool cleanup_finished_threads(struct host_context_load_thread *hclt, size_t max_thread_slots, bool wait, size_t *free_slot)
{
    if (!hclt)
        return false;

    bool found_slot = false;

    size_t loop_count = 20;
    while (loop_count--) {
        for (size_t index = 0; index < max_thread_slots; index++) {
            if (free_slot && false == __atomic_load_n(&(hclt[index].busy), __ATOMIC_ACQUIRE)) {
                found_slot = true;
                *free_slot = index;
                break;
            }
            if (__atomic_load_n(&(hclt[index].finished), __ATOMIC_RELAXED) ||
                (wait && __atomic_load_n(&(hclt[index].busy), __ATOMIC_ACQUIRE))) {

                int rc = nd_thread_join(hclt[index].thread);
                if (rc)
                    nd_log_daemon(NDLP_WARNING, "Failed to join thread, rc = %d", rc);
                __atomic_store_n(&(hclt[index].busy), false, __ATOMIC_RELEASE);
                __atomic_store_n(&(hclt[index].finished), false, __ATOMIC_RELEASE);
                found_slot = true;
                if (free_slot) {
                    *free_slot = index;
                    break;
                }
            }
        }
        if (found_slot || wait)
            break;
        sleep_usec(10 * USEC_PER_MS);
    }
    return found_slot || wait;
}

void reset_host_context_load_flag()
{
    RRDHOST *host;
    dfe_start_reentrant(rrdhost_root_index, host)
    {
        if(rrdhost_flag_check(host, RRDHOST_FLAG_PENDING_CONTEXT_LOAD)) {
            RRD_CONTEXT_LOAD_STATE expected = RRD_CONTEXT_LOAD_UNLOADED;
            __atomic_compare_exchange_n(&host->rrdctx.initial_load, &expected, RRD_CONTEXT_LOAD_UNAVAILABLE,
                                        false, __ATOMIC_RELEASE, __ATOMIC_RELAXED);
        }
        rrdhost_flag_clear(host, RRDHOST_FLAG_PENDING_CONTEXT_LOAD);
    }
    dfe_done(host);
}

// Dispatch one host context load to a free thread slot, or run it synchronously
static void ctx_load_one_host(
    struct host_context_load_thread *hclt,
    size_t max_threads,
    RRDHOST *host,
    size_t *async_exec,
    size_t *sync_exec)
{
    nd_log_daemon(NDLP_DEBUG, "Loading context for host %s", rrdhost_hostname(host));

    int rc = 0;
    size_t thread_index = 0;
    bool thread_found = cleanup_finished_threads(hclt, max_threads, false, &thread_index);
    if (thread_found) {
        __atomic_store_n(&hclt[thread_index].busy, true, __ATOMIC_RELAXED);
        hclt[thread_index].host = host;
        hclt[thread_index].thread = nd_thread_create("CTXLOAD", NETDATA_THREAD_OPTION_MANUAL_JOIN, restore_host_context, &hclt[thread_index]);
        rc = (hclt[thread_index].thread == NULL);
        *async_exec += (rc == 0);
        // if it failed, mark the thread slot as free
        if (rc)
            __atomic_store_n(&hclt[thread_index].busy, false, __ATOMIC_RELAXED);
    }
    // if single thread, thread creation failure or failure to find slot
    if (rc || !thread_found) {
        (*sync_exec)++;
        struct host_context_load_thread hclt_sync = {.host = host};
        restore_host_context(&hclt_sync);
    }
}

struct host_load_order {
    RRDHOST *host;
    time_t last_connected;
};

// most recently connected hosts first; a host with an invalidated
// last_connected (== 1) sorts last, when it was created in memory at all
// (unregistered ephemeral hosts with it are skipped at startup)
static int compare_host_load_order(const void *a, const void *b)
{
    const struct host_load_order *ha = a, *hb = b;
    if (ha->last_connected > hb->last_connected)
        return -1;
    if (ha->last_connected < hb->last_connected)
        return 1;
    return 0;
}

static void ctx_hosts_load(uv_work_t *req)
{
    register_libuv_worker_jobs();

    worker_data_t *worker = req->data;
    struct meta_config_s *config = worker->config;

    worker_is_busy(UV_EVENT_HOST_CONTEXT_LOAD);
    usec_t started_ut = now_monotonic_usec(); (void)started_ut;

    RRDHOST *host;

    size_t max_threads = netdata_conf_cpus();
    if (max_threads < 1)
        max_threads = 1;

    nd_log(NDLS_DAEMON, NDLP_DEBUG, "Using %zu threads for context loading", max_threads);
    struct host_context_load_thread *hclt = max_threads > 1 ? callocz(max_threads, sizeof(*hclt)) : NULL;

    size_t host_count = 0;
    size_t sync_exec = 0;
    size_t async_exec = 0;

    // vnodes first: ACLK initialization blocks up to 60s until every vnode
    // context is loaded (aclk-sync.c), so they must not wait behind the
    // (potentially large) set of archived children.
    dfe_start_reentrant(rrdhost_root_index, host) {
        if (!IS_VIRTUAL_HOST_OS(host))
            continue;

        if (!rrdhost_flag_check(host, RRDHOST_FLAG_PENDING_CONTEXT_LOAD))
            continue;

        if (unlikely(SHUTDOWN_REQUESTED(config)))
            break;

        ctx_load_one_host(hclt, max_threads, host, &async_exec, &sync_exec);
        host_count++;
    }
    dfe_done(host);

    // then every remaining pending host, ordered by last known connection time
    // (most recent first), dispatched to the thread pool in this one pass.
    //
    // The sort key is the last_connected timestamp loaded from the metadata DB
    // (aclk-sync.c). A live child cannot refresh it here: while a host carries
    // RRDHOST_FLAG_PENDING_CONTEXT_LOAD its streaming reconnects are rejected
    // (stream-receiver-connection.c) and rrdhost_find_or_create() skips
    // rrdhost_update() (rrdhost.c), so the reconnect does not refresh the host
    // status. So the stored DB timestamp is the only signal available here, and
    // it is the intended prioritization signal: the hosts most recently connected
    // before this restart are the ones most likely to reconnect and be queried
    // first.
    //
    // Storing raw RRDHOST* past dfe_done() is safe because a host cannot be freed
    // while it carries PENDING_CONTEXT_LOAD: archived hosts are all created before
    // this work is queued (aclk_synchronization_init), a concurrent reconnect does
    // not free the host (rrdhost_find_or_create() only frees on a memory-mode
    // mismatch, and skips even that while the flag is set), the orphan reaper
    // skips such hosts (rrdhost_should_be_cleaned_up), and remove-stale-node
    // refuses to unregister them (remove_ephemeral_host).
    if (!SHUTDOWN_REQUESTED(config)) {
        size_t size = 0, used = 0;
        struct host_load_order *order = NULL;

        dfe_start_reentrant(rrdhost_root_index, host) {
            if (IS_VIRTUAL_HOST_OS(host))
                continue;

            if (!rrdhost_flag_check(host, RRDHOST_FLAG_PENDING_CONTEXT_LOAD))
                continue;

            if (used == size) {
                size = size ? size * 2 : 256;
                order = reallocz(order, size * sizeof(*order));
            }
            order[used] = (struct host_load_order){
                .host = host,
                .last_connected = host->stream.snd.status.last_connected,
            };
            used++;
        }
        dfe_done(host);

        if (used)
            qsort(order, used, sizeof(*order), compare_host_load_order);

        for (size_t i = 0; i < used; i++) {
            if (unlikely(SHUTDOWN_REQUESTED(config)))
                break;

            ctx_load_one_host(hclt, max_threads, order[i].host, &async_exec, &sync_exec);
            host_count++;
        }

        freez(order);
    }

    cleanup_finished_threads(hclt, max_threads, true, NULL);

    usec_t ended_ut = now_monotonic_usec(); (void)ended_ut;
    char load_duration[64];
    duration_snprintf(load_duration, sizeof(load_duration), (int64_t)(ended_ut - started_ut), "us", true);

    nd_log_daemon(
        NDLP_INFO,
        "Contexts for %zu hosts loaded: %zu delegated to %zu threads, %zu handled directly, in %s.",
        host_count,
        async_exec,
        max_threads,
        sync_exec,
        load_duration);

    freez(hclt);
    worker_is_idle();
}

// Callback after scan of hosts is done
#ifdef NETDATA_RUST_AGENT_TESTS
// the scenario that waits for the end of the scan that it asked for, or NULL
static struct completion *scan_for_scenario = NULL;
#endif

static void after_metadata_hosts(uv_work_t *req, int status __maybe_unused)
{
    worker_data_t *worker = req->data;
    struct meta_config_s *config = worker->config;

    config->metadata_running = false;
    return_worker(&config->worker_pool, worker);

#ifdef NETDATA_RUST_AGENT_TESTS
    if (scan_for_scenario) {
        struct completion *ended = scan_for_scenario;
        scan_for_scenario = NULL;
        completion_mark_complete(ended);
    }
#endif
}

#ifdef NETDATA_RUST_AGENT_TESTS
static bool scenario_lets_scan_begin(struct meta_config_s *config, enum metadata_opcode opcode, cmd_data_t *cmd)
{
    if (opcode == METADATA_STORE)
        return !netdata_health_play_decides_scans();

    if (config->metadata_running) {
        // that scan began before this command, and may lack rows that were waiting
        (void) metadata_enq_cmd(cmd, true);
        return false;
    }

    scan_for_scenario = (struct completion *)cmd->param[0];
    return true;
}

// Saves what waits now, and returns when that is done. The command goes behind the rows that wait.
void metadata_scan_for_scenario(void)
{
    struct completion ended;
    completion_init(&ended);
    cmd_data_t cmd = { .opcode = METADATA_STORE_FOR_SCENARIO, .param = { &ended } };
    if (metadata_enq_cmd(&cmd, true))
        completion_wait_for(&ended);
    completion_destroy(&ended);
}
#endif

// Rows of it are lost, and nobody knows any more of which charts.
static void charts_store_again(RRDHOST *host)
{
    RRDSET *st;
    rrdset_foreach_reentrant(st, host) {
        st->rrdlabels_last_saved_version = rrdlabels_version(st->rrdlabels) - 1;
        rrdset_flag_set(st, RRDSET_FLAG_METADATA_UPDATE);

        RRDDIM *rd;
        rrddim_foreach_read(rd, st)
            rrddim_flag_set(rd, RRDDIM_FLAG_METADATA_UPDATE);
        rrddim_foreach_done(rd);
    }
    rrdset_foreach_done(st);
}

// The labels of the chart that is stored now, each with references to its two texts. The memory is used again for the next chart.
struct chart_labels {
    netdata_database_label_t *labels;
    STRING **texts;
    size_t count;
    size_t size;
};

// Comes under the lock of the labels, so nothing is stored here.
static int add_chart_label(STRING *name, STRING *value, RRDLABEL_SRC ls, void *data)
{
    struct chart_labels *chart = data;

    if (unlikely(!name || !value))
        return 1;

    if (chart->count == chart->size) {
        chart->size = chart->size ? chart->size * 2 : 64;
        chart->labels = reallocz(chart->labels, chart->size * sizeof(*chart->labels));
        chart->texts = reallocz(chart->texts, chart->size * 2 * sizeof(*chart->texts));
    }

    chart->texts[chart->count * 2] = string_dup(name);
    chart->texts[chart->count * 2 + 1] = string_dup(value);
    chart->labels[chart->count++] = (netdata_database_label_t){
        .key = nd_bytes_of_string(name),
        .value = nd_bytes_of_string(value),
        .source = (int64_t)(ls & ~(RRDLABEL_FLAG_INTERNAL)),
    };
    return 1;
}

static bool store_chart_labels(netdata_database_scan_t *scan, RRDSET *st, struct chart_labels *chart)
{
    uint32_t version = rrdlabels_version(st->rrdlabels);
    if (version == st->rrdlabels_last_saved_version)
        return true;

    chart->count = 0;
    rrdlabels_walkthrough_read_string(st->rrdlabels, add_chart_label, chart);

    bool is_stored = !chart->count || netdata_database_store_chart_labels(scan, st->chart_uuid, chart->labels, chart->count);
    if (likely(is_stored))
        st->rrdlabels_last_saved_version = version;

    for (size_t i = 0; i < chart->count * 2; i++)
        string_freez(chart->texts[i]);
    return is_stored;
}

static bool store_chart(netdata_database_scan_t *scan, RRDSET *st)
{
    // its collector can replace them meanwhile
    STRING *family = rrdset_text_dup(st, &st->family);
    STRING *context = rrdset_text_dup(st, &st->context);
    STRING *title = rrdset_text_dup(st, &st->title);
    STRING *units = rrdset_text_dup(st, &st->units);
    STRING *plugin = rrdset_text_dup(st, &st->plugin_name);
    STRING *module = rrdset_text_dup(st, &st->module_name);

    netdata_database_live_chart_t chart = {
        .kind = nd_bytes_of_string(st->parts.type),
        .id = nd_bytes_of_string(st->parts.id),
        .name = nd_bytes_of_string(st->parts.name),
        .family = nd_bytes_of_string(family),
        .context = nd_bytes_of_string(context),
        .title = nd_bytes_of_string(title),
        .units = nd_bytes_of_string(units),
        .plugin = nd_bytes_of_string(plugin),
        .module = nd_bytes_of_string(module),
        .priority = st->priority,
        .update_every = st->update_every,
        .chart_type = st->chart_type,
        .memory_mode = st->rrd_memory_mode,
        .entries = st->db.entries,
    };
    uuid_copy(chart.uuid, st->chart_uuid);
    bool is_stored = netdata_database_store_chart(scan, &chart);

    string_freez(family);
    string_freez(context);
    string_freez(title);
    string_freez(units);
    string_freez(plugin);
    string_freez(module);
    return is_stored;
}

static bool store_dimension(netdata_database_scan_t *scan, RRDDIM *rd)
{
    // its collector can replace it meanwhile
    STRING *name = rrdset_text_dup(rd->rrdset, &rd->name);
    netdata_database_live_dimension_t dimension = {
        .id = nd_bytes_of_string(rd->id),
        .name = nd_bytes_of_string(name),
        .multiplier = rd->multiplier,
        .divisor = rd->divisor,
        .algorithm = rd->algorithm,
        .is_hidden = rrddim_option_check(rd, RRDDIM_OPTION_HIDDEN),
    };
    uuid_copy(dimension.chart, rd->rrdset->chart_uuid);
    // nobody would find it again without an id
    bool is_done = !uuidmap_uuid(rd->uuid, dimension.uuid) || netdata_database_store_dimension(scan, &dimension);

    string_freez(name);
    return is_done;
}

// The passes over the hosts that have pending metadata.
typedef enum {
    METADATA_PASS_WORKER,       // the periodic scan: stores everything, until a shutdown is requested
    METADATA_PASS_FINAL_HOSTS,  // shutdown: stores only the records of the hosts, for all hosts
    METADATA_PASS_FINAL_CHARTS, // shutdown: stores what is left, until the deadline
} METADATA_PASS;

static bool metadata_pass_should_stop(struct meta_config_s *config, METADATA_PASS pass, usec_t deadline_ut)
{
    switch (pass) {
        case METADATA_PASS_WORKER:
            return SHUTDOWN_REQUESTED(config);

        case METADATA_PASS_FINAL_CHARTS:
            return deadline_ut && now_monotonic_usec() >= deadline_ut;

        case METADATA_PASS_FINAL_HOSTS:
        default:
            return false;
    }
}

// Returns false when it had to stop before storing everything; the host is then still marked as pending.
static bool metadata_scan_host(struct meta_config_s *config, RRDHOST *host, METADATA_PASS pass, usec_t deadline_ut)
{
    // Until its end this thread has the turn to write netdata-meta.db, so nothing here may write it in another way.
    netdata_database_scan_t *scan = netdata_database_begin_scan(host->host_id.uuid);
    // the Agent runs without the database when it cannot be opened and the metrics are not in dbengine
    if (unlikely(!scan))
        return true;

    bool is_worker = pass == METADATA_PASS_WORKER;
    bool stopped = false;

    static bool skip_models = false;
    RRDSET *st;
    struct chart_labels labels = { 0 };

    bool load_ml_models = is_worker;

    bool host_need_recheck = false;

    rrdset_foreach_reentrant(st, host) {

        netdata_database_let_others_write(scan);

        // when the scan has to stop, re-mark the host as pending (the caller
        // cleared its flag): after a normal scan that a shutdown interrupted,
        // the final flush picks it up and completes the remaining charts
        if (metadata_pass_should_stop(config, pass, deadline_ut)) {
            stopped = true;
            break;
        }

        if(rrdset_flag_check(st, RRDSET_FLAG_METADATA_UPDATE)) {

            rrdset_flag_clear(st, RRDSET_FLAG_METADATA_UPDATE);

            if (is_worker)
                worker_is_busy(UV_EVENT_STORE_CHART);

            if (unlikely(!store_chart_labels(scan, st, &labels))) {
                host_need_recheck = true;
                rrdset_flag_set(st, RRDSET_FLAG_METADATA_UPDATE);
                error_report("METADATA: 'host:%s': Failed to update labels for chart %s", rrdhost_hostname(host), rrdset_name(st));
            }

            if (unlikely(!store_chart(scan, st))) {
                host_need_recheck = true;
                rrdset_flag_set(st, RRDSET_FLAG_METADATA_UPDATE);
                error_report(
                    "METADATA: 'host:%s': Failed to store metadata for chart %s",
                    rrdhost_hostname(host),
                    rrdset_name(st));
            }
            if (is_worker)
                worker_is_idle();
        }

        RRDDIM *rd;
        rrddim_foreach_read(rd, st) {
            netdata_database_let_others_write(scan);

            if (load_ml_models) {
                if (rrddim_flag_check(rd, RRDDIM_FLAG_ML_MODEL_LOAD)) {
                    rrddim_flag_clear(rd, RRDDIM_FLAG_ML_MODEL_LOAD);
                    if (likely(!skip_models)) {
                        if (is_worker)
                            worker_is_busy(UV_EVENT_METADATA_ML_LOAD);

                        ml_loading_t loading = ml_dimension_load_models(rd);
                        skip_models = loading == ML_LOADING_NEVER;
                        if (loading == ML_LOADING_LATER) {
                            // the next scan asks for this one and for all that follow
                            rrddim_flag_set(rd, RRDDIM_FLAG_ML_MODEL_LOAD);
                            load_ml_models = false;
                            host_need_recheck = true;
                        }

                        if (is_worker)
                            worker_is_idle();
                    }
                }
            }

            if(likely(!rrddim_flag_check(rd, RRDDIM_FLAG_METADATA_UPDATE)))
                continue;

            // a chart may have too many dimensions to check the deadline only between charts
            if (!is_worker && metadata_pass_should_stop(config, pass, deadline_ut)) {
                stopped = true;
                break;
            }

            rrddim_flag_clear(rd, RRDDIM_FLAG_METADATA_UPDATE);

            if (rrddim_option_check(rd, RRDDIM_OPTION_HIDDEN))
                rrddim_flag_set(rd, RRDDIM_FLAG_META_HIDDEN);
            else
                rrddim_flag_clear(rd, RRDDIM_FLAG_META_HIDDEN);

            if (is_worker)
                worker_is_busy(UV_EVENT_STORE_DIMENSION);

            if (unlikely(!store_dimension(scan, rd))) {
                host_need_recheck = true;
                rrddim_flag_set(rd, RRDDIM_FLAG_METADATA_UPDATE);
                error_report(
                    "METADATA: 'host:%s': Failed to store dimension metadata for chart %s. dimension %s",
                    rrdhost_hostname(host),
                    rrdset_name(st),
                    rrddim_name(rd));
            }

            if (is_worker)
                worker_is_idle();
        }
        rrddim_foreach_done(rd);
    }
    rrdset_foreach_done(st);

    if (unlikely(!netdata_database_end_scan(scan))) {
        host_need_recheck = true;
        charts_store_again(host);
        error_report("METADATA: 'host:%s': Failed to store its charts, they are stored again", rrdhost_hostname(host));
    }
    if (host_need_recheck || stopped)
        rrdhost_flag_set(host,RRDHOST_FLAG_METADATA_UPDATE);

    freez(labels.labels);
    freez(labels.texts);

    return !stopped;
}


static void store_host_and_system_info(RRDHOST *host)
{
    rrdhost_flag_clear(host, RRDHOST_FLAG_METADATA_INFO);

    if (unlikely(!store_host_systeminfo(host))) {
        error_report("METADATA: 'host:%s': Failed to store host updated system information in the database", rrdhost_hostname(host));
        rrdhost_flag_set(host, RRDHOST_FLAG_METADATA_INFO | RRDHOST_FLAG_METADATA_UPDATE);
    }

    if (unlikely(!store_host_metadata(host))) {
        error_report("METADATA: 'host:%s': Failed to store host info in the database", rrdhost_hostname(host));
        rrdhost_flag_set(host, RRDHOST_FLAG_METADATA_INFO | RRDHOST_FLAG_METADATA_UPDATE);
    }
}

static void do_pending_uuid_deletion(struct judy_list_t *pending_uuid_deletion)
{
    if (!pending_uuid_deletion)
        return;

    worker_is_busy(UV_EVENT_UUID_DELETION);

    usec_t started_ut = now_monotonic_usec(); (void)started_ut;

    size_t entries = pending_uuid_deletion->count;
    nd_uuid_t *uuids = mallocz((entries + 1) * sizeof(*uuids));
    size_t count = 0;
    Word_t Index = 0;
    bool first = true;
    Pvoid_t *Pvalue;
    while (count < entries && (Pvalue = JudyLFirstThenNext(pending_uuid_deletion->JudyL, &Index, &first))) {
        if (*Pvalue)
            uuid_copy(uuids[count++], *(nd_uuid_t *)*Pvalue);
    }

    // Every queued uuid came from the free path (rrddim_delete_callback)
    // for a dimension with no persistent retention. When dbengine is
    // disabled AND there are no dbengine datafiles on disk, this is a
    // pure in-memory agent (ram/alloc/none) that could never clean up
    // otherwise, so trust the free-path enqueue. If dbengine datafiles
    // exist (an agent temporarily
    // switched dbengine -> ram/alloc), the uuid may still back on-disk
    // data, so keep the row. dbengine-enabled agents keep the retention
    // re-check, which also guards the replication/backfill race.
    bool are_gone = !dbengine_enabled && !dbengine_datafiles_present;
    netdata_database_delete_dimensions(uuids, count, are_gone, clean_up_goes_on);
    freez(uuids);
    judy_list_free(pending_uuid_deletion, judy_value_freez);

    usec_t ended_ut = now_monotonic_usec(); (void)ended_ut;
    nd_log_daemon(
        NDLP_DEBUG,
        "Processed %zu dimension delete items in %0.2f ms",
        entries,
        (double)(ended_ut - started_ut) / USEC_PER_MS);

    worker_is_idle();
}

static void store_ctx_cleanup_list(struct judy_list_t *pending_ctx_cleanup_list)
{
    if (!pending_ctx_cleanup_list)
        return;

    worker_is_busy(UV_EVENT_CTX_CLEANUP_SCHEDULE);

    usec_t started_ut = now_monotonic_usec(); (void)started_ut;

    size_t entries = pending_ctx_cleanup_list->count;
    netdata_database_context_of_host_t *contexts = mallocz((entries + 1) * sizeof(*contexts));
    size_t count = 0;
    Word_t Index = 0;
    bool first = true;
    Pvoid_t *Pvalue;
    while (count < entries && (Pvalue = JudyLFirstThenNext(pending_ctx_cleanup_list->JudyL, &Index, &first))) {
        struct host_ctx_cleanup_s *ctx_cleanup = *Pvalue;
        if (!ctx_cleanup)
            continue;

        uuid_copy(contexts[count].host, ctx_cleanup->host_uuid);
        contexts[count++].context = nd_bytes_of_string(ctx_cleanup->context);
    }

    netdata_database_schedule_contexts(contexts, count, clean_up_goes_on);
    freez(contexts);
    judy_list_free(pending_ctx_cleanup_list, host_ctx_cleanup_free);

    usec_t ended_ut = now_monotonic_usec(); (void)ended_ut;
    nd_log_daemon(
        NDLP_DEBUG,
        "Stored %zu host context cleanup items in %0.2f ms",
        entries,
        (double)(ended_ut - started_ut) / USEC_PER_MS);

    worker_is_idle();
}

static void store_alert_transitions(void)
{
    worker_is_busy(UV_EVENT_STORE_ALERT_TRANSITIONS);

    usec_t started_ut = now_monotonic_usec(); (void)started_ut;
    size_t entries = netdata_health_save_waiting(false);
    usec_t ended_ut = now_monotonic_usec(); (void)ended_ut;
    if (entries)
        nd_log(
            NDLS_DAEMON,
            NDLP_DEBUG,
            "Stored and processed %zu alert transitions in %0.2f ms",
            entries,
            (double)(ended_ut - started_ut) / USEC_PER_MS);

    worker_is_idle();
}

static void meta_store_host_labels(RRDHOST *host)
{
    rrdhost_flag_clear(host, RRDHOST_FLAG_METADATA_LABELS);

    // The labels have a spinlock, so nothing is stored during the walk.
    struct label_collect_ctx all = {
        .entries = mallocz(LABEL_COLLECT_INITIAL_CAPACITY * sizeof(*all.entries)),
        .count = 0,
        .capacity = LABEL_COLLECT_INITIAL_CAPACITY,
    };
    if (likely(host->rrdlabels))
        rrdlabels_walkthrough_read_string(host->rrdlabels, collect_label_callback, &all);

    netdata_database_label_t *labels = mallocz(all.capacity * sizeof(*labels));
    for (size_t i = 0; i < all.count; i++)
        labels[i] = (netdata_database_label_t){
            .key = nd_bytes_of_string(all.entries[i].name),
            .value = nd_bytes_of_string(all.entries[i].value),
            .source = (int)(all.entries[i].ls & ~(RRDLABEL_FLAG_INTERNAL)),
        };

    if (unlikely(!netdata_database_store_node_labels(host->host_id.uuid, labels, all.count))) {
        error_report("METADATA: 'host:%s': failed to store host labels", rrdhost_hostname(host));
        rrdhost_flag_set(host, RRDHOST_FLAG_METADATA_LABELS | RRDHOST_FLAG_METADATA_UPDATE);
    }

    for (size_t i = 0; i < all.count; i++) {
        string_freez(all.entries[i].name);
        string_freez(all.entries[i].value);
    }
    freez(all.entries);
    freez(labels);
}

static void store_host_claim_id(RRDHOST *host)
{
    rrdhost_flag_clear(host, RRDHOST_FLAG_METADATA_CLAIMID);
    ND_UUID uuid = claim_id_get_uuid();
    if (unlikely(!store_claim_id(host->host_id.uuid, UUIDiszero(uuid) ? NULL : uuid.uuid)))
        rrdhost_flag_set(host, RRDHOST_FLAG_METADATA_CLAIMID | RRDHOST_FLAG_METADATA_UPDATE);
}

void store_host_info_and_metadata(RRDHOST *host)
{
    // Store labels (if needed)
    if (unlikely(rrdhost_flag_check(host, RRDHOST_FLAG_METADATA_LABELS)))
        meta_store_host_labels(host);

    // Store claim id (if needed)
    if (unlikely(rrdhost_flag_check(host, RRDHOST_FLAG_METADATA_CLAIMID)))
        store_host_claim_id(host);

    // Store host and system info (if needed);
    if (rrdhost_flag_check(host, RRDHOST_FLAG_METADATA_INFO))
        store_host_and_system_info(host);
}

// Returns false when it had to stop before storing everything.
static bool store_hosts_metadata(struct meta_config_s *config, METADATA_PASS pass, usec_t deadline_ut)
{
    bool is_worker = pass == METADATA_PASS_WORKER;
    RRDHOST *host;
    size_t host_count = 0;
    usec_t started_ut = now_monotonic_usec();
    if (pass == METADATA_PASS_FINAL_CHARTS) {
        dfe_start_reentrant(rrdhost_root_index, host) {
            host_count++;
        }
        dfe_done(host);
        if (!host_count)
            host_count = 1; // avoid division by zero
    }

    size_t count = 0;
    DICTFE host_dfe = {
        .dict = rrdhost_root_index,
        .rw = DICTIONARY_LOCK_REENTRANT,
    };

    bool first = true;
    bool stop = false;
    while (!stop) {
        // The global lock bridges the linked dictionary value to its per-host lifetime lock.
        rrd_rdlock();
        host = first ? dictionary_foreach_start_rw(&host_dfe) : dictionary_foreach_next(&host_dfe);
        first = false;

        if (!host_dfe.item && !host) {
            rrd_rdunlock();
            break;
        }

        count++;
        bool host_locked = false;
        bool report_progress = false;
        if (!rrdhost_flag_check(host, RRDHOST_FLAG_ARCHIVED) && rrdhost_flag_check(host, RRDHOST_FLAG_METADATA_UPDATE)) {
            host_locked = rw_spinlock_tryread_lock(&host->metadata_lifetime_lock);
            if (host_locked) {
                // Check this before clearing the pending flag, so the final scan can pick it up.
                if (metadata_pass_should_stop(config, pass, deadline_ut))
                    stop = true;
                else if (pass != METADATA_PASS_FINAL_HOSTS) {
                    rrdhost_flag_clear(host, RRDHOST_FLAG_METADATA_UPDATE);
                    report_progress = !is_worker;
                }
            }
        }

        rrd_rdunlock();

        if (host_locked) {
            if (!stop) {
                if (is_worker)
                    worker_is_busy(UV_EVENT_STORE_HOST);

                // store labels, claim_id, host and system info (if needed)
                store_host_info_and_metadata(host);

                if (is_worker)
                    worker_is_idle();

                if (pass != METADATA_PASS_FINAL_HOSTS)
                    stop = !metadata_scan_host(config, host, pass, deadline_ut);
            }

            rw_spinlock_read_unlock(&host->metadata_lifetime_lock);
        }

        if (report_progress && !stop)
            nd_log_daemon(NDLP_INFO, "METADATA: Progress of metadata storage: %6.2f%% completed", (100.0 * count / host_count));
    }
    dictionary_foreach_done(&host_dfe);

    if (pass == METADATA_PASS_FINAL_CHARTS && !stop) {
        COMPUTE_DURATION(report_duration, "us", started_ut, now_monotonic_usec());
        nd_log_daemon(
            NDLP_INFO,
            "METADATA: Progress of metadata storage: %6.2f%% completed in %s",
            (100.0 * count / host_count),
            report_duration);
    }

    return !stop;
}

static bool hosts_have_pending_metadata(void)
{
    bool pending = false;
    RRDHOST *host;

    rrd_rdlock();
    dfe_start_read(rrdhost_root_index, host) {
        if (!rrdhost_flag_check(host, RRDHOST_FLAG_ARCHIVED) && rrdhost_flag_check(host, RRDHOST_FLAG_METADATA_UPDATE)) {
            pending = true;
            break;
        }
    }
    dfe_done(host);
    rrd_rdunlock();

    return pending;
}

#define FINAL_FLUSH_MIN_SECONDS (5)           // a flush that starts late gets this much, because it may have little to store

// When the final flush must stop storing charts and dimensions, given when the shutdown will be aborted (0 = never).
static usec_t metadata_final_flush_deadline_ut(usec_t abort_ut, usec_t now_ut)
{
    if (!abort_ut)
        return 0;

    // the monotonic clock may have just started: do not wrap, and do not return zero
    const usec_t reserve_ut = DATABASES_CLOSE_SECONDS * USEC_PER_SEC;
    // it gets that, but never what the steps after the databases need
    const usec_t min_reserve_ut = DATABASES_RESERVE_SECONDS * USEC_PER_SEC;
    usec_t deadline_ut = abort_ut > reserve_ut ? abort_ut - reserve_ut : 1;
    usec_t latest_ut = abort_ut > min_reserve_ut ? abort_ut - min_reserve_ut : 1;
    usec_t late_ut = MIN(now_ut + FINAL_FLUSH_MIN_SECONDS * USEC_PER_SEC, latest_ut);

    return MAX(deadline_ut, late_ut);
}

// The last chance to store the metadata of hosts that connected, and charts that were created, after the last scan.
// On a slow disk this may need more time than the shutdown has before it is aborted (abort_ut, 0 = never), so the
// charts and the dimensions are stored only until a deadline. The records of the hosts are always stored, and first.
// Returns false when there is no time left to close the databases.
static bool store_hosts_metadata_final(struct meta_config_s *config, usec_t abort_ut)
{
    // When there is nothing to store, do not touch the database: the shutdown may have given up on a thread that is
    // still using it, and we would wait for that thread.
    if (!hosts_have_pending_metadata())
        return true;

    // A checkpoint of the WAL may take long on a slow disk, and it cannot be interrupted. The WAL is checkpointed when the
    // database is closed, or replayed on the next start. The agent may also run without a metadata database.
    if (!netdata_database_keep_meta_log())
        return true;

    usec_t deadline_ut = metadata_final_flush_deadline_ut(abort_ut, now_monotonic_usec());

    (void)store_hosts_metadata(config, METADATA_PASS_FINAL_HOSTS, 0);

    if (!store_hosts_metadata(config, METADATA_PASS_FINAL_CHARTS, deadline_ut)) {
        nd_log_daemon(
            NDLP_WARNING,
            "METADATA: the shutdown is running out of time, so some chart and dimension metadata may not have been stored. "
            "The history of newly created metrics may not be available after the restart.");
        return false;
    }

    return databases_have_time_to_close(abort_ut);
}

#define SERVICE_HEARTBEAT 10
void run_maintenace();

// Worker thread to scan hosts for pending metadata to store
static void start_metadata_hosts(uv_work_t *req)
{
    static time_t next_maintenance_check = 0;
    register_libuv_worker_jobs();

    time_t now = now_realtime_sec();
    if (now> next_maintenance_check) {
        run_maintenace();
        next_maintenance_check = nd_time_t_add_saturating(now, SERVICE_HEARTBEAT);
    }

    // with the ends of the alerts whose charts were just freed: health does not evaluate their node before
    store_alert_transitions();

    worker_data_t *worker = req->data;
    struct meta_config_s *config = worker->config;

    usec_t all_started_ut = now_monotonic_usec();

    rrdcontext_write_queued(false, false);

    // This helper already skips database scheduling once shutdown starts, but it
    // still has to release the worker-owned Judy list on that path.
    store_ctx_cleanup_list((struct judy_list_t *)worker->pending_ctx_cleanup_list);

    // Process queued dimension deletions BEFORE storing host metadata. A
    // dimension can be freed (which enqueues its uuid here) and then re-created
    // reusing the same uuid; if we stored first and deleted after, the queued
    // delete would wipe the freshly stored metadata of the now-live dimension
    // (and RRDDIM_FLAG_METADATA_UPDATE would already be cleared, so it would not
    // be re-stored). Deleting first and storing after keeps the live dimension's
    // metadata.
    // This helper already skips dimension deletion once shutdown starts, but it
    // still has to release the worker-owned Judy list on that path.
    do_pending_uuid_deletion((struct judy_list_t *)worker->pending_uuid_deletion);

    worker_is_busy(UV_EVENT_METADATA_STORE);

    (void)store_hosts_metadata(config, METADATA_PASS_WORKER, 0);

    COMPUTE_DURATION(report_duration, "us", all_started_ut, now_monotonic_usec());
    nd_log_daemon(NDLP_DEBUG, "Checking all hosts completed in %s", report_duration);

    if (!SHUTDOWN_REQUESTED(config)) {
        run_metadata_cleanup(config);
    }

    __atomic_store_n(
        &config->metadata_check_after,
        nd_time_t_add_saturating(now_realtime_sec(), METADATA_HOST_CHECK_INTERVAL),
        __ATOMIC_RELAXED);
    worker_is_idle();
}

#define EVENT_LOOP_NAME "METASYNC"

#define MAX_SHUTDOWN_TIMEOUT_SECONDS (15)
#define SHUTDOWN_SLEEP_INTERVAL_MS (100)
#define CMD_POOL_SIZE (32768)

static void metadata_event_loop(void *arg)
{
    struct meta_config_s *config = arg;
    uv_thread_set_name_np(EVENT_LOOP_NAME);
    service_register(NULL, NULL, NULL);
    worker_register(EVENT_LOOP_NAME);

    init_cmd_pool(&config->cmd_pool, CMD_POOL_SIZE);

    worker_register_job_name(METADATA_DATABASE_NOOP, "noop");
    worker_register_job_name(METADATA_DEL_DIMENSION, "delete dimension");
    worker_register_job_name(METADATA_STORE_CLAIM_ID, "add claim id");
    worker_register_job_name(METADATA_ADD_CTX_CLEANUP, "host ctx cleanup");
    worker_register_job_name(METADATA_STORE, "host metadata store");
    worker_register_job_name(METADATA_LOAD_HOST_CONTEXT, "host load context");

    uv_loop_t *loop = &config->loop;
    fatal_assert(0 == uv_loop_init(loop));
    fatal_assert(0 == uv_async_init(loop, &config->async, async_cb));
    fatal_assert(0 == uv_timer_init(loop, &config->timer_req));
    fatal_assert(0 == uv_timer_start(&config->timer_req, timer_cb, TIMER_INITIAL_PERIOD_MS, TIMER_REPEAT_PERIOD_MS));
    loop->data = config;
    config->async.data = config;
    config->timer_req.data = config;
#ifdef ENABLE_PROMQL
    fatal_assert(0 == uv_timer_init(loop, &config->promql_timer));
    fatal_assert(0 == uv_timer_start(&config->promql_timer, promql_timer_cb, 1000, 1000));
#endif

    nd_log(NDLS_DAEMON, NDLP_DEBUG, "Starting metadata sync thread");
    __atomic_store_n(
        &config->metadata_check_after,
        nd_time_t_add_saturating(now_realtime_sec(), METADATA_HOST_CHECK_FIRST_CHECK),
        __ATOMIC_RELAXED);

    worker_data_t *worker;
    Pvoid_t *Pvalue;
    struct judy_list_t *pending_ctx_cleanup_list = NULL;
    struct judy_list_t *pending_uuid_deletion = NULL;

    config->initialized = true;
    __atomic_store_n(&config->shutdown_requested, false, __ATOMIC_RELAXED);
    nd_log_daemon(NDLP_INFO, "METADATA: Synchronization thread is up and running");
    completion_mark_complete(&config->start_stop_complete);

    while (likely(__atomic_load_n(&config->shutdown_requested, __ATOMIC_RELAXED) == false)
#ifdef ENABLE_PROMQL
           || promql_operations_active()
#endif
    ) {
        nd_uuid_t *uuid;
        enum metadata_opcode opcode;

        worker_is_idle();
        uv_run(loop, UV_RUN_ONCE);

        /* wait for commands */
        do {
            cmd_data_t cmd;
            if (config->store_metadata && !config->metadata_running) {
                config->store_metadata = false;
                opcode = METADATA_STORE;
            }
            else {
                cmd = metadata_deq_cmd();
                opcode = cmd.opcode;
            }

            if (likely(opcode != METADATA_DATABASE_NOOP))
                worker_is_busy(opcode);

            switch (opcode) {
                case METADATA_DATABASE_NOOP:
                    break;
                case METADATA_DEL_DIMENSION:
                    uuid = (nd_uuid_t *)cmd.param[0];
                    if (!pending_uuid_deletion)
                        pending_uuid_deletion = callocz(1, sizeof(*pending_uuid_deletion));

                    Pvalue = JudyLIns(&pending_uuid_deletion->JudyL, ++pending_uuid_deletion->count, PJE0);
                    if (unlikely(Pvalue == PJERR)) {
                        // Failure in Judy, attempt to continue running anyway
                        // ignore uuid, global cleanup will take care of it
                        freez(uuid);
                    }
                    else
                        *Pvalue = uuid;
                    break;
                case METADATA_STORE_CLAIM_ID:
                    (void)store_claim_id(cmd.param[0], cmd.param[1]);
                    freez((void *)cmd.param[0]);
                    freez((void *)cmd.param[1]);
                    break;

                case METADATA_ADD_CTX_CLEANUP:
                    if (!pending_ctx_cleanup_list)
                        pending_ctx_cleanup_list = callocz(1, sizeof(*pending_ctx_cleanup_list));

                    struct host_ctx_cleanup_s *ctx_cleanup = (struct host_ctx_cleanup_s *)cmd.param[0];
                    Pvalue = JudyLIns(&pending_ctx_cleanup_list->JudyL, ++pending_ctx_cleanup_list->count, PJE0);
                    if (unlikely(Pvalue == PJERR)) {
                        // Failure in Judy, attempt to continue running anyway
                        // Cleanup structure
                        string_freez(ctx_cleanup->context);
                        freez(ctx_cleanup);
                    }
                    else
                        *Pvalue = ctx_cleanup;
                    break;
                case METADATA_STORE_FOR_SCENARIO:
                case METADATA_STORE:
#ifdef NETDATA_RUST_AGENT_TESTS
                    if (!scenario_lets_scan_begin(config, opcode, &cmd))
                        break;
#endif
                    if (config->metadata_running || unittest_running)
                        break;

                    worker = get_worker(&config->worker_pool);
                    worker->config = config;
                    worker->pending_ctx_cleanup_list = pending_ctx_cleanup_list;
                    worker->pending_uuid_deletion = pending_uuid_deletion;
                    pending_ctx_cleanup_list = NULL;
                    pending_uuid_deletion = NULL;
                    config->metadata_running = true;
                    if (uv_queue_work(loop, &worker->request, start_metadata_hosts, after_metadata_hosts)) {
                        pending_ctx_cleanup_list = worker->pending_ctx_cleanup_list;
                        pending_uuid_deletion = worker->pending_uuid_deletion;
                        config->metadata_running = false;
                        return_worker(&config->worker_pool, worker);
                    }
                    break;
                case METADATA_LOAD_HOST_CONTEXT:
                    if (config->ctx_load_running || unittest_running)
                        break;

                    worker = get_worker(&config->worker_pool);
                    config->ctx_load_running = true;
                    worker->config = config;
                    if (uv_queue_work(loop, &worker->request, ctx_hosts_load, after_ctx_hosts_load)) {
                        config->ctx_load_running = false;
                        // Fallback reset context so hosts will load on demand
                        reset_host_context_load_flag();
                        return_worker(&config->worker_pool, worker);
                    }
                    break;
                case METADATA_SYNC_SHUTDOWN:
                    __atomic_store_n(&config->shutdown_requested, true, __ATOMIC_RELAXED);
                    break;
                case METADATA_UNITTEST:;
                    struct thread_unittest *tu = (struct thread_unittest *)cmd.param[0];
                    sleep_usec(1000); // processing takes 1ms
                    __atomic_fetch_add(&tu->processed, 1, __ATOMIC_SEQ_CST);
                    break;
                default:
                    break;
            }

            if (likely(opcode != METADATA_DATABASE_NOOP))
                uv_run(loop, UV_RUN_NOWAIT);

        } while (opcode != METADATA_DATABASE_NOOP);
    }
    config->initialized = false;

#ifdef ENABLE_PROMQL
    if(!uv_timer_stop(&config->promql_timer)) uv_close((uv_handle_t *)&config->promql_timer, NULL);
#endif
    if (!uv_timer_stop(&config->timer_req))
        uv_close((uv_handle_t *)&config->timer_req, NULL);

    uv_close((uv_handle_t *)&config->async, NULL);
    uv_walk(loop, libuv_close_callback, NULL);

    // what waits for the copy of a long log would not end in time on a slow disk: a scan, and the last contexts
    (void)netdata_database_keep_meta_log();

    size_t loop_count = (MAX_SHUTDOWN_TIMEOUT_SECONDS * MSEC_PER_SEC) / SHUTDOWN_SLEEP_INTERVAL_MS;

    // are we waiting for callbacks?
    bool callbacks_pending = (config->metadata_running || config->ctx_load_running);

    while (((config->metadata_running || config->ctx_load_running) || uv_loop_alive(loop)) && loop_count > 0) {
        callbacks_pending = uv_run(loop, UV_RUN_NOWAIT);
        if (!callbacks_pending)
            break;  // No pending callbacks
        sleep_usec(SHUTDOWN_SLEEP_INTERVAL_MS * USEC_PER_MS);
        loop_count--;
    }

    (void)uv_loop_close(loop);

    // Did we give up on outstanding libuv work? Key this on the flags themselves rather than
    // on loop_count: the loop above also exits when uv_run() reports no pending callbacks,
    // and what matters is not "did we time out" but "is a worker still using the databases".
    //
    // Such a worker runs on a libuv threadpool thread, which nd_thread_join_threads() does not
    // know about and cannot wait for. The databases wait some seconds more for it when they
    // close. No destructor may run while it does.
    if (config->metadata_running || config->ctx_load_running)
        netdata_exit_abandons("METASYNC ", "a metadata worker outlived the shutdown wait");

    rrdcontext_write_queued(true, config->metadata_running);

    // the next start ends the alerts whose rows are lost
    netdata_health_save_waiting(true);

    // hosts that connected after the last scan cycle still have their
    // metadata pending - store it now, or they will not exist after the
    // restart and their database files will be orphaned
    // (skip if a worker scan outlived the callback wait above: it is still
    // storing hosts and no new scan can start once the command loop exits)
    usec_t abort_ut = watcher_shutdown_deadline_ut();
    if (config->metadata_running) {
        nd_log_daemon(NDLP_WARNING,
                      "METADATA: skipping the final host metadata flush - a metadata scan is still running");
        databases_leave_open("a metadata worker outlived the shutdown wait");
    }
    else if (!store_hosts_metadata_final(config, abort_ut))
        databases_leave_open("no time was left to close the databases after the final metadata flush");

    judy_list_free(pending_ctx_cleanup_list, host_ctx_cleanup_free);
    judy_list_free(pending_uuid_deletion, judy_value_freez);

    release_cmd_pool(&config->cmd_pool);
    worker_unregister();
    service_exits();
    completion_mark_complete(&config->start_stop_complete);
}

void metadata_sync_shutdown(void)
{
    cmd_data_t cmd;
    memset(&cmd, 0, sizeof(cmd));
    cmd.opcode = METADATA_SYNC_SHUTDOWN;

    // if we can't sent command return
    // This should not happen but if we wait we may not get a completion
    // and shutdown will timeout
    if (!metadata_enq_cmd(&cmd, true)) {
        nd_log_daemon(NDLP_WARNING, "METADATA: Failed to send a shutdown command");

        // We never asked the metadata thread to stop, so we are returning with it - and its
        // libuv workers - still running. This is a worse position than the
        // watchdog timeout below: there we at least drained for 15s first.
        netdata_exit_abandons("METASYNC ", "the shutdown command could not be queued, so the thread is still running");
        return;
    }
    nd_log_daemon(NDLP_INFO, "METADATA: Submitted shutdown command, waiting for ACK");

    completion_wait_for(&meta_config.start_stop_complete);
    completion_destroy(&meta_config.start_stop_complete);

    int rc = nd_thread_join(meta_config.thread);
    if (rc) {
        nd_log_daemon(NDLP_ERR, "METADATA: Failed to join synchronization thread");
        netdata_exit_abandons("METASYNC ", "the thread could not be joined");
    }
    else
        nd_log_daemon(NDLP_INFO, "METADATA: synchronization thread shutdown completed");

    if (!netdata_database_stop_checkpoints()) {
        netdata_exit_abandons("CHECKPOINT ", "it still copies the log of netdata-meta.db");
        databases_leave_open("the disk still kept a checkpoint of netdata-meta.db");
    }
}

// -------------------------------------------------------------
// Init function called on agent startup

void metadata_sync_init(void)
{
    memset(&meta_config, 0, sizeof(meta_config));
    completion_init(&meta_config.start_stop_complete);

    init_worker_pool(&meta_config.worker_pool);
    meta_config.thread = nd_thread_create("METASYNC", NETDATA_THREAD_OPTION_DEFAULT, metadata_event_loop, &meta_config);
    fatal_assert(NULL != meta_config.thread);

    // Wait for initialization
    completion_wait_for(&meta_config.start_stop_complete);

    // Reset the completion, we will use it again during shutdown
    completion_reset(&meta_config.start_stop_complete);

    netdata_database_start_checkpoints();
}

//  Helpers

static inline bool queue_metadata_cmd(enum metadata_opcode opcode, void *param0, void *param1)
{
    cmd_data_t cmd;
    cmd.opcode = opcode;
    cmd.param[0] = param0;
    cmd.param[1] = param1;
    return metadata_enq_cmd(&cmd, true);
}

// Public
void metaqueue_delete_dimension_uuid(nd_uuid_t *uuid)
{
    if (unlikely(!uuid))
        return;

    nd_uuid_t *use_uuid = mallocz(sizeof(*uuid));
    uuid_copy(*use_uuid, *uuid);
    if (!queue_metadata_cmd(METADATA_DEL_DIMENSION, use_uuid, NULL))
        freez(use_uuid);
}

void metaqueue_store_claim_id(nd_uuid_t *host_uuid, nd_uuid_t *claim_uuid)
{
    if (unlikely(!host_uuid))
        return;

    nd_uuid_t *local_host_uuid = mallocz(sizeof(*host_uuid));
    nd_uuid_t *local_claim_uuid = NULL;

    uuid_copy(*local_host_uuid, *host_uuid);
    if (likely(claim_uuid)) {
        local_claim_uuid = mallocz(sizeof(*claim_uuid));
        uuid_copy(*local_claim_uuid, *claim_uuid);
    }
    if (unlikely(!queue_metadata_cmd(METADATA_STORE_CLAIM_ID, local_host_uuid, local_claim_uuid))) {
        freez(local_host_uuid);
        freez(local_claim_uuid);
    }
}

void metaqueue_ml_load_models(RRDDIM *rd)
{
    rrddim_flag_set(rd, RRDDIM_FLAG_ML_MODEL_LOAD);
}

bool metadata_queue_load_host_context()
{
    return queue_metadata_cmd(METADATA_LOAD_HOST_CONTEXT, NULL, NULL);
}

void metadata_queue_ctx_host_cleanup(nd_uuid_t *host_uuid, const char *context)
{
    if (unlikely(!host_uuid || !context))
        return;

    struct host_ctx_cleanup_s *ctx_cleanup = mallocz(sizeof(*ctx_cleanup));

    uuid_copy(ctx_cleanup->host_uuid, *host_uuid);
    ctx_cleanup->context = string_strdupz(context);

    if (unlikely(!queue_metadata_cmd(METADATA_ADD_CTX_CLEANUP, ctx_cleanup, NULL))) {
        string_freez(ctx_cleanup->context);
        freez(ctx_cleanup);
    }
}

bool metadata_is_running(void)
{
    return __atomic_load_n(&meta_config.initialized, __ATOMIC_RELAXED);
}

void commit_alert_transitions(void)
{
    (void) queue_metadata_cmd(METADATA_STORE, NULL, NULL);
}

//
// unitests
//

static void unittest_queue_metadata(void *arg) {
    struct thread_unittest *tu = arg;

    cmd_data_t cmd;
    cmd.opcode = METADATA_UNITTEST;
    cmd.param[0] = tu;
    cmd.param[1] = NULL;
    metadata_enq_cmd(&cmd, true);

    do {
        __atomic_fetch_add(&tu->added, 1, __ATOMIC_SEQ_CST);
        metadata_enq_cmd(&cmd, true);
        sleep_usec(10000);
    } while (!__atomic_load_n(&tu->join, __ATOMIC_RELAXED));
}

static void *metadata_unittest_threads(void)
{

    unsigned done;

    struct thread_unittest tu = {
        .join = 0,
        .added = 0,
        .processed = 0,
        .done = &done,
    };

    // Queue messages / Time it
    time_t seconds_to_run = 5;
    int threads_to_create = 4;
    fprintf(
        stderr,
        "\nChecking metadata queue using %d threads for %lld seconds...\n",
        threads_to_create,
        (long long)seconds_to_run);

    ND_THREAD *threads[threads_to_create];
    tu.join = 0;
    for (int i = 0; i < threads_to_create; i++) {
        char buf[100 + 1];
        snprintf(buf, sizeof(buf) - 1, "META[%d]", i);
        threads[i] = nd_thread_create(buf, NETDATA_THREAD_OPTION_DONT_LOG, unittest_queue_metadata, &tu);
    }
    (void) uv_async_send(&meta_config.async);
    sleep_usec(seconds_to_run * USEC_PER_SEC);

    __atomic_store_n(&tu.join, 1, __ATOMIC_RELAXED);
    for (int i = 0; i < threads_to_create; i++) {
        nd_thread_join(threads[i]);
    }
    sleep_usec(5 * USEC_PER_SEC);

    fprintf(stderr, "Added %u elements, processed %u\n", tu.added, tu.processed);

    return 0;
}

struct final_flush_stored {
    nd_uuid_t uuid;     // of the node or chart that is looked for
    STRING *chart;      // the type and id of the chart whose dimensions count
    size_t count;
};

static void final_flush_unittest_node(void *data, const uint8_t *node)
{
    struct final_flush_stored *stored = data;
    stored->count += uuid_eq(stored->uuid, *(const nd_uuid_t *)node);
}

static bool final_flush_unittest_chart(void *data, const netdata_database_chart_t *chart)
{
    struct final_flush_stored *stored = data;
    stored->count += uuid_eq(stored->uuid, chart->uuid);
    return true;
}

static bool final_flush_unittest_dimension(void *data, const netdata_database_dimension_t *dimension)
{
    struct final_flush_stored *stored = data;
    stored->count += !strcmp((const char *)dimension->chart.data, string2str(stored->chart));
    return true;
}

static size_t final_flush_unittest_nodes(void)
{
    struct final_flush_stored stored = { 0 };
    uuid_copy(stored.uuid, localhost->host_id.uuid);
    nd_agent_bytes_t all = { 0 };
    return netdata_database_nodes_named(all, final_flush_unittest_node, &stored) ? stored.count : SIZE_MAX;
}

static size_t final_flush_unittest_charts(RRDSET *st)
{
    struct final_flush_stored stored = { 0 };
    uuid_copy(stored.uuid, st->chart_uuid);
    return netdata_database_charts(localhost->host_id.uuid, final_flush_unittest_chart, &stored) ? stored.count : SIZE_MAX;
}

static size_t final_flush_unittest_dimensions(RRDSET *st)
{
    struct final_flush_stored stored = { .chart = st->id };
    return netdata_database_dimensions(localhost->host_id.uuid, final_flush_unittest_dimension, &stored) ? stored.count : SIZE_MAX;
}

struct final_flush_holder {
    bool holding;
    bool release;
    bool released;
};

// Stands in for a thread the shutdown gave up on, while it is inside a slow statement.
static void final_flush_unittest_holder(void *arg)
{
    struct final_flush_holder *h = arg;
    netdata_database_scan_t *scan = netdata_database_begin_scan(localhost->host_id.uuid);
    __atomic_store_n(&h->holding, true, __ATOMIC_RELEASE);
    // the cap only keeps a broken implementation from hanging the test
    usec_t started_ut = now_monotonic_usec();
    while (!__atomic_load_n(&h->release, __ATOMIC_ACQUIRE) && now_monotonic_usec() - started_ut < 10 * USEC_PER_SEC)
        sleep_usec(USEC_PER_MS);
    __atomic_store_n(&h->released, true, __ATOMIC_RELEASE);
    if (scan)
        (void)netdata_database_end_scan(scan);
}

// needs localhost, and leaves a database in memory
int metadata_final_flush_unittest(void)
{
    fprintf(stderr, "%s() running...\n", __FUNCTION__);

    int errors = 0;
#define FF_CHECK(cond) do { if (!(cond)) { fprintf(stderr, "%s: failed: %s\n", __FUNCTION__, #cond); errors++; } } while (0)

    RRDSET *st = rrdset_create_localhost(
        "netdata", "unittest-final-flush", NULL, "netdata", "unittest.final_flush",
        "Unit Testing", "x", "unittest", NULL, 1, 1, RRDSET_TYPE_LINE);
    RRDDIM *rd = rrddim_add(st, "dim", NULL, 1, 1, RRD_ALGORITHM_ABSOLUTE);

    rrdset_flag_set(st, RRDSET_FLAG_METADATA_UPDATE);
    rrddim_flag_set(rd, RRDDIM_FLAG_METADATA_UPDATE);
    rrdhost_flag_set(localhost, RRDHOST_FLAG_METADATA_INFO | RRDHOST_FLAG_METADATA_UPDATE);

    struct meta_config_s config = { 0 };

    // the deadline: 30 seconds before the abort, or 5 seconds for a late start, but not in the last 10 seconds
    const usec_t s = USEC_PER_SEC;
    FF_CHECK(metadata_final_flush_deadline_ut(0, 1000 * s) == 0);
    FF_CHECK(metadata_final_flush_deadline_ut(1135 * s, 1010 * s) == 1105 * s);
    FF_CHECK(metadata_final_flush_deadline_ut(1135 * s, 1103 * s) == 1108 * s);
    FF_CHECK(metadata_final_flush_deadline_ut(1135 * s, 1115 * s) == 1120 * s);
    FF_CHECK(metadata_final_flush_deadline_ut(1135 * s, 1123 * s) == 1125 * s);
    FF_CHECK(metadata_final_flush_deadline_ut(1135 * s, 1130 * s) == 1125 * s);
    FF_CHECK(metadata_final_flush_deadline_ut(6 * s, 5 * s) == 1);
    FF_CHECK(metadata_final_flush_deadline_ut(30 * s, 5 * s) == 10 * s);

    // no database: nothing to store it in, and nothing that a late close could wait for
    netdata_database_trouble_t trouble;
    FF_CHECK(!netdata_database_open_meta(nd_bytes_of_text("/dev/null"), &trouble));
    FF_CHECK(store_hosts_metadata_final(&config, now_monotonic_usec() + s));
    FF_CHECK(rrdhost_flag_check(localhost, RRDHOST_FLAG_METADATA_INFO));
    FF_CHECK(rrdhost_flag_check(localhost, RRDHOST_FLAG_METADATA_UPDATE));
    if (!sql_init_meta_database(true, &trouble)) {
        fprintf(stderr, "%s: cannot open a database in memory: %s\n", __FUNCTION__, trouble.reason);
        return errors + 1;
    }

    // no time left: only the host is stored, and the rest is still pending
    FF_CHECK(!store_hosts_metadata_final(&config, now_monotonic_usec() + s));
    FF_CHECK(final_flush_unittest_nodes() == 1);
    FF_CHECK(final_flush_unittest_charts(st) == 0);
    FF_CHECK(final_flush_unittest_dimensions(st) == 0);
    FF_CHECK(!rrdhost_flag_check(localhost, RRDHOST_FLAG_METADATA_INFO));
    FF_CHECK(rrdhost_flag_check(localhost, RRDHOST_FLAG_METADATA_UPDATE));
    FF_CHECK(rrdset_flag_check(st, RRDSET_FLAG_METADATA_UPDATE));
    FF_CHECK(rrddim_flag_check(rd, RRDDIM_FLAG_METADATA_UPDATE));

    // a late start: everything is stored, but there is no time to close the databases
    FF_CHECK(!store_hosts_metadata_final(&config, now_monotonic_usec() + 25 * s));
    FF_CHECK(final_flush_unittest_charts(st) == 1);
    FF_CHECK(final_flush_unittest_dimensions(st) == 1);
    FF_CHECK(!rrdhost_flag_check(localhost, RRDHOST_FLAG_METADATA_UPDATE));
    FF_CHECK(!rrdset_flag_check(st, RRDSET_FLAG_METADATA_UPDATE));
    FF_CHECK(!rrddim_flag_check(rd, RRDDIM_FLAG_METADATA_UPDATE));

    // nothing to store: the databases can be closed even after a late start, and a busy database is not waited for
    FF_CHECK(!hosts_have_pending_metadata());
    struct final_flush_holder holder = { 0 };
    ND_THREAD *thread = nd_thread_create("FFHOLDER", NETDATA_THREAD_OPTION_DEFAULT, final_flush_unittest_holder, &holder);
    FF_CHECK(thread);
    if (thread) {
        while (!__atomic_load_n(&holder.holding, __ATOMIC_ACQUIRE))
            sleep_usec(USEC_PER_MS);
        FF_CHECK(store_hosts_metadata_final(&config, now_monotonic_usec() + 25 * s));
        FF_CHECK(!__atomic_load_n(&holder.released, __ATOMIC_ACQUIRE));
        __atomic_store_n(&holder.release, true, __ATOMIC_RELEASE);
        nd_thread_join(thread);
    }

    // there is something to store, and time to close the databases
    rrdset_flag_set(st, RRDSET_FLAG_METADATA_UPDATE);
    rrdhost_flag_set(localhost, RRDHOST_FLAG_METADATA_UPDATE);
    FF_CHECK(store_hosts_metadata_final(&config, now_monotonic_usec() + 600 * s));
    FF_CHECK(!rrdset_flag_check(st, RRDSET_FLAG_METADATA_UPDATE));

    // the time ends among the dimensions of a chart: what is not stored is still pending
    const size_t many = 20000;
    for (size_t i = 1; i < many; i++) {
        char id[32];
        snprintfz(id, sizeof(id), "dim%zu", i);
        rrddim_flag_set(rrddim_add(st, id, NULL, 1, 1, RRD_ALGORITHM_ABSOLUTE), RRDDIM_FLAG_METADATA_UPDATE);
    }
    size_t pending = many;
    // on a busy machine the time can end before the first one
    for (usec_t ms = 10; pending == many && ms < 10000; ms *= 2) {
        rrdhost_flag_set(localhost, RRDHOST_FLAG_METADATA_UPDATE);
        FF_CHECK(!store_hosts_metadata(&config, METADATA_PASS_FINAL_CHARTS, now_monotonic_usec() + ms * USEC_PER_MS));
        pending = 0;
        rrddim_foreach_read(rd, st)
            pending += rrddim_flag_check(rd, RRDDIM_FLAG_METADATA_UPDATE) ? 1 : 0;
        rrddim_foreach_done(rd);
    }
    FF_CHECK(pending && pending < many);
    FF_CHECK(final_flush_unittest_dimensions(st) == many - pending);
    FF_CHECK(rrdhost_flag_check(localhost, RRDHOST_FLAG_METADATA_UPDATE));
#undef FF_CHECK

    rrdset_free(st);
    rrdhost_flag_clear(localhost, RRDHOST_FLAG_METADATA_UPDATE);
    return errors;
}

int metadata_unittest(void)
{
    metadata_sync_init();

    // Queue items for a specific period of time
    metadata_unittest_threads();

    metadata_sync_shutdown();

    return 0;
}
