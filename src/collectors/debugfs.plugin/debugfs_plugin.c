// SPDX-License-Identifier: GPL-3.0-or-later

#include "debugfs_plugin.h"

static char *user_config_dir = CONFIG_DIR;
static char *stock_config_dir = LIBCONFIG_DIR;

static int update_every = 1;

netdata_mutex_t stdout_mutex;

static void __attribute__((constructor)) init_mutex(void) {
    netdata_mutex_init(&stdout_mutex);
}

static void __attribute__((destructor)) destroy_mutex(void) {
    netdata_mutex_destroy(&stdout_mutex);
}

static struct debugfs_module {
    const char *name;
    int enabled;
    int (*func)(int update_every, const char *name);
}  debugfs_modules[] = {
    {
        // Memory Fragmentation
        .name = "/sys/kernel/debug/extfrag",
        .enabled = CONFIG_BOOLEAN_YES,
        .func = do_module_numa_extfrag
    },
    {
        .name = "/sys/kernel/debug/zswap",
        .enabled = CONFIG_BOOLEAN_YES,
        .func = do_module_zswap
    },
    {
        // Linux powercap metrics is here because it needs privilege to read each RAPL zone
        .name = "/sys/devices/virtual/powercap",
        .enabled = CONFIG_BOOLEAN_YES,
        .func = do_module_devices_powercap
    },
    {
     .name = "libsensors",
     .enabled = CONFIG_BOOLEAN_YES,
     .func = do_module_libsensors
    },
    {
        // Linux audit subsystem status via netlink
        .name = "audit",
        .enabled = CONFIG_BOOLEAN_YES,
        .func = do_module_audit
    },

    // The terminator
    {.name = NULL, .enabled = CONFIG_BOOLEAN_NO, .func = NULL}
};

// TODO: This is a function used by 3 different collector, we should do it global (next PR)
static int debugfs_am_i_running_as_root()
{
    uid_t uid = getuid(), euid = geteuid();

    if (uid == 0 || euid == 0) {
        return 1;
    }

    return 0;
}

void debugfs2lower(char *name)
{
    while (*name) {
        *name = tolower((uint8_t)*name);
        name++;
    }
}

// Consiidering our goal to redce binaries, I preferred to copy function, instead to force link with unecessary libs
const char *debugfs_rrdset_type_name(RRDSET_TYPE chart_type) {
    switch(chart_type) {
        case RRDSET_TYPE_LINE:
        default:
            return RRDSET_TYPE_LINE_NAME;

        case RRDSET_TYPE_AREA:
            return RRDSET_TYPE_AREA_NAME;

        case RRDSET_TYPE_STACKED:
            return RRDSET_TYPE_STACKED_NAME;
    }
}

const char *debugfs_rrd_algorithm_name(RRD_ALGORITHM algorithm) {
    switch(algorithm) {
        case RRD_ALGORITHM_ABSOLUTE:
        default:
            return RRD_ALGORITHM_ABSOLUTE_NAME;

        case RRD_ALGORITHM_INCREMENTAL:
            return RRD_ALGORITHM_INCREMENTAL_NAME;

        case RRD_ALGORITHM_PCENT_OVER_ROW_TOTAL:
            return RRD_ALGORITHM_PCENT_OVER_ROW_TOTAL_NAME;

        case RRD_ALGORITHM_PCENT_OVER_DIFF_TOTAL:
            return RRD_ALGORITHM_PCENT_OVER_DIFF_TOTAL_NAME;
    }
}

int debugfs_check_sys_permission() {
    int ret = 0;

    char filename[FILENAME_MAX + 1];

    snprintfz(filename, FILENAME_MAX, "%s/sys/kernel/debug/extfrag/extfrag_index", netdata_configured_host_prefix);

    procfile *ff = procfile_open(filename, NULL, PROCFILE_FLAG_NO_ERROR_ON_FILE_IO);
    if(!ff) goto dcsp_cleanup;

    ff = procfile_readall(ff);
    if(!ff) goto dcsp_cleanup;

    ret = 1;

dcsp_cleanup:
    if (!ret)
        perror("Cannot open /sys/kernel/debug/extfrag/extfrag_index file");
    procfile_close(ff);
    return ret;
}

