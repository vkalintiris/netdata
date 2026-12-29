// SPDX-License-Identifier: GPL-3.0-or-later
//! What is in the file. Who changes it adds a step to `opening.rs`, for the files that are there already.

/// `user_version` of the file.
pub(super) const VERSION: u32 = 20;

/// The tables, triggers and indexes. The texts stay in the file: an older Agent and the next one read them.
pub(super) const TABLES: &[&str] = &[
    "CREATE TABLE IF NOT EXISTS host(host_id BLOB PRIMARY KEY, hostname TEXT NOT NULL, \
     registry_hostname TEXT NOT NULL default 'unknown', update_every INT NOT NULL default 1, \
     os TEXT NOT NULL default 'unknown', timezone TEXT NOT NULL default 'unknown', tags TEXT NOT NULL default '',\
     hops INT NOT NULL DEFAULT 0,\
     memory_mode INT DEFAULT 0, abbrev_timezone TEXT DEFAULT '', utc_offset INT NOT NULL DEFAULT 0,\
     program_name TEXT NOT NULL DEFAULT 'unknown', program_version TEXT NOT NULL DEFAULT 'unknown', \
     entries INT NOT NULL DEFAULT 0,\
     health_enabled INT NOT NULL DEFAULT 0, last_connected INT NOT NULL DEFAULT 0)",
    "CREATE TABLE IF NOT EXISTS chart(chart_id blob PRIMARY KEY, host_id blob, type text, id text, name text, \
     family text, context text, title text, unit text, plugin text, module text, priority int, update_every int, \
     chart_type int, memory_mode int, history_entries)",
    "CREATE TABLE IF NOT EXISTS dimension(dim_id blob PRIMARY KEY, chart_id blob, id text, name text, \
     multiplier int, divisor int , algorithm int, options text)",
    "CREATE TABLE IF NOT EXISTS metadata_migration(filename text, file_size, date_created int)",
    "CREATE TABLE IF NOT EXISTS chart_label(chart_id blob, source_type int, label_key text, \
     label_value text, date_created int, PRIMARY KEY (chart_id, label_key))",
    "CREATE TRIGGER IF NOT EXISTS del_chart_label AFTER DELETE ON chart \
     BEGIN DELETE FROM chart_label WHERE chart_id = old.chart_id; END",
    "CREATE TRIGGER IF NOT EXISTS del_chart \
     AFTER DELETE ON dimension \
     FOR EACH ROW \
     BEGIN  DELETE FROM chart WHERE chart_id = OLD.chart_id   \
     AND NOT EXISTS (SELECT 1 FROM dimension WHERE chart_id = OLD.chart_id);END",
    "CREATE TABLE IF NOT EXISTS node_instance (host_id blob PRIMARY KEY, claim_id, node_id, date_created)",
    // `kind`: 1 for the rules of `alerts.d`
    "CREATE TABLE IF NOT EXISTS alert_hash(hash_id blob PRIMARY KEY, date_updated int, alarm text, template text, \
     on_key text, class text, component text, type text, os text, hosts text, lookup text, \
     every text, units text, calc text, families text, plugin text, module text, charts text, green text, \
     red text, warn text, crit text, exec text, to_key text, info text, delay text, options text, \
     repeat text, host_labels text, p_db_lookup_dimensions text, p_db_lookup_method text, p_db_lookup_options int, \
     p_db_lookup_after int, p_db_lookup_before int, p_update_every int, source text, chart_labels text, \
     summary text, time_group_condition INT, time_group_value DOUBLE, time_group_options text, dims_group INT, data_source INT, \
     kind INT)",
    "CREATE TABLE IF NOT EXISTS host_info(host_id blob, system_key text NOT NULL, system_value text NOT NULL, \
     date_created INT, PRIMARY KEY(host_id, system_key))",
    "CREATE TABLE IF NOT EXISTS host_label(host_id blob, source_type int, label_key text NOT NULL, \
     label_value text NOT NULL, date_created INT, PRIMARY KEY (host_id, label_key))",
    "CREATE TRIGGER IF NOT EXISTS ins_host AFTER INSERT ON host BEGIN INSERT INTO node_instance (host_id, date_created) \
     SELECT new.host_id, unixepoch() WHERE new.host_id NOT IN (SELECT host_id FROM node_instance); END",
    // `kind`: 1 for the copies of the alerts of `alerts.d`
    "CREATE TABLE IF NOT EXISTS health_log (health_log_id INTEGER PRIMARY KEY, host_id blob, alarm_id int, \
     config_hash_id blob, name text, chart text, family text, recipient text, units text, exec text, \
     chart_context text, last_transition_id blob, chart_name text, kind INT, UNIQUE (host_id, alarm_id))",
    "CREATE TABLE IF NOT EXISTS health_log_detail (health_log_id int, unique_id int, alarm_id int, alarm_event_id int, \
     updated_by_id int, updates_id int, when_key int, duration int, non_clear_duration int, \
     flags int, exec_run_timestamp int, delay_up_to_timestamp int, \
     info text, exec_code int, new_status real, old_status real, delay int, \
     new_value double, old_value double, last_repeat int, transition_id blob, global_id int, summary text)",
    "CREATE INDEX IF NOT EXISTS ind_d2 on dimension (chart_id)",
    "CREATE INDEX IF NOT EXISTS ind_c3 on chart (host_id)",
    "CREATE INDEX IF NOT EXISTS health_log_ind_1 ON health_log (host_id)",
    // each new alert looks for the number that it had before
    "CREATE INDEX IF NOT EXISTS health_log_ind_2 ON health_log (host_id, chart, name)",
    "CREATE INDEX IF NOT EXISTS health_log_d_ind_2 ON health_log_detail (global_id)",
    "CREATE INDEX IF NOT EXISTS health_log_d_ind_3 ON health_log_detail (transition_id)",
    "CREATE INDEX IF NOT EXISTS health_log_d_ind_9 ON health_log_detail (unique_id DESC, health_log_id)",
    "CREATE INDEX IF NOT EXISTS health_log_d_ind_6 on health_log_detail (health_log_id, when_key)",
    "CREATE TABLE IF NOT EXISTS agent_event_log (id INTEGER PRIMARY KEY, version TEXT, event_type INT, value, date_created INT)",
    "CREATE INDEX IF NOT EXISTS idx_agent_event_log1 on agent_event_log (event_type)",
    "CREATE TABLE IF NOT EXISTS alert_queue  \
     (host_id BLOB, health_log_id INT, unique_id INT, alarm_id INT, status INT, date_scheduled INT,  \
     UNIQUE(host_id, health_log_id, alarm_id))",
    "CREATE INDEX IF NOT EXISTS ind_alert_queue1 ON alert_queue(host_id, date_scheduled)",
    "CREATE TABLE IF NOT EXISTS alert_version (health_log_id INTEGER PRIMARY KEY, unique_id INT, status INT, \
     version INT, date_submitted INT)",
    "CREATE TABLE IF NOT EXISTS aclk_queue (sequence_id INTEGER PRIMARY KEY, host_id blob, health_log_id INT, \
     unique_id INT, date_created INT,  UNIQUE(host_id, health_log_id))",
    "CREATE TABLE IF NOT EXISTS alert_hash_cloud (hash_id BLOB PRIMARY KEY)",
    "CREATE TABLE IF NOT EXISTS ctx_metadata_cleanup (id INTEGER PRIMARY KEY, host_id BLOB, context TEXT NOT NULL, date_created INT NOT NULL, \
     UNIQUE (host_id, context))",
];

