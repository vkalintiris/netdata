// SPDX-License-Identifier: GPL-3.0-or-later
//
// Storage and netdata.conf loaders for the netdata_configured_*
// globals. Compile-time defaults come from build/config.h via the
// libnetdata.h chain.

#include "../libnetdata.h"

const char *netdata_configured_hostname            = NULL;
const char *netdata_configured_user_config_dir     = CONFIG_DIR;
const char *netdata_configured_stock_config_dir    = LIBCONFIG_DIR;
const char *netdata_configured_stock_data_dir      = STOCK_DATA_DIR;
const char *netdata_configured_log_dir             = LOG_DIR;
const char *netdata_configured_primary_plugins_dir = PLUGINS_DIR;
const char *netdata_configured_web_dir             = WEB_DIR;
const char *netdata_configured_cache_dir           = CACHE_DIR;
const char *netdata_configured_varlib_dir          = VARLIB_DIR;
const char *netdata_configured_cloud_dir           = VARLIB_DIR "/cloud.d";
const char *netdata_configured_home_dir            = VARLIB_DIR;
const char *netdata_configured_host_prefix         = NULL;
const char *netdata_stock_plugins_dir              = PLUGINS_DIR;

// ----------------------------------------------------------------------------
// releases

#if defined(OS_LINUX)
static const char *dir_of_release(const char *release, const char *dir) {
    char path[FILENAME_MAX + 1];
    snprintfz(path, FILENAME_MAX, "%s%s", release, dir);
    return strdupz(path);
}

void nd_runtime_paths_follow_executable(void) {
    FUNCTION_RUN_ONCE();

    CLEAN_CHAR_P *release = os_get_process_path();
    char *name = release ? strrchr(release, '/') : NULL;
    if(!name)
        return;
    *name = '\0';

    size_t len = strlen(release), bin_len = strlen(NETDATA_BIN_DIR);
    if(len <= bin_len || strcmp(&release[len - bin_len], NETDATA_BIN_DIR) != 0)
        return;
    release[len - bin_len] = '\0';

    // The program alone may have been copied.
    const char *plugins_dir = dir_of_release(release, PLUGINS_DIR);
    if(access(plugins_dir, X_OK) != 0) {
        freez((void *)plugins_dir);
        return;
    }

    netdata_stock_plugins_dir = netdata_configured_primary_plugins_dir = plugins_dir;
    netdata_configured_stock_config_dir = dir_of_release(release, LIBCONFIG_DIR);
    netdata_configured_stock_data_dir   = dir_of_release(release, STOCK_DATA_DIR);
    netdata_configured_web_dir          = dir_of_release(release, WEB_DIR);
}
#else
void nd_runtime_paths_follow_executable(void) { ; }
#endif

// ----------------------------------------------------------------------------
// netdata.conf loaders

static const char *get_varlib_subdir_from_config(const char *prefix, const char *dir) {
    char filename[FILENAME_MAX + 1];
    snprintfz(filename, FILENAME_MAX, "%s/%s", prefix, dir);
    return inicfg_get_path(&netdata_config, CONFIG_SECTION_DIRECTORIES, dir, filename);
}

void nd_runtime_paths_load_directories_from_inicfg(void) {
    FUNCTION_RUN_ONCE();

    netdata_configured_user_config_dir  = inicfg_get_path(&netdata_config, CONFIG_SECTION_DIRECTORIES, "config",       netdata_configured_user_config_dir);
    netdata_configured_stock_config_dir = inicfg_get_path(&netdata_config, CONFIG_SECTION_DIRECTORIES, "stock config", netdata_configured_stock_config_dir);
    netdata_configured_stock_data_dir   = inicfg_get_path(&netdata_config, CONFIG_SECTION_DIRECTORIES, "stock data",   netdata_configured_stock_data_dir);
    netdata_configured_log_dir          = inicfg_get_path(&netdata_config, CONFIG_SECTION_DIRECTORIES, "log",          netdata_configured_log_dir);
    netdata_configured_web_dir          = inicfg_get_path(&netdata_config, CONFIG_SECTION_DIRECTORIES, "web",          netdata_configured_web_dir);
    netdata_configured_cache_dir        = inicfg_get_path(&netdata_config, CONFIG_SECTION_DIRECTORIES, "cache",        netdata_configured_cache_dir);
    netdata_configured_varlib_dir       = inicfg_get_path(&netdata_config, CONFIG_SECTION_DIRECTORIES, "lib",          netdata_configured_varlib_dir);
    netdata_configured_cloud_dir        = get_varlib_subdir_from_config(netdata_configured_varlib_dir, "cloud.d");
}

void nd_runtime_paths_load_hostname_from_inicfg(void) {
    FUNCTION_RUN_ONCE();

    netdata_configured_host_prefix = inicfg_get(&netdata_config, CONFIG_SECTION_GLOBAL, "host access prefix", "");
    (void) verify_netdata_host_prefix(true);

    char buf[HOST_NAME_MAX * 4 + 1] = "";
    if (!os_hostname(buf, sizeof(buf), netdata_configured_host_prefix))
        netdata_log_error("Cannot get machine hostname.");

    netdata_configured_hostname = inicfg_get(&netdata_config, CONFIG_SECTION_GLOBAL, "hostname", buf);
}