static void debugfs_parse_args(int argc, char **argv)
{
    int i, freq = 0;
    for(i = 1; i < argc; i++) {
        if(!freq) {
            int n = (int)str2l(argv[i]);
            if(n > 0) {
                freq = n;
                continue;
            }
        }

        if(strcmp("test-permissions", argv[i]) == 0 || strcmp("-t", argv[i]) == 0) {
            if(!debugfs_check_sys_permission()) {
                exit(2);
            }
            printf("OK\n");
            exit(0);
        }
    }

    if(freq > 0) update_every = freq;
}

int main(int argc, char **argv)
{
    nd_log_initialize_for_external_plugins("debugfs.plugin");
    netdata_threads_init_for_external_plugins(0);

    netdata_configured_host_prefix = getenv("NETDATA_HOST_PREFIX");
    if (verify_netdata_host_prefix(true) == -1)
        exit(1);

    user_config_dir = getenv("NETDATA_USER_CONFIG_DIR");
    if (user_config_dir == NULL) {
        user_config_dir = CONFIG_DIR;
    }

    stock_config_dir = getenv("NETDATA_STOCK_CONFIG_DIR");
    if (stock_config_dir == NULL) {
        // netdata_log_info("NETDATA_CONFIG_DIR is not passed from netdata");
        stock_config_dir = LIBCONFIG_DIR;
    }

    // Not an error: every module looks for its own files and turns itself off without them, and hardware sensors need no
    // privileges.
    if (!debugfs_am_i_running_as_root() && !debugfs_check_sys_permission())
        netdata_log_info(
            "cannot read /sys/kernel/debug, so there will be no metrics from there. "
            "It has to be mounted, and to be read without root it takes the capability cap_dac_read_search.");

    debugfs_parse_args(argc, argv);

    // the event loop for functions served by the modules
    static bool debugfs_plugin_exit = false;
    static int debugfs_exit_status = 0;
    struct functions_evloop_globals *wg =
        functions_evloop_init(1, "DEBUGFS", &stdout_mutex, &debugfs_plugin_exit, &debugfs_exit_status);

    module_libsensors_register_functions(wg);

    size_t iteration;
    heartbeat_t hb;
    heartbeat_init(&hb, update_every * USEC_PER_SEC);

    int rc = 0;
    for (iteration = 0; iteration < 86400 && !__atomic_load_n(&debugfs_plugin_exit, __ATOMIC_ACQUIRE); iteration++) {
        heartbeat_next(&hb);
        int enabled = 0;

        for (int i = 0; debugfs_modules[i].name; i++) {
            struct debugfs_module *pm = &debugfs_modules[i];
            if (unlikely(!pm->enabled))
                continue;

            pm->enabled = !pm->func(update_every, pm->name);
            if (likely(pm->enabled))
                enabled++;
        }

        if (!enabled) {
            netdata_log_info("all modules are disabled, exiting...");
            rc = 1;
            break;
        }

        netdata_mutex_lock(&stdout_mutex);
        fprintf(stdout, "\n");
        fflush(stdout);
        netdata_mutex_unlock(&stdout_mutex);

        if (ferror(stdout) && errno == EPIPE) {
            netdata_log_error("error writing to stdout: EPIPE. Exiting...");
            rc = 1;
            break;
        }
    }

    // whether the functions evloop reader (QUIT / stdin error) requested this
    // exit - latched before cancelling the threads, because cancellation also
    // makes the reader set the exit flag on its way out
    bool evloop_requested_exit = __atomic_load_n(&debugfs_plugin_exit, __ATOMIC_ACQUIRE);

    // stop serving functions before tearing down the modules' state: a
    // worker running concurrently with shutdown could otherwise write a
    // function result after the terminal EXIT marker, or use freed state
    functions_evloop_cancel_threads(wg);
    functions_evloop_join_threads(wg);

    module_libsensors_cleanup();

    netdata_mutex_lock(&stdout_mutex);
    fprintf(stdout, "EXIT\n");
    fflush(stdout);
    netdata_mutex_unlock(&stdout_mutex);

    // when the functions evloop reader requested the exit (QUIT / stdin
    // error), propagate the exit status it recorded; on our own exit paths
    // (daily restart, all modules disabled, EPIPE) keep our own status
    if (evloop_requested_exit)
        return debugfs_exit_status;

    return rc;
}