/// What goes at each start: rows that belong to nothing, and what older versions made and no question uses.
pub(super) const CLEAN_UP: &[&str] = &[
    "DELETE FROM host WHERE host_id NOT IN (SELECT host_id FROM chart)",
    "DELETE FROM node_instance WHERE host_id NOT IN (SELECT host_id FROM host)",
    "DELETE FROM host_info WHERE host_id NOT IN (SELECT host_id FROM host)",
    "DELETE FROM host_label WHERE host_id NOT IN (SELECT host_id FROM host)",
    "DELETE FROM ctx_metadata_cleanup WHERE host_id NOT IN (SELECT host_id FROM host)",
    "DROP TRIGGER IF EXISTS tr_dim_del",
    "DROP INDEX IF EXISTS ind_d1",
    "DROP INDEX IF EXISTS ind_c1",
    "DROP INDEX IF EXISTS ind_c2",
    "DROP INDEX IF EXISTS alert_hash_index",
    "DROP INDEX IF EXISTS health_log_d_ind_4",
    "DROP INDEX IF EXISTS health_log_d_ind_1",
    "DROP INDEX IF EXISTS health_log_d_ind_5",
    // By `alarm_id`, and by `new_status` with `updated_by_id`: each question has a better index. On a large Parent these two take
    // 800 MB and a third of the time of each new event.
    "DROP INDEX IF EXISTS health_log_d_ind_7",
    "DROP INDEX IF EXISTS health_log_d_ind_8",
    "DELETE FROM alert_hash_cloud WHERE hash_id NOT IN (SELECT hash_id FROM alert_hash)",
];
