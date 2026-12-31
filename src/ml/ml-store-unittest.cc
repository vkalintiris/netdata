// SPDX-License-Identifier: GPL-3.0-or-later

// Plays calls of the store of trained models (ml.db) and prints what comes back, each number bit by bit.
// tests/ml-store/ml_store.py sends the calls, changes the files between them and compares the output with the stored one.
//
// One process is one run of the Agent: a restart of the store is a new process. Nothing here knows how the models are
// stored, so the same calls and the same output hold for any store below the functions of ml_private.h.

#include "ml_private.h"

#include <iostream>
#include <map>
#include <sstream>

#ifdef NETDATA_TEST_CLOCK

static std::string bits_of(calculated_number_t value)
{
    uint64_t bits;
    static_assert(sizeof(bits) == sizeof(value), "the numbers of the models are doubles");
    memcpy(&bits, &value, sizeof(bits));

    char text[17];
    snprintfz(text, sizeof(text), "%016" PRIx64, bits);
    return text;
}

static calculated_number_t read_number(std::istream &in)
{
    std::string text;
    in >> text;

    uint64_t bits = strtoull(text.c_str(), nullptr, 16);
    calculated_number_t value;
    memcpy(&value, &bits, sizeof(value));
    return value;
}

static bool read_uuid(std::istream &in, nd_uuid_t &uuid)
{
    std::string text;
    in >> text;
    return uuid_parse(text.c_str(), uuid) == 0;
}

// models per dimension, seconds between two trainings, seconds until a model is too old
static bool play_config(std::istream &in)
{
    Cfg.enable_anomaly_detection = 1;
    in >> Cfg.num_models_to_use >> Cfg.train_every >> Cfg.delete_models_older_than;
    return true;
}

static bool play_clock(std::istream &in)
{
    time_t now_s = 0;
    in >> now_s;
    test_clock_set((usec_t) now_s * USEC_PER_SEC, USEC_PER_SEC);
    return true;
}

// dimension, after, before, min_dist, max_dist, 2 x 6 numbers of the cluster centers; the times become those of a model
// as after a training
static bool play_add(std::istream &in)
{
    ml_model_info_t model = {};
    if (!read_uuid(in, model.metric_uuid))
        return false;

    ml_kmeans_inlined_t &km = model.inlined_kmeans;
    int64_t after = 0, before = 0;
    in >> after >> before;
    km.after = ml_model_time_clamped(after);
    km.before = ml_model_time_clamped(before);
    km.min_dist = read_number(in);
    km.max_dist = read_number(in);
    for (DSample &center : km.cluster_centers)
        for (calculated_number_t &value : center)
            value = read_number(in);

    if (in)
        ml_pending_models_add(model);
    return true;
}

// the number of the training thread
static bool play_flush(std::istream &in)
{
    static ml_worker_t workers[4] = {};
    size_t id = 0;
    in >> id;
    if (id >= std::size(workers))
        return false;

    ml_worker_t &worker = workers[id];
    bool is_taken = ml_flush_pending_models(&worker);
    std::cout << "flush taken=" << is_taken << " transactions=" << worker.num_db_transactions
              << " to_prune=" << worker.num_models_to_prune << "\n";
    return true;
}

static bool play_load(std::istream &in)
{
    nd_uuid_t uuid;
    if (!read_uuid(in, uuid))
        return false;

    RRDDIM rd = {};
    rd.uuid = uuidmap_create(uuid);
    ml_dimension_t dim = {};
    dim.rd = &rd;
    rd.ml_dimension = (rrd_ml_dimension_t *) &dim;

    ml_loading_t loading = ml_dimension_load_models(&rd);

    std::cout << "load rc=" << loading << " " << ml_training_status_to_string(dim.ts) << " models=" << dim.km_contexts.size()
             << "\n";
    for (const ml_kmeans_inlined_t &km : dim.km_contexts) {
        std::cout << "  " << km.after << " " << km.before << " " << bits_of(km.min_dist) << " " << bits_of(km.max_dist);
        for (const DSample &center : km.cluster_centers)
            for (calculated_number_t value : center)
                std::cout << " " << bits_of(value);
        std::cout << "\n";
    }

    uuidmap_free(rd.uuid);
    return true;
}

// the end of an Agent whose shutdown is aborted after so many seconds
static bool play_close_before(std::istream &in)
{
    unsigned seconds = 0;
    in >> seconds;
    ml_fini_before(now_monotonic_usec() + seconds * USEC_PER_SEC);
    std::cout << "close open=" << databases_are_left_open() << " waiting=" << ml_pending_models_count() << "\n";
    return true;
}

static bool play(const std::string &line)
{
    std::istringstream in(line);
    std::string call;
    in >> call;

    bool is_known = call == "config" ? play_config(in) :
                    call == "clock"  ? play_clock(in) :
                    call == "open"   ? (ml_db_open(), true) :
                    call == "add"    ? play_add(in) :
                    call == "flush"  ? play_flush(in) :
                    call == "load"   ? play_load(in) :
                    call == "close"  ? (ml_fini(), true) :
                    call == "close-before" ? play_close_before(in) : false;
    return is_known && !in.fail();
}

extern "C" int ml_store_unittest(const char *directory)
{
    netdata_configured_cache_dir = directory;
    spinlock_init(&Cfg.pending_models_spinlock);
    if (databases_start())
        return 1;

    std::string line;
    while (std::getline(std::cin, line)) {
        if (!play(line)) {
            std::cout << "cannot play: " << line << std::endl;
            return 1;
        }
        // the caller waits for this before it changes a file
        std::cout << "." << std::endl;
    }
    return 0;
}

#else // !NETDATA_TEST_CLOCK

extern "C" int ml_store_unittest(const char *directory __maybe_unused)
{
    fprintf(stderr, "This test sets the clock, which only a build with CMAKE_BUILD_TYPE=Debug can do.\n");
    return 1;
}

#endif // NETDATA_TEST_CLOCK
