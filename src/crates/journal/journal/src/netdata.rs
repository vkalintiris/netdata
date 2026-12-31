use crate::directory::is_journal_file_name;
use crate::explorer::{
    ExplorerSamplingState, cut_value, empty_histogram_for_query, histogram_bucket_count_for_query,
};
use crate::{
    Direction, ExplorerControl, ExplorerFieldMode, ExplorerFilter, ExplorerFtsPattern,
    ExplorerHistogram, ExplorerPage, ExplorerProgress, ExplorerQuery, ExplorerResult, ExplorerRow,
    ExplorerSampling, ExplorerStats, ExplorerStopReason, ExplorerStrategy, FileHeader, FileReader,
    ReaderOptions, Result, SdkError,
};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use std::cell::RefCell;
use std::cmp::{Ordering, Reverse};
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashSet, VecDeque};
#[cfg(unix)]
use std::ffi::CStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

mod response;

pub use response::NetdataFunctionResponse;
use response::{HistogramChart, HistogramDimension};

const UNSET_VALUE: &[u8] = b"-";
const DEFAULT_FUNCTION_HELP: &str = "View, search and analyze systemd journal entries.";
const DEFAULT_FUNCTION_NAME: &str = "systemd-journal";
const DEFAULT_SOURCE_SELECTOR_NAME: &str = "Journal Sources";
const DEFAULT_SOURCE_SELECTOR_HELP: &str = "Select the logs source to query";
const DEFAULT_ITEMS_TO_RETURN: usize = 200;
const DEFAULT_TIME_WINDOW_SECONDS: i64 = 3600;
const DEFAULT_ITEMS_SAMPLING: u64 = 1_000_000;
const DATA_ONLY_CHECK_EVERY_ROWS: u64 = 128;
const API_RELATIVE_TIME_MAX_SECONDS: i64 = 3 * 365 * 86_400;
const MIN_MICROSECOND_TIMESTAMP: i64 = 1_000_000_000_000;
const NETDATA_MISSING_AFTER_RELATIVE_SECONDS: i64 = 600;
const DEFAULT_HISTOGRAM_BUCKETS: usize = 150;
const EFFECTIVELY_DISABLED_TIMEOUT_SECONDS: u64 = 100 * 365 * 24 * 60 * 60;
const NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC: u64 = 5_000_000;
const NETDATA_JOURNAL_VS_REALTIME_DELTA_MAX_USEC: u64 = 2 * 60 * 1_000_000;
const NETDATA_EMPTY_STRING_FACET_HASH_ID: &str = "CzGfAU2z3TC";
const NETDATA_UNAVAILABLE_FIELD_LABEL: &str = "[unavailable field]";
const NETDATA_FACET_MAX_VALUE_LENGTH: usize = 8192;
const NETDATA_MAX_DIRECTORY_SCAN_DEPTH: usize = 64;
const NETDATA_MAX_DIRECTORY_SCAN_COUNT: usize = 8192;
const SOURCE_TYPE_ALL: u64 = 1 << 0;
const SOURCE_TYPE_LOCAL_ALL: u64 = 1 << 1;
const SOURCE_TYPE_REMOTE_ALL: u64 = 1 << 2;
const SOURCE_TYPE_LOCAL_SYSTEM: u64 = 1 << 3;
const SOURCE_TYPE_LOCAL_USER: u64 = 1 << 4;
const SOURCE_TYPE_LOCAL_NAMESPACE: u64 = 1 << 5;
const SOURCE_TYPE_LOCAL_OTHER: u64 = 1 << 6;

pub const NETDATA_SOURCE_TYPE_ALL: u64 = SOURCE_TYPE_ALL;
pub const NETDATA_SOURCE_TYPE_LOCAL_ALL: u64 = SOURCE_TYPE_LOCAL_ALL;
pub const NETDATA_SOURCE_TYPE_REMOTE_ALL: u64 = SOURCE_TYPE_REMOTE_ALL;
pub const NETDATA_SOURCE_TYPE_LOCAL_SYSTEM: u64 = SOURCE_TYPE_LOCAL_SYSTEM;
pub const NETDATA_SOURCE_TYPE_LOCAL_USER: u64 = SOURCE_TYPE_LOCAL_USER;
pub const NETDATA_SOURCE_TYPE_LOCAL_NAMESPACE: u64 = SOURCE_TYPE_LOCAL_NAMESPACE;
pub const NETDATA_SOURCE_TYPE_LOCAL_OTHER: u64 = SOURCE_TYPE_LOCAL_OTHER;

const NETDATA_ACCEPTED_PARAMS: &[&str] = &[
    "info",
    "__logs_sources",
    "after",
    "before",
    "anchor",
    "direction",
    "last",
    "query",
    "facets",
    "histogram",
    "if_modified_since",
    "data_only",
    "delta",
    "tail",
    "sampling",
    "slice",
];

const SYSTEMD_DEFAULT_VIEW_KEYS: &[&str] = &[
    "_HOSTNAME",
    "ND_JOURNAL_PROCESS",
    "MESSAGE",
    "PRIORITY",
    "SYSLOG_FACILITY",
    "ERRNO",
    "ND_JOURNAL_FILE",
    "SYSLOG_IDENTIFIER",
    "UNIT",
    "USER_UNIT",
    "MESSAGE_ID",
    "_BOOT_ID",
    "_SYSTEMD_OWNER_UID",
    "_UID",
    "OBJECT_SYSTEMD_OWNER_UID",
    "OBJECT_UID",
    "_GID",
    "OBJECT_GID",
    "_CAP_EFFECTIVE",
    "_AUDIT_LOGINUID",
    "OBJECT_AUDIT_LOGINUID",
    "_SOURCE_REALTIME_TIMESTAMP",
];

const SYSTEMD_DEFAULT_FACETS: &[&str] = &[
    "_HOSTNAME",
    "PRIORITY",
    "SYSLOG_FACILITY",
    "ERRNO",
    "SYSLOG_IDENTIFIER",
    "UNIT",
    "USER_UNIT",
    "MESSAGE_ID",
    "_BOOT_ID",
    "_SYSTEMD_OWNER_UID",
    "_UID",
    "OBJECT_SYSTEMD_OWNER_UID",
    "OBJECT_UID",
    "_GID",
    "OBJECT_GID",
    "_AUDIT_LOGINUID",
    "OBJECT_AUDIT_LOGINUID",
    "CODE_FILE",
    "_SYSTEMD_UNIT",
    "_SYSTEMD_USER_SLICE",
    "CODE_FUNC",
    "_TRANSPORT",
    "_COMM",
    "_RUNTIME_SCOPE",
    "_MACHINE_ID",
    "_SYSTEMD_SLICE",
    "UNIT_RESULT",
    "_SYSTEMD_CGROUP",
    "_EXE",
    "_SYSTEMD_USER_UNIT",
    "_SYSTEMD_SESSION",
    "COREDUMP_CGROUP",
    "COREDUMP_USER_UNIT",
    "COREDUMP_UNIT",
    "COREDUMP_SIGNAL_NAME",
    "COREDUMP_COMM",
    "_UDEV_DEVNODE",
    "_KERNEL_SUBSYSTEM",
    "OBJECT_EXE",
    "OBJECT_SYSTEMD_CGROUP",
    "OBJECT_COMM",
    "OBJECT_SYSTEMD_UNIT",
    "OBJECT_SYSTEMD_USER_UNIT",
    "_SELINUX_CONTEXT",
    "_NAMESPACE",
    "OBJECT_SYSTEMD_SESSION",
    "CONTAINER_ID",
    "CONTAINER_NAME",
    "CONTAINER_TAG",
    "IMAGE_NAME",
    "ND_NIDL_NODE",
    "ND_NIDL_CONTEXT",
    "ND_LOG_SOURCE",
    "ND_ALERT_NAME",
    "ND_ALERT_CLASS",
    "ND_ALERT_COMPONENT",
    "ND_ALERT_TYPE",
    "ND_ALERT_STATUS",
];

#[derive(Debug, Clone)]
pub struct NetdataFunctionConfig {
    pub function_name: String,
    pub function_help: String,
    pub source_selector_name: String,
    pub source_selector_help: String,
    pub default_facets: Vec<String>,
    pub default_view_keys: Vec<String>,
    pub default_histogram: Option<String>,
    pub reader_options: ReaderOptions,
    pub explorer_strategy: ExplorerStrategy,
}

impl NetdataFunctionConfig {
    pub fn systemd_journal() -> Self {
        Self {
            function_name: DEFAULT_FUNCTION_NAME.to_string(),
            function_help: DEFAULT_FUNCTION_HELP.to_string(),
            source_selector_name: DEFAULT_SOURCE_SELECTOR_NAME.to_string(),
            source_selector_help: DEFAULT_SOURCE_SELECTOR_HELP.to_string(),
            default_facets: SYSTEMD_DEFAULT_FACETS
                .iter()
                .map(|field| (*field).to_string())
                .collect(),
            default_view_keys: SYSTEMD_DEFAULT_VIEW_KEYS
                .iter()
                .map(|field| (*field).to_string())
                .collect(),
            default_histogram: Some("PRIORITY".to_string()),
            reader_options: ReaderOptions::snapshot(),
            explorer_strategy: ExplorerStrategy::Traversal,
        }
    }
}

impl Default for NetdataFunctionConfig {
    fn default() -> Self {
        Self::systemd_journal()
    }
}

#[derive(Debug, Default)]
pub struct DisplayContext {
    user_names: Arc<BTreeMap<u32, String>>,
    group_names: Arc<BTreeMap<u32, String>>,
    boot_first_realtime: BTreeMap<Vec<u8>, u64>,
    uid_display_cache: RefCell<BTreeMap<String, String>>,
    gid_display_cache: RefCell<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Copy)]
pub enum DisplayScope {
    Data,
    Facet,
    Histogram,
}

pub trait NetdataFunctionProfile {
    fn field_display_value(
        &self,
        _context: &DisplayContext,
        _scope: DisplayScope,
        _field: &str,
        value: &[u8],
    ) -> Value {
        Value::String(String::from_utf8_lossy(value).into_owned())
    }

    fn facet_option_name(&self, context: &DisplayContext, field: &str, raw_value: &[u8]) -> String {
        match self.field_display_value(context, DisplayScope::Facet, field, raw_value) {
            Value::String(value) => value,
            other => other.to_string(),
        }
    }

    fn row_options(&self, fields: &BTreeMap<String, Vec<Vec<u8>>>) -> Value {
        if let Some(priority) = last_value(fields, "PRIORITY") {
            return json!({ "severity": priority_to_row_severity(priority) });
        }
        json!({ "severity": "normal" })
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemdJournalProfile;

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemdJournalPluginProfile;

impl NetdataFunctionProfile for SystemdJournalProfile {
    fn field_display_value(
        &self,
        context: &DisplayContext,
        scope: DisplayScope,
        field: &str,
        value: &[u8],
    ) -> Value {
        systemd_field_display_value(context, scope, field, value, false)
    }
}

impl NetdataFunctionProfile for SystemdJournalPluginProfile {
    fn field_display_value(
        &self,
        context: &DisplayContext,
        scope: DisplayScope,
        field: &str,
        value: &[u8],
    ) -> Value {
        systemd_field_display_value(context, scope, field, value, true)
    }
}

#[derive(Debug, Clone)]
pub struct NetdataJournalFunction<P = SystemdJournalProfile> {
    config: NetdataFunctionConfig,
    profile: P,
}

#[derive(Debug, Clone)]
pub struct NetdataFunctionProgress {
    pub current_file: usize,
    pub total_files: usize,
    pub matched_files: u64,
    pub skipped_files: u64,
    pub stats: ExplorerStats,
    pub elapsed: Duration,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetdataJournalFileMetadata {
    pub source_type: Option<u64>,
    pub source_name: Option<String>,
    pub file_last_modified_usec: Option<u64>,
    pub msg_first_realtime_usec: Option<u64>,
    pub msg_last_realtime_usec: Option<u64>,
    pub journal_vs_realtime_delta_usec: Option<u64>,
}

pub trait NetdataFunctionState {
    fn file_metadata(&self, _path: &Path) -> Option<NetdataJournalFileMetadata> {
        None
    }

    fn update_file_journal_vs_realtime_delta_usec(&mut self, _path: &Path, _delta_usec: u64) {}

    /// Changes when the set of journal files does, so that a client knows its list of sources is
    /// old.
    fn sources_version(&self) -> u64 {
        0
    }

    /// Time of the first entry of a boot, over all known files. The files are searched for the
    /// boots that this does not know.
    fn boot_first_realtime_usec(&self, _boot_id: &[u8]) -> Option<u64> {
        None
    }

    /// Names of the users and groups of the host, for when it is not the system that this runs in.
    fn user_names(&self) -> Arc<BTreeMap<u32, String>> {
        Arc::default()
    }

    fn group_names(&self) -> Arc<BTreeMap<u32, String>> {
        Arc::default()
    }

    /// False until all journal directories were scanned once; the response then says so.
    fn is_scan_complete(&self) -> bool {
        true
    }
}

pub struct NetdataFunctionRunOptions<'a> {
    pub timeout: Option<Duration>,
    /// Replaces `timeout` when the deadline may move while the query runs.
    pub deadline_callback: Option<&'a dyn Fn() -> Instant>,
    pub progress_callback: Option<&'a mut dyn FnMut(NetdataFunctionProgress)>,
    pub cancellation_callback: Option<&'a dyn Fn() -> bool>,
    pub state: Option<&'a mut dyn NetdataFunctionState>,
    pub progress_interval: Duration,
}

impl NetdataFunctionRunOptions<'_> {
    pub fn from_timeout_seconds(seconds: u64) -> Self {
        let seconds = if seconds == 0 {
            EFFECTIVELY_DISABLED_TIMEOUT_SECONDS
        } else {
            seconds
        };
        Self {
            timeout: Some(Duration::from_secs(seconds)),
            deadline_callback: None,
            progress_callback: None,
            cancellation_callback: None,
            state: None,
            progress_interval: Duration::from_millis(250),
        }
    }
}

impl Default for NetdataFunctionRunOptions<'_> {
    fn default() -> Self {
        Self {
            timeout: Some(Duration::from_secs(EFFECTIVELY_DISABLED_TIMEOUT_SECONDS)),
            deadline_callback: None,
            progress_callback: None,
            cancellation_callback: None,
            state: None,
            progress_interval: Duration::from_millis(250),
        }
    }
}

impl NetdataJournalFunction<SystemdJournalProfile> {
    pub fn systemd_journal() -> Self {
        Self {
            config: NetdataFunctionConfig::systemd_journal(),
            profile: SystemdJournalProfile,
        }
    }
}

impl NetdataJournalFunction<SystemdJournalPluginProfile> {
    pub fn systemd_journal_plugin_compatible() -> Self {
        Self {
            config: NetdataFunctionConfig::systemd_journal(),
            profile: SystemdJournalPluginProfile,
        }
    }
}

impl<P> NetdataJournalFunction<P>
where
    P: NetdataFunctionProfile,
{
    pub fn new(mut config: NetdataFunctionConfig, profile: P) -> Self {
        if config.source_selector_name.is_empty() {
            config.source_selector_name = DEFAULT_SOURCE_SELECTOR_NAME.to_string();
        }
        if config.source_selector_help.is_empty() {
            config.source_selector_help = DEFAULT_SOURCE_SELECTOR_HELP.to_string();
        }
        Self { config, profile }
    }

    pub fn run_directory_request_json(
        &self,
        directory: &Path,
        request: &Value,
    ) -> Result<NetdataFunctionResponse> {
        self.run_directory_request_json_with_options(
            directory,
            request,
            NetdataFunctionRunOptions::default(),
        )
    }

    pub fn run_directory_request_json_with_options(
        &self,
        directory: &Path,
        request: &Value,
        mut options: NetdataFunctionRunOptions<'_>,
    ) -> Result<NetdataFunctionResponse> {
        let collection = collect_journal_files(directory)?;
        self.run_request(collection, request, &mut options)
    }

    /// Runs a request over the given files, whatever directories they are in.
    pub fn run_files_request_json(
        &self,
        files: Vec<PathBuf>,
        request: &Value,
        mut options: NetdataFunctionRunOptions<'_>,
    ) -> Result<NetdataFunctionResponse> {
        let collection = JournalFileCollection {
            files,
            ..JournalFileCollection::default()
        };
        self.run_request(collection, request, &mut options)
    }

    fn run_request(
        &self,
        collection: JournalFileCollection,
        request: &Value,
        options: &mut NetdataFunctionRunOptions<'_>,
    ) -> Result<NetdataFunctionResponse> {
        let request = match NetdataRequest::parse(request, &self.config) {
            Ok(request) => request,
            Err(message) => return Ok(netdata_function_error(400, &message)),
        };
        let paths = collection.files;
        if request.info {
            return Ok(self.info_response(request.echo, &paths, options));
        }
        let annotation_paths = paths.clone();

        let selected =
            select_journal_files_for_request(paths, &request, self.config.reader_options, options);
        if let Some(response) = not_modified_before_scan_response(&request, &selected) {
            return Ok(response);
        }
        let fixed_deadline = options.timeout.map(|timeout| Instant::now() + timeout);
        let fixed_deadline = fixed_deadline.map(|deadline| move || deadline);
        let deadline = options
            .deadline_callback
            .or_else(|| fixed_deadline.as_ref().map(|deadline| deadline as _));
        let mut combined = self.explore_files(&selected.files, &request, deadline, options)?;
        combined.skipped_files = combined.skipped_files.saturating_add(collection.skipped);
        combined.file_errors.extend(collection.errors);
        if let Some(response) = unusable_result_response(&request, &combined) {
            return Ok(response);
        }
        // The dashboard also lists the values that no selected entry has.
        if !request.data_only {
            combined.add_zero_count_facet_values_from_files(
                &request.facets,
                self.config.reader_options,
            );
            combined.add_zero_count_selected_filter_values(&request);
        }
        Ok(self.query_response(request, &annotation_paths, combined, options))
    }

    pub fn run_directory_request_bytes(
        &self,
        directory: &Path,
        request: &[u8],
    ) -> Result<NetdataFunctionResponse> {
        self.run_directory_request_bytes_with_options(
            directory,
            request,
            NetdataFunctionRunOptions::default(),
        )
    }

    pub fn run_directory_request_bytes_with_options(
        &self,
        directory: &Path,
        request: &[u8],
        options: NetdataFunctionRunOptions<'_>,
    ) -> Result<NetdataFunctionResponse> {
        let request: Value = serde_json::from_slice(request).map_err(|err| {
            SdkError::InvalidPath(format!("invalid Netdata function JSON: {err}"))
        })?;
        self.run_directory_request_json_with_options(directory, &request, options)
    }

    fn explore_files(
        &self,
        files: &[SelectedJournalFile],
        request: &NetdataRequest,
        deadline: Option<&dyn Fn() -> Instant>,
        options: &mut NetdataFunctionRunOptions<'_>,
    ) -> Result<CombinedResult> {
        let query = request.to_explorer_query(
            files.len() as u64,
            None,
            NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC,
        );
        let mut combined = CombinedResult::default();
        let page_window = RefCell::new(NetdataPageWindow::for_request(request));
        combined.sampling_enabled = query.sampling.is_some();
        let mut sampling_state =
            ExplorerSamplingState::for_query(&query, histogram_bucket_count_for_query(&query));
        let started = Instant::now();
        let total_files = files.len();
        let mut slowest_file = Duration::ZERO;
        for (file_index, file) in files.iter().enumerate() {
            let path = &file.path;
            if should_stop_before_file(&mut combined, deadline, slowest_file, options) {
                break;
            }
            let file_started = Instant::now();
            let Some(mut reader) = self.open_file_for_explore(
                path,
                &mut combined,
                options,
                progress_context(file_index, total_files, started),
            )?
            else {
                continue;
            };
            let query = request.file_query(files.len(), reader.header(), &file.order);
            collect_column_fields_for_file(&mut reader, request, path, &mut combined);
            let explored = self.explore_single_file(
                &mut reader,
                request,
                &query,
                deadline,
                options,
                &combined,
                &page_window,
                sampling_state.as_mut(),
                progress_context(file_index, total_files, started),
                file.order.journal_vs_realtime_delta_usec,
            );
            let ExploredFile {
                result,
                stop_reason,
                error,
            } = match explored {
                Ok(explored) => explored,
                Err(err) => {
                    combined.record_file_error(path, &err);
                    combined.skipped_files = combined.skipped_files.saturating_add(1);
                    continue;
                }
            };
            if let Some(err) = error {
                combined.record_file_error(path, &err);
            }
            combined.matched_files = combined.matched_files.saturating_add(1);
            combined.matched_paths.push(path.clone());
            let duration = file_started.elapsed();
            slowest_file = slowest_file.max(duration);
            combined.file_reports.push(file_report(
                file,
                &result.stats,
                duration,
                combined.sampling_enabled,
            ));
            if finish_explored_file(
                options,
                request,
                file,
                &query,
                result,
                stop_reason,
                &mut combined,
                files,
                file_index,
                progress_context(file_index, total_files, started),
            )? {
                break;
            }
        }
        combined.expand_row_payloads(self.config.reader_options);
        combined.page_counters = Some(page_window.into_inner().counters());
        Ok(combined)
    }

    fn open_file_for_explore(
        &self,
        path: &Path,
        combined: &mut CombinedResult,
        options: &mut NetdataFunctionRunOptions<'_>,
        progress: ProgressContext,
    ) -> Result<Option<FileReader>> {
        match FileReader::open_with_options(path, self.config.reader_options) {
            Ok(reader) => Ok(Some(reader)),
            Err(err) => {
                combined.record_file_error(path, &err.into());
                combined.skipped_files = combined.skipped_files.saturating_add(1);
                emit_progress_for_combined(options, combined, progress);
                Ok(None)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn explore_single_file(
        &self,
        reader: &mut FileReader,
        request: &NetdataRequest,
        query: &ExplorerQuery,
        deadline: Option<&dyn Fn() -> Instant>,
        options: &mut NetdataFunctionRunOptions<'_>,
        combined: &CombinedResult,
        page_window: &RefCell<NetdataPageWindow>,
        sampling_state: Option<&mut ExplorerSamplingState>,
        progress: ProgressContext,
        realtime_delta_usec: u64,
    ) -> Result<ExploredFile> {
        let cancellation_callback = options.cancellation_callback;
        let progress_interval = options.progress_interval;
        let mut explorer_progress = |explorer_progress: ExplorerProgress| {
            emit_explorer_progress(options, combined, explorer_progress, progress);
        };
        let mut control = ExplorerControl::new();
        control.keep_result_on_error();
        control.set_deadline(deadline);
        control.set_cancellation_callback(cancellation_callback);
        control.set_progress_interval(progress_interval);
        control.set_progress_callback(Some(&mut explorer_progress));
        control.set_sampling_state(sampling_state);
        let mut candidate_row =
            |realtime_usec| page_window.borrow().candidate_to_keep(realtime_usec);
        control.set_candidate_row_callback(Some(&mut candidate_row));
        let mut matched_row = |realtime_usec, rows_matched| {
            delta_scan_can_stop(
                request,
                page_window,
                realtime_usec,
                rows_matched,
                realtime_delta_usec,
            )
        };
        control.set_matched_row_callback(Some(&mut matched_row));
        let result = reader.explore_with_strategy_cursor_rows_controlled(
            query,
            self.config.explorer_strategy,
            &mut control,
        )?;
        Ok(ExploredFile {
            result,
            stop_reason: control.stop_reason(),
            error: control.take_scan_error(),
        })
    }

    fn info_response(
        &self,
        echo: Value,
        paths: &[PathBuf],
        options: &NetdataFunctionRunOptions<'_>,
    ) -> NetdataFunctionResponse {
        response_of(json!({
            "_request": echo,
            "versions": { "sources": sources_version(options) },
            "v": 3,
            "accepted_params": self.accepted_params_from_fields(&[]),
            "required_params": self.required_source_params(paths, options),
            "show_ids": true,
            "has_history": true,
            "pagination": {
                "enabled": true,
                "key": "anchor",
                "column": "timestamp",
                "units": "timestamp_usec",
            },
            "status": 200,
            "type": "table",
            "help": self.config.function_help.as_str(),
        }))
    }

    fn query_response(
        &self,
        request: NetdataRequest,
        annotation_paths: &[PathBuf],
        mut combined: CombinedResult,
        options: &NetdataFunctionRunOptions<'_>,
    ) -> NetdataFunctionResponse {
        let artifacts =
            self.query_response_artifacts(&request, annotation_paths, &mut combined, options);
        let mut response = base_query_response(&request, &combined, options);
        self.add_query_response_metadata(&mut response, &request, &combined, artifacts);
        response
    }

    fn query_response_artifacts(
        &self,
        request: &NetdataRequest,
        annotation_paths: &[PathBuf],
        combined: &mut CombinedResult,
        options: &NetdataFunctionRunOptions<'_>,
    ) -> QueryResponseArtifacts {
        let reportable_facet_fields = self.reportable_facet_fields(request, combined);
        let reportable_facet_field_names = string_fields(&reportable_facet_fields);
        let columns = self.build_columns(
            &request,
            &reportable_facet_fields,
            &combined.rows,
            &combined.facets,
            &combined.column_fields,
        );
        let boot_ids = response_boot_ids(
            &columns.order,
            &combined.rows,
            &combined.facets,
            combined.histogram.as_ref(),
        );
        let context = DisplayContext {
            boot_first_realtime: boots_first_realtime(
                annotation_paths,
                self.config.reader_options,
                boot_ids,
                options.state.as_deref(),
            ),
            user_names: options
                .state
                .as_deref()
                .map(|state| state.user_names())
                .unwrap_or_default(),
            group_names: options
                .state
                .as_deref()
                .map(|state| state.group_names())
                .unwrap_or_default(),
            ..DisplayContext::default()
        };
        let data =
            self.build_data_rows(&context, &columns.order, &combined.rows, request.direction);
        let facets = self.build_facets(&context, &reportable_facet_fields, &combined.facets);
        let histogram = self.query_histogram_artifact(request, combined, &context);
        let message = query_message(
            combined.timed_out,
            combined.partial && !combined.timed_out,
            options
                .state
                .as_deref()
                .is_none_or(|state| state.is_scan_complete()),
            &combined.stats,
        );
        let items = response_items(request, combined, data.len() as u64);
        QueryResponseArtifacts {
            reportable_facet_field_names,
            columns,
            data,
            facets,
            histogram,
            message,
            items,
        }
    }

    fn add_query_response_metadata(
        &self,
        response: &mut NetdataFunctionResponse,
        request: &NetdataRequest,
        combined: &CombinedResult,
        artifacts: QueryResponseArtifacts,
    ) {
        let object = &mut response.members;
        if !request.data_only {
            self.add_full_query_response_metadata(object, request, combined, &artifacts);
        } else if request.histogram.is_some() {
            object.insert(
                "available_histograms".to_string(),
                self.available_histograms(request, combined),
            );
        }
        add_last_modified_if_needed(object, request, combined);
        add_sampling_if_needed(object, combined);
        // Moved, because the rows can take many megabytes.
        object.insert("columns".to_string(), Value::Object(artifacts.columns.map));
        object.insert("data".to_string(), Value::Array(artifacts.data));
        if !request.data_only || request.delta {
            let (facets_key, histogram_key, items_key) = response_analysis_keys(request.data_only);
            object.insert(facets_key.to_string(), artifacts.facets);
            object.insert(items_key.to_string(), artifacts.items);
            match artifacts.histogram {
                Some(histogram) => response.histogram = Some((histogram_key, histogram)),
                None => {
                    object.insert(histogram_key.to_string(), Value::Null);
                }
            }
        }
    }

    /// Takes the histogram out of the result.
    fn query_histogram_artifact(
        &self,
        request: &NetdataRequest,
        combined: &mut CombinedResult,
        context: &DisplayContext,
    ) -> Option<HistogramChart> {
        let histogram = match combined.histogram.take() {
            Some(histogram) => histogram,
            None => {
                let histogram_field = request.histogram.as_ref()?;
                if request.data_only && !request.delta {
                    return None;
                }
                let query = request.to_explorer_query(
                    combined.matched_files,
                    None,
                    NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC,
                );
                empty_histogram_for_query(histogram_field.as_bytes(), &query)
            }
        };
        let known_values = combined.facets.get(histogram.field.as_slice());
        Some(self.build_histogram(context, histogram, known_values))
    }

    fn add_full_query_response_metadata(
        &self,
        object: &mut Map<String, Value>,
        request: &NetdataRequest,
        combined: &CombinedResult,
        artifacts: &QueryResponseArtifacts,
    ) {
        object.insert("message".to_string(), artifacts.message.clone());
        object.insert("update_every".to_string(), Value::from(1));
        object.insert(
            "help".to_string(),
            Value::from(self.config.function_help.as_str()),
        );
        object.insert(
            "accepted_params".to_string(),
            self.accepted_params_from_fields(&artifacts.reportable_facet_field_names),
        );
        object.insert("default_sort_column".to_string(), Value::from("timestamp"));
        object.insert("default_charts".to_string(), Value::Array(Vec::new()));
        object.insert(
            "available_histograms".to_string(),
            self.available_histograms(request, combined),
        );
    }

    fn build_columns(
        &self,
        request: &NetdataRequest,
        reportable_facet_fields: &[Vec<u8>],
        rows: &[LocatedRow],
        facets: &BTreeMap<Vec<u8>, BTreeMap<Vec<u8>, u64>>,
        column_fields: &BTreeSet<String>,
    ) -> Columns {
        let mut order = vec!["timestamp".to_string(), "rowOptions".to_string()];
        // What the user asked for comes first.
        if request.facets_are_requested {
            push_unique_many(&mut order, &string_fields(reportable_facet_fields));
        }
        push_unique_many(&mut order, &self.config.default_view_keys);
        push_unique_many(&mut order, &string_fields(reportable_facet_fields));
        if let Some(histogram) = &request.histogram {
            push_unique(&mut order, histogram);
        }
        for field in column_fields {
            push_unique(&mut order, field);
        }

        for (field, values) in facets {
            if !facet_group_is_reportable(values) {
                continue;
            }
            push_unique(&mut order, &String::from_utf8_lossy(field));
        }
        for row in rows {
            let fields = row_fields(row);
            for field in fields.keys() {
                push_unique(&mut order, field);
            }
        }

        let mut map = Map::new();
        for (index, key) in order.iter().enumerate() {
            map.insert(key.clone(), column_metadata(key, index));
        }
        Columns { order, map }
    }

    fn build_data_rows(
        &self,
        context: &DisplayContext,
        column_order: &[String],
        rows: &[LocatedRow],
        direction: Direction,
    ) -> Vec<Value> {
        let row_iter: Box<dyn Iterator<Item = &LocatedRow> + '_> = match direction {
            Direction::Forward => Box::new(rows.iter().rev()),
            Direction::Backward => Box::new(rows.iter()),
        };
        row_iter
            .map(|located| {
                let fields = row_fields(located);
                let mut row = Vec::with_capacity(column_order.len());
                for column in column_order {
                    let value = match column.as_str() {
                        "timestamp" => Value::from(located.row.realtime_usec),
                        "rowOptions" => self.profile.row_options(&fields),
                        field => last_value(&fields, field)
                            .map(|value| {
                                self.profile.field_display_value(
                                    context,
                                    DisplayScope::Data,
                                    field,
                                    value,
                                )
                            })
                            .unwrap_or(Value::Null),
                    };
                    row.push(value);
                }
                Value::Array(row)
            })
            .collect()
    }

    fn build_facets(
        &self,
        context: &DisplayContext,
        requested: &[Vec<u8>],
        facets: &BTreeMap<Vec<u8>, BTreeMap<Vec<u8>, u64>>,
    ) -> Value {
        let mut out = Vec::new();
        let order_by_field = display_order(&string_fields(requested));
        for field in requested {
            let values = facets.get(field);
            let field_name = String::from_utf8_lossy(field).into_owned();
            let mut options: Vec<_> = values
                .into_iter()
                .flat_map(|values| values.iter())
                .filter(|(value, count)| {
                    (!value.is_empty() && value.as_slice() != UNSET_VALUE)
                        || (**count == 0 && value.is_empty())
                })
                .map(|(value, count)| {
                    if *count == 0 && value.is_empty() {
                        return json!({
                            "id": NETDATA_EMPTY_STRING_FACET_HASH_ID,
                            "name": NETDATA_UNAVAILABLE_FIELD_LABEL,
                            "count": count,
                        });
                    }
                    json!({
                        "id": String::from_utf8_lossy(value).into_owned(),
                        "name": self.profile.facet_option_name(context, &field_name, value),
                        "count": count,
                    })
                })
                .collect();
            sort_facet_options(&field_name, &mut options);
            for (idx, option) in options.iter_mut().enumerate() {
                if let Some(object) = option.as_object_mut() {
                    object.insert("order".to_string(), Value::from((idx + 1) as u64));
                }
            }
            out.push(json!({
                "id": &field_name,
                "name": &field_name,
                "order": order_by_field.get(&field_name).copied().unwrap_or(0),
                "options": options,
            }));
        }
        Value::Array(out)
    }

    fn build_histogram(
        &self,
        context: &DisplayContext,
        histogram: ExplorerHistogram,
        known_values: Option<&BTreeMap<Vec<u8>, u64>>,
    ) -> HistogramChart {
        let field = String::from_utf8_lossy(&histogram.field).into_owned();
        let update_every = histogram_update_every_seconds(&histogram);
        let window = (
            histogram_after_seconds(&histogram),
            histogram_before_seconds(&histogram),
        );
        let slots = histogram
            .buckets
            .iter()
            .map(|bucket| bucket.start_realtime_usec / 1000)
            .collect();
        let mut values: BTreeMap<Vec<u8>, Option<Vec<u64>>> = histogram
            .values
            .into_iter()
            .map(|(value, counts)| (value, Some(counts)))
            .collect();
        for value in known_values.into_iter().flat_map(BTreeMap::keys) {
            if !value.is_empty() && value.as_slice() != UNSET_VALUE && !values.contains_key(value) {
                values.insert(value.clone(), None);
            }
        }
        let dimensions = values
            .into_iter()
            .map(|(value, counts)| {
                let name = match self.profile.field_display_value(
                    context,
                    DisplayScope::Histogram,
                    &field,
                    &value,
                ) {
                    Value::String(name) => name,
                    other => other.to_string(),
                };
                HistogramDimension::new(string_from_utf8_lossy(value), name, counts)
            })
            .collect();
        HistogramChart::new(field, slots, update_every, window, dimensions)
    }

    fn accepted_params_from_fields(&self, fields: &[String]) -> Value {
        NETDATA_ACCEPTED_PARAMS
            .iter()
            .copied()
            .chain(fields.iter().map(String::as_str))
            .map(|field| Value::String(field.to_string()))
            .collect()
    }

    fn required_source_params(
        &self,
        paths: &[PathBuf],
        options: &NetdataFunctionRunOptions<'_>,
    ) -> Value {
        let mut all = JournalSourceSummary::default();
        let mut local = JournalSourceSummary::default();
        let mut local_namespaces = JournalSourceSummary::default();
        let mut local_system = JournalSourceSummary::default();
        let mut local_user = JournalSourceSummary::default();
        let mut remote = JournalSourceSummary::default();
        let mut other = JournalSourceSummary::default();
        let mut exact = BTreeMap::<String, JournalSourceSummary>::new();

        for path in paths {
            let metadata = file_metadata(options, path);
            let source_type = metadata
                .as_ref()
                .and_then(|metadata| metadata.source_type)
                .unwrap_or_else(|| journal_file_source_type(path));
            all.add_path(path, self.config.reader_options, metadata.as_ref());
            if source_type & SOURCE_TYPE_LOCAL_ALL != 0 {
                local.add_path(path, self.config.reader_options, metadata.as_ref());
            }
            if source_type & SOURCE_TYPE_LOCAL_NAMESPACE != 0 {
                local_namespaces.add_path(path, self.config.reader_options, metadata.as_ref());
            }
            if source_type & SOURCE_TYPE_LOCAL_SYSTEM != 0 {
                local_system.add_path(path, self.config.reader_options, metadata.as_ref());
            }
            if source_type & SOURCE_TYPE_LOCAL_USER != 0 {
                local_user.add_path(path, self.config.reader_options, metadata.as_ref());
            }
            if source_type & SOURCE_TYPE_REMOTE_ALL != 0 {
                remote.add_path(path, self.config.reader_options, metadata.as_ref());
            }
            if source_type & SOURCE_TYPE_LOCAL_OTHER != 0 {
                other.add_path(path, self.config.reader_options, metadata.as_ref());
            }
            let source_name = metadata
                .as_ref()
                .and_then(|metadata| metadata.source_name.as_deref().map(str::to_owned))
                .or_else(|| journal_file_exact_source_name(path));
            if let Some(source_name) = source_name {
                exact.entry(source_name).or_default().add_path(
                    path,
                    self.config.reader_options,
                    metadata.as_ref(),
                );
            }
        }

        let mut source_options = Vec::new();
        push_source_option(&mut source_options, "all", &all);
        push_source_option(&mut source_options, "all-local-logs", &local);
        push_source_option(
            &mut source_options,
            "all-local-namespaces",
            &local_namespaces,
        );
        push_source_option(&mut source_options, "all-local-system-logs", &local_system);
        push_source_option(&mut source_options, "all-local-user-logs", &local_user);
        push_source_option(&mut source_options, "all-remote-systems", &remote);
        push_source_option(&mut source_options, "all-uncategorized", &other);
        for (name, summary) in exact {
            push_source_option(&mut source_options, &name, &summary);
        }

        json!([{
            "id": "__logs_sources",
            "name": self.config.source_selector_name.as_str(),
            "help": self.config.source_selector_help.as_str(),
            "type": "multiselect",
            "options": source_options,
        }])
    }

    /// The facets a request names are all reported. Without any, a default facet is reported when
    /// the view always has it, or when the journals have the field.
    fn reportable_facet_fields(
        &self,
        request: &NetdataRequest,
        combined: &CombinedResult,
    ) -> Vec<Vec<u8>> {
        let is_known = |field: &[u8]| {
            let Ok(name) = std::str::from_utf8(field) else {
                return false;
            };
            self.config.default_view_keys.iter().any(|key| key == name)
                || combined.column_fields.contains(name)
                || combined
                    .facets
                    .get(field)
                    .is_some_and(facet_group_is_reportable)
        };
        let mut fields: Vec<Vec<u8>> = Vec::new();
        for field in &request.facets {
            if !fields.contains(field) && (request.facets_are_requested || is_known(field)) {
                fields.push(field.clone());
            }
        }
        fields
    }

    fn available_histograms(&self, request: &NetdataRequest, combined: &CombinedResult) -> Value {
        let mut fields = string_fields(&self.reportable_facet_fields(request, combined));
        if request.data_only {
            if let Some(histogram) = &request.histogram {
                push_unique(&mut fields, histogram);
            }
        }
        let order_by_field = display_order(&fields);

        fields
            .into_iter()
            .map(|field| {
                let order = order_by_field.get(&field).copied().unwrap_or(0);
                json!({
                    "id": field,
                    "name": field,
                    "order": order,
                })
            })
            .collect()
    }
}

/// Copies only when the bytes are not UTF-8.
fn string_from_utf8_lossy(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes)
        .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned())
}

fn histogram_after_seconds(histogram: &ExplorerHistogram) -> u64 {
    histogram
        .buckets
        .first()
        .map(|bucket| bucket.start_realtime_usec / 1_000_000)
        .unwrap_or(0)
}

fn histogram_before_seconds(histogram: &ExplorerHistogram) -> u64 {
    histogram
        .buckets
        .last()
        .map(|bucket| bucket.end_realtime_usec / 1_000_000)
        .unwrap_or(0)
}

fn now_unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Debug, Clone)]
struct NetdataRequest {
    info: bool,
    echo: Value,
    after_realtime_usec: Option<u64>,
    before_realtime_usec: Option<u64>,
    if_modified_since_usec: u64,
    anchor: Option<u64>,
    direction: Direction,
    limit: usize,
    slice: bool,
    data_only: bool,
    delta: bool,
    tail: bool,
    sampling: u64,
    source_type: u64,
    exact_sources: Vec<String>,
    filters: Vec<ExplorerFilter>,
    facets: Vec<Vec<u8>>,
    /// False when `facets` are the defaults of the function.
    facets_are_requested: bool,
    histogram: Option<String>,
    fts_terms: Vec<ExplorerFtsPattern>,
    fts_patterns: Vec<Vec<u8>>,
    fts_negative_patterns: Vec<Vec<u8>>,
}

impl NetdataRequest {
    /// The error is a message for the client.
    fn parse(value: &Value, config: &NetdataFunctionConfig) -> std::result::Result<Self, String> {
        let object = value
            .as_object()
            .ok_or("the request payload is not a JSON object")?;
        let object = &typed_request_members(object)?;
        let now_seconds = unix_now_seconds();
        let info = get_bool(object, "info").unwrap_or(false);
        let after = get_i64(object, "after");
        let before = get_i64(object, "before");
        let (after_realtime_usec, before_realtime_usec) =
            normalize_time_window(now_seconds, after, before);
        let direction = request_direction(object);
        let if_modified_since_usec = get_u64(object, "if_modified_since").unwrap_or_default();
        let data_only = get_bool(object, "data_only").unwrap_or(false);
        let delta = request_delta(data_only, object);
        let tail = request_tail(data_only, if_modified_since_usec, object);
        // `slice: false` asks for a query that reads all entries: nothing is sampled, and the facet
        // of a filtered field also counts the values that the filter leaves out.
        let slice = get_bool(object, "slice").unwrap_or(true);
        let sampling = get_u64(object, "sampling").unwrap_or(DEFAULT_ITEMS_SAMPLING);
        let (anchor, direction) = request_anchor_and_direction(
            object,
            tail,
            direction,
            after_realtime_usec,
            before_realtime_usec,
        );
        let requested_limit = request_limit(object);
        let limit = requested_limit.max(2);
        let requested_facets = parse_string_array(object.get("facets"));
        let requested_histogram = request_histogram(object);
        let histogram = request_histogram_or_default(&requested_histogram, config);
        let requested_query = request_query(object);
        let (fts_terms, fts_patterns, fts_negative_patterns) = requested_query
            .as_deref()
            .map(parse_fts_query_patterns)
            .unwrap_or_default();
        let source_selection = parse_source_selection(object.get("selections"));
        let filters = parse_filters(object.get("selections"));
        let facets = request_facets(&requested_facets, &filters, config);
        let field_names = facets
            .iter()
            .map(Vec::as_slice)
            .chain(histogram.iter().map(String::as_bytes));
        for name in field_names {
            if name.is_empty() || name.contains(&b'=') {
                let name = String::from_utf8_lossy(name);
                return Err(format!("'{name}' is not a journal field name"));
            }
        }

        let echo_input = RequestEchoInput {
            info,
            after_realtime_usec,
            before_realtime_usec,
            if_modified_since_usec,
            anchor,
            direction,
            limit: requested_limit,
            slice,
            data_only,
            delta,
            tail,
            sampling,
            source_type: source_selection.source_type,
            requested_facets: requested_facets.as_deref(),
            selections: object.get("selections"),
            histogram: requested_histogram.as_deref(),
            query: requested_query.as_deref(),
        };
        let echo = normalized_request_echo(&echo_input);

        Ok(Self {
            info,
            echo,
            after_realtime_usec,
            before_realtime_usec,
            if_modified_since_usec,
            anchor,
            direction,
            limit,
            slice,
            data_only,
            delta,
            tail,
            sampling: if slice { sampling } else { 0 },
            source_type: source_selection.source_type,
            exact_sources: source_selection.exact_sources,
            filters,
            facets,
            facets_are_requested: requested_facets.is_some(),
            histogram,
            fts_terms,
            fts_patterns,
            fts_negative_patterns,
        })
    }

    fn matches_source(&self, source_type: u64, source_name: Option<&str>) -> bool {
        let nothing_is_selected = self.source_type == 0 && self.exact_sources.is_empty();
        nothing_is_selected
            || self.source_type & (SOURCE_TYPE_ALL | source_type) != 0
            || source_name.is_some_and(|name| {
                self.exact_sources
                    .iter()
                    .any(|pattern| wildcard_matches(pattern, name))
            })
    }

    /// A tail request returns what is newer than its anchor, although it reads backward.
    fn pages_backward(&self) -> bool {
        self.direction == Direction::Backward && !self.tail
    }

    fn to_explorer_query(
        &self,
        matched_files: u64,
        file_header: Option<FileHeader>,
        realtime_slack_usec: u64,
    ) -> ExplorerQuery {
        let analysis_enabled = !self.data_only || self.delta;
        // Rows beyond the anchor of a page are still part of the counters, unless only data was asked.
        let page = ExplorerPage {
            ignore_rows_outside: self.data_only,
            ..match (self.anchor, self.pages_backward()) {
                (anchor, true) => ExplorerPage {
                    older_than_usec: anchor,
                    ..ExplorerPage::default()
                },
                (anchor, false) => ExplorerPage {
                    newer_than_usec: anchor,
                    ..ExplorerPage::default()
                },
            }
        };
        let after_realtime_usec = self.after_realtime_usec;
        let before_realtime_usec = self.before_realtime_usec;
        let sampling = (!self.data_only
            && self.sampling != 0
            && matched_files != 0
            && after_realtime_usec.is_some()
            && before_realtime_usec.is_some())
        .then(|| {
            let header = file_header.unwrap_or(FileHeader {
                signature: [0; 8],
                compatible_flags: 0,
                incompatible_flags: 0,
                state: 0,
                file_id: [0; 16],
                machine_id: [0; 16],
                header_size: 0,
                arena_size: 0,
                data_hash_table_size: 0,
                field_hash_table_size: 0,
                n_objects: 0,
                n_entries: 0,
                head_entry_realtime: 0,
                tail_entry_realtime: 0,
                tail_entry_monotonic: 0,
                head_entry_seqnum: 0,
                tail_entry_seqnum: 0,
                tail_entry_boot_id: [0; 16],
                seqnum_id: [0; 16],
                n_data: 0,
                n_fields: 0,
                n_tags: 0,
                n_entry_arrays: 0,
                data_hash_chain_depth: 0,
                field_hash_chain_depth: 0,
            });
            let messages_in_file = header
                .tail_entry_seqnum
                .checked_sub(header.head_entry_seqnum)
                .and_then(|span| span.checked_add(1))
                .filter(|_| header.head_entry_seqnum != 0 && header.tail_entry_seqnum != 0)
                .unwrap_or(header.n_entries);
            ExplorerSampling {
                budget: self.sampling,
                matched_files,
                file_head_realtime_usec: header.head_entry_realtime,
                file_tail_realtime_usec: header.tail_entry_realtime,
                file_head_seqnum: header.head_entry_seqnum,
                file_tail_seqnum: header.tail_entry_seqnum,
                file_entries: messages_in_file,
            }
        });
        ExplorerQuery {
            after_realtime_usec,
            before_realtime_usec,
            page,
            direction: self.direction,
            limit: self.limit,
            filters: self.filters.clone(),
            facets: analysis_enabled
                .then(|| self.facets.clone())
                .unwrap_or_default(),
            histogram: analysis_enabled
                .then(|| {
                    self.histogram
                        .as_ref()
                        .map(|field| field.as_bytes().to_vec())
                })
                .flatten(),
            histogram_after_realtime_usec: self.after_realtime_usec,
            histogram_before_realtime_usec: self.before_realtime_usec,
            histogram_target_buckets: DEFAULT_HISTOGRAM_BUCKETS,
            fts_terms: self.fts_terms.clone(),
            fts_patterns: self.fts_patterns.clone(),
            fts_negative_patterns: self.fts_negative_patterns.clone(),
            field_mode: ExplorerFieldMode::LastValue,
            exclude_facet_field_filters: !self.slice,
            use_source_realtime: true,
            max_value_length: NETDATA_FACET_MAX_VALUE_LENGTH,
            realtime_slack_usec: normalize_journal_vs_realtime_delta_usec(realtime_slack_usec),
            stop_when_rows_full: self.data_only && !(self.tail && self.anchor.is_some()),
            stop_when_rows_full_check_every: DATA_ONLY_CHECK_EVERY_ROWS,
            sampling,
            debug_collect_column_fields_by_row_traversal: false,
        }
    }

    fn file_query(
        &self,
        matched_files: usize,
        file_header: FileHeader,
        order: &JournalFileOrderInfo,
    ) -> ExplorerQuery {
        let mut query = self.to_explorer_query(
            matched_files as u64,
            Some(file_header),
            order.journal_vs_realtime_delta_usec,
        );
        if self.data_only && self.delta {
            query.stop_when_rows_full = false;
        }
        query
    }
}

#[derive(Debug, Clone)]
struct LocatedRow {
    file_path: PathBuf,
    row: ExplorerRow,
}

#[derive(Debug, Default)]
struct JournalSourceSummary {
    files: u64,
    total_size: u64,
    first_realtime_usec: Option<u64>,
    last_realtime_usec: Option<u64>,
}

impl JournalSourceSummary {
    #[cfg(test)]
    fn from_paths(
        paths: &[PathBuf],
        reader_options: ReaderOptions,
        options: &NetdataFunctionRunOptions<'_>,
    ) -> Self {
        let mut summary = Self::default();
        for path in paths {
            let metadata = file_metadata(options, path);
            summary.add_path(path, reader_options, metadata.as_ref());
        }
        summary
    }

    fn add_path(
        &mut self,
        path: &Path,
        reader_options: ReaderOptions,
        metadata: Option<&NetdataJournalFileMetadata>,
    ) {
        if let Ok(metadata) = std::fs::metadata(path) {
            self.files = self.files.saturating_add(1);
            self.total_size = self.total_size.saturating_add(metadata.len());
        }
        if let Some(metadata) = metadata {
            let metadata_first = metadata.msg_first_realtime_usec;
            let metadata_last = metadata.msg_last_realtime_usec;
            if let Some(first) = metadata_first {
                self.first_realtime_usec = Some(
                    self.first_realtime_usec
                        .map_or(first, |current| current.min(first)),
                );
            }
            if let Some(last) = metadata_last {
                self.last_realtime_usec = Some(
                    self.last_realtime_usec
                        .map_or(last, |current| current.max(last)),
                );
            }
            if metadata_first.is_some() && metadata_last.is_some() {
                return;
            }
        }
        let Ok(reader) = FileReader::open_with_options(path, reader_options) else {
            return;
        };
        let header = reader.header();
        if header.head_entry_realtime != 0 {
            self.first_realtime_usec = Some(
                self.first_realtime_usec
                    .map_or(header.head_entry_realtime, |current| {
                        current.min(header.head_entry_realtime)
                    }),
            );
        }
        if header.tail_entry_realtime != 0 {
            self.last_realtime_usec = Some(
                self.last_realtime_usec
                    .map_or(header.tail_entry_realtime, |current| {
                        current.max(header.tail_entry_realtime)
                    }),
            );
        }
    }

    fn info(&self) -> String {
        let coverage = match (self.first_realtime_usec, self.last_realtime_usec) {
            (Some(first), Some(last)) if last > first && (last - first) >= 1_000_000 => {
                human_duration_seconds((last - first) / 1_000_000)
            }
            _ => "off".to_string(),
        };
        let last_entry = self
            .last_realtime_usec
            .and_then(|usec| DateTime::<Utc>::from_timestamp((usec / 1_000_000) as i64, 0))
            .map(|datetime| datetime.format("%Y-%m-%dT%H:%M:%SZ").to_string())
            .unwrap_or_else(|| "unknown".to_string());
        format!(
            "{} files, total size {}, covering {}, last entry at {}",
            self.files,
            human_binary_size(self.total_size),
            coverage,
            last_entry
        )
    }
}

fn push_source_option(target: &mut Vec<Value>, id: &str, summary: &JournalSourceSummary) {
    if summary.files == 0 {
        return;
    }
    target.push(json!({
        "id": id,
        "name": id,
        "info": summary.info(),
        "pill": human_binary_size(summary.total_size),
    }));
}

fn expand_located_row_payloads(
    located: &mut LocatedRow,
    reader_options: ReaderOptions,
) -> Result<()> {
    let mut reader = FileReader::open_with_options(&located.file_path, reader_options)?;
    // The search for a cursor can fail in a damaged file, so go to the offset of the entry first.
    // The cursor tells if the file still has the same entry there.
    let is_at_entry = located.row.entry_offset.is_some_and(|offset| {
        reader.move_to_entry(offset).is_ok()
            && matches!(reader.test_cursor(&located.row.cursor), Ok(true))
    });
    if !is_at_entry {
        reader.seek_cursor(&located.row.cursor)?;
    }
    if !reader.test_cursor(&located.row.cursor)? {
        return Err(SdkError::InvalidCursor(format!(
            "selected row cursor is no longer available: {}",
            located.row.cursor
        )));
    }
    let payloads = &mut located.row.payloads;
    payloads.clear();
    reader.visit_entry_payloads(|payload| {
        if let Some((field, value)) = split_payload(payload) {
            let length = field.len() + 1 + netdata_facet_value(value).len();
            payloads.push(payload[..length].to_vec());
        }
        Ok(())
    })
}

#[derive(Debug, Default)]
struct CombinedResult {
    rows: Vec<LocatedRow>,
    facets: BTreeMap<Vec<u8>, BTreeMap<Vec<u8>, u64>>,
    histogram: Option<ExplorerHistogram>,
    column_fields: BTreeSet<String>,
    stats: ExplorerStats,
    page_counters: Option<NetdataPageCounters>,
    matched_files: u64,
    matched_paths: Vec<PathBuf>,
    skipped_files: u64,
    file_errors: Vec<String>,
    file_reports: Vec<Value>,
    partial: bool,
    timed_out: bool,
    cancelled: bool,
    sampling_enabled: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct NetdataPageCounters {
    matched: u64,
    before: u64,
    after: u64,
}

#[derive(Clone, Copy)]
struct ProgressContext {
    current_file: usize,
    total_files: usize,
    started: Instant,
}

#[derive(Debug)]
enum NetdataPageHeap {
    Backward(BinaryHeap<Reverse<u64>>),
    Forward(BinaryHeap<u64>),
}

#[derive(Debug)]
struct NetdataPageWindow {
    direction: Direction,
    anchor_start_usec: Option<u64>,
    anchor_stop_usec: Option<u64>,
    limit: usize,
    heap: NetdataPageHeap,
    oldest_retained_usec: Option<u64>,
    newest_retained_usec: Option<u64>,
    matched: u64,
    skips_before: u64,
    skips_after: u64,
    shifts: u64,
}

impl NetdataPageWindow {
    fn for_request(request: &NetdataRequest) -> Self {
        let (anchor_start_usec, anchor_stop_usec) = if request.tail {
            (None, request.anchor)
        } else {
            (request.anchor, None)
        };
        let heap = match request.direction {
            Direction::Backward => NetdataPageHeap::Backward(BinaryHeap::new()),
            Direction::Forward => NetdataPageHeap::Forward(BinaryHeap::new()),
        };
        Self {
            direction: request.direction,
            anchor_start_usec,
            anchor_stop_usec,
            limit: request.limit,
            heap,
            oldest_retained_usec: None,
            newest_retained_usec: None,
            matched: 0,
            skips_before: 0,
            skips_after: 0,
            shifts: 0,
        }
    }

    fn candidate_to_keep(&self, realtime_usec: u64) -> bool {
        if self.limit == 0 {
            return false;
        }
        // Entries before the anchor count too while the page has room. Without them the scan spends
        // its sampling budget, and ends, before it gets to the page.
        if self.retained_len() < self.limit {
            return true;
        }
        self.entry_within_anchor_readonly(realtime_usec)
            && self
                .oldest_retained_usec
                .zip(self.newest_retained_usec)
                .is_some_and(|(oldest, newest)| realtime_usec >= oldest && realtime_usec <= newest)
    }

    fn observe(&mut self, realtime_usec: u64) {
        if !self.entry_within_anchor(realtime_usec) || self.limit == 0 {
            return;
        }
        self.matched = self.matched.saturating_add(1);
        match (&mut self.heap, self.direction) {
            (NetdataPageHeap::Backward(heap), Direction::Backward) => {
                if heap.len() < self.limit {
                    heap.push(Reverse(realtime_usec));
                    self.add_retained_bound(realtime_usec);
                    return;
                }
                let Some(Reverse(oldest)) = heap.peek().copied() else {
                    heap.push(Reverse(realtime_usec));
                    self.refresh_retained_bounds();
                    return;
                };
                if realtime_usec < oldest {
                    self.skips_after = self.skips_after.saturating_add(1);
                    return;
                }
                heap.pop();
                heap.push(Reverse(realtime_usec));
                self.refresh_retained_bounds();
                if realtime_usec > oldest {
                    self.shifts = self.shifts.saturating_add(1);
                }
            }
            (NetdataPageHeap::Forward(heap), Direction::Forward) => {
                if heap.len() < self.limit {
                    heap.push(realtime_usec);
                    self.add_retained_bound(realtime_usec);
                    return;
                }
                let Some(newest) = heap.peek().copied() else {
                    heap.push(realtime_usec);
                    self.refresh_retained_bounds();
                    return;
                };
                if realtime_usec > newest {
                    self.skips_before = self.skips_before.saturating_add(1);
                    return;
                }
                heap.pop();
                heap.push(realtime_usec);
                self.refresh_retained_bounds();
                if realtime_usec < newest {
                    self.shifts = self.shifts.saturating_add(1);
                }
            }
            _ => {}
        }
    }

    fn retained_len(&self) -> usize {
        match &self.heap {
            NetdataPageHeap::Backward(heap) => heap.len(),
            NetdataPageHeap::Forward(heap) => heap.len(),
        }
    }

    fn add_retained_bound(&mut self, realtime_usec: u64) {
        self.oldest_retained_usec = Some(
            self.oldest_retained_usec
                .map_or(realtime_usec, |current| current.min(realtime_usec)),
        );
        self.newest_retained_usec = Some(
            self.newest_retained_usec
                .map_or(realtime_usec, |current| current.max(realtime_usec)),
        );
    }

    fn refresh_retained_bounds(&mut self) {
        let (oldest, newest) = match &self.heap {
            NetdataPageHeap::Backward(heap) => heap
                .iter()
                .map(|Reverse(usec)| *usec)
                .fold((None, None), retained_bounds_fold),
            NetdataPageHeap::Forward(heap) => heap
                .iter()
                .copied()
                .fold((None, None), retained_bounds_fold),
        };
        self.oldest_retained_usec = oldest;
        self.newest_retained_usec = newest;
    }

    fn entry_within_anchor(&mut self, realtime_usec: u64) -> bool {
        match self.direction {
            Direction::Backward => {
                if self
                    .anchor_start_usec
                    .is_some_and(|anchor| realtime_usec >= anchor)
                {
                    self.skips_before = self.skips_before.saturating_add(1);
                    return false;
                }
                if self
                    .anchor_stop_usec
                    .is_some_and(|anchor| realtime_usec <= anchor)
                {
                    self.skips_after = self.skips_after.saturating_add(1);
                    return false;
                }
            }
            Direction::Forward => {
                if self
                    .anchor_start_usec
                    .is_some_and(|anchor| realtime_usec <= anchor)
                {
                    self.skips_after = self.skips_after.saturating_add(1);
                    return false;
                }
                if self
                    .anchor_stop_usec
                    .is_some_and(|anchor| realtime_usec >= anchor)
                {
                    self.skips_before = self.skips_before.saturating_add(1);
                    return false;
                }
            }
        }
        true
    }

    fn entry_within_anchor_readonly(&self, realtime_usec: u64) -> bool {
        match self.direction {
            Direction::Backward => {
                if self
                    .anchor_start_usec
                    .is_some_and(|anchor| realtime_usec >= anchor)
                {
                    return false;
                }
                if self
                    .anchor_stop_usec
                    .is_some_and(|anchor| realtime_usec <= anchor)
                {
                    return false;
                }
            }
            Direction::Forward => {
                if self
                    .anchor_start_usec
                    .is_some_and(|anchor| realtime_usec <= anchor)
                {
                    return false;
                }
                if self
                    .anchor_stop_usec
                    .is_some_and(|anchor| realtime_usec >= anchor)
                {
                    return false;
                }
            }
        }
        true
    }

    fn counters(&self) -> NetdataPageCounters {
        NetdataPageCounters {
            matched: self.matched,
            before: self.skips_before,
            after: self.skips_after.saturating_add(self.shifts),
        }
    }

    fn can_stop_delta_file(&self, realtime_usec: u64, slack_usec: u64) -> bool {
        if self.limit == 0 {
            return false;
        }
        match (&self.heap, self.direction) {
            (NetdataPageHeap::Backward(heap), Direction::Backward) => {
                if heap.len() < self.limit {
                    return false;
                }
                heap.peek().is_some_and(|Reverse(oldest)| {
                    realtime_usec < oldest.saturating_sub(slack_usec)
                })
            }
            (NetdataPageHeap::Forward(heap), Direction::Forward) => {
                if heap.len() < self.limit {
                    return false;
                }
                heap.peek()
                    .is_some_and(|newest| realtime_usec > newest.saturating_add(slack_usec))
            }
            _ => false,
        }
    }
}

fn retained_bounds_fold(
    (oldest, newest): (Option<u64>, Option<u64>),
    realtime_usec: u64,
) -> (Option<u64>, Option<u64>) {
    (
        Some(oldest.map_or(realtime_usec, |current| current.min(realtime_usec))),
        Some(newest.map_or(realtime_usec, |current| current.max(realtime_usec))),
    )
}

impl CombinedResult {
    fn merge(
        &mut self,
        path: &Path,
        result: ExplorerResult,
        direction: Direction,
        limit: usize,
    ) -> Result<()> {
        let ExplorerResult {
            rows,
            facets,
            histogram,
            stats,
            column_fields,
            ..
        } = result;

        if let Some(mut histogram) = histogram {
            if let Some(counts) = histogram.values.remove(b"".as_slice()) {
                histogram.add_counts(UNSET_VALUE.to_vec(), counts);
            }
            merge_histogram(&mut self.histogram, histogram)?;
        }

        if stats.entries_lost {
            self.partial = true;
            self.file_errors.push(format!(
                "{}: the list of entries is damaged and hides some of them",
                path.display()
            ));
        }
        self.merge_stats(stats);
        for row in rows {
            self.rows.push(LocatedRow {
                file_path: path.to_path_buf(),
                row,
            });
        }
        for field in column_fields {
            if let Ok(field) = String::from_utf8(field) {
                self.column_fields.insert(field);
            }
        }
        for (field, values) in facets {
            let target = self.facets.entry(field).or_default();
            for (value, count) in values {
                add_netdata_facet_count(target, &value, count);
            }
        }
        self.sort_and_limit(direction, limit);
        Ok(())
    }

    fn record_file_error(&mut self, path: &Path, err: &SdkError) {
        self.partial = true;
        self.file_errors.push(format!("{}: {err}", path.display()));
    }

    fn add_column_fields<I>(&mut self, fields: I)
    where
        I: IntoIterator<Item = String>,
    {
        self.column_fields.extend(fields);
    }

    fn sort_and_limit(&mut self, direction: Direction, limit: usize) {
        sort_rows(&mut self.rows, direction);
        retain_boundary_group(&mut self.rows, direction, limit);
        self.stats.rows_returned = self.rows.len() as u64;
    }

    fn expand_row_payloads(&mut self, reader_options: ReaderOptions) {
        if self.rows.is_empty() {
            self.stats.rows_returned = 0;
            return;
        }

        let mut rows = Vec::with_capacity(self.rows.len());
        for mut located in self.rows.drain(..) {
            if !located.row.payloads.is_empty() {
                rows.push(located);
                continue;
            }
            match expand_located_row_payloads(&mut located, reader_options) {
                Ok(()) => {
                    self.stats.returned_row_expansions =
                        self.stats.returned_row_expansions.saturating_add(1);
                    rows.push(located);
                }
                Err(err) => {
                    self.partial = true;
                    self.file_errors.push(format!(
                        "{} cursor {}: {err}",
                        located.file_path.display(),
                        located.row.cursor
                    ));
                }
            }
        }
        self.rows = rows;
        self.stats.rows_returned = self.rows.len() as u64;
    }

    fn merge_stats(&mut self, stats: ExplorerStats) {
        self.stats.entries_lost |= stats.entries_lost;
        self.stats.rows_examined = self.stats.rows_examined.saturating_add(stats.rows_examined);
        self.stats.damaged_entries = self
            .stats
            .damaged_entries
            .saturating_add(stats.damaged_entries);
        self.stats.rows_matched = self.stats.rows_matched.saturating_add(stats.rows_matched);
        self.stats.facet_rows_matched = self
            .stats
            .facet_rows_matched
            .saturating_add(stats.facet_rows_matched);
        self.stats.rows_returned = self.stats.rows_returned.saturating_add(stats.rows_returned);
        self.stats.rows_unsampled = self
            .stats
            .rows_unsampled
            .saturating_add(stats.rows_unsampled);
        self.stats.rows_estimated = self
            .stats
            .rows_estimated
            .saturating_add(stats.rows_estimated);
        self.stats.sampling_sampled = self
            .stats
            .sampling_sampled
            .saturating_add(stats.sampling_sampled);
        self.stats.sampling_unsampled = self
            .stats
            .sampling_unsampled
            .saturating_add(stats.sampling_unsampled);
        self.stats.sampling_estimated = self
            .stats
            .sampling_estimated
            .saturating_add(stats.sampling_estimated);
        if stats.last_realtime_usec > self.stats.last_realtime_usec {
            self.stats.last_realtime_usec = stats.last_realtime_usec;
        }
        if stats.max_source_realtime_delta_usec > self.stats.max_source_realtime_delta_usec {
            self.stats.max_source_realtime_delta_usec = stats.max_source_realtime_delta_usec;
        }
        self.stats.data_refs_seen = self
            .stats
            .data_refs_seen
            .saturating_add(stats.data_refs_seen);
        self.stats.data_refs_skipped = self
            .stats
            .data_refs_skipped
            .saturating_add(stats.data_refs_skipped);
        self.stats.data_payloads_loaded = self
            .stats
            .data_payloads_loaded
            .saturating_add(stats.data_payloads_loaded);
        self.stats.data_objects_classified = self
            .stats
            .data_objects_classified
            .saturating_add(stats.data_objects_classified);
        self.stats.data_cache_hits = self
            .stats
            .data_cache_hits
            .saturating_add(stats.data_cache_hits);
        self.stats.data_cache_misses = self
            .stats
            .data_cache_misses
            .saturating_add(stats.data_cache_misses);
        self.stats.payloads_decompressed = self
            .stats
            .payloads_decompressed
            .saturating_add(stats.payloads_decompressed);
        self.stats.fts_scans = self.stats.fts_scans.saturating_add(stats.fts_scans);
        self.stats.facet_updates = self.stats.facet_updates.saturating_add(stats.facet_updates);
        self.stats.histogram_updates = self
            .stats
            .histogram_updates
            .saturating_add(stats.histogram_updates);
        self.stats.returned_row_expansions = self
            .stats
            .returned_row_expansions
            .saturating_add(stats.returned_row_expansions);
        self.stats.early_stop_opportunities = self
            .stats
            .early_stop_opportunities
            .saturating_add(stats.early_stop_opportunities);
        self.stats.early_stops = self.stats.early_stops.saturating_add(stats.early_stops);
    }

    fn add_zero_count_facet_values_from_files(
        &mut self,
        fields: &[Vec<u8>],
        reader_options: ReaderOptions,
    ) {
        for path in &self.matched_paths {
            let Ok(mut reader) = FileReader::open_with_options(path, reader_options) else {
                continue;
            };
            for field in fields {
                let Ok(field_name) = std::str::from_utf8(field) else {
                    continue;
                };
                let mut values = Vec::new();
                let visited = reader.visit_unique_values(field_name, |value| {
                    values.push(netdata_facet_value(value).to_vec());
                    Ok(())
                });
                if visited.is_err() || values.is_empty() {
                    continue;
                }
                let target = self.facets.entry(field.clone()).or_default();
                for value in values {
                    add_netdata_facet_count(target, &value, 0);
                }
            }
        }
    }

    fn add_zero_count_selected_filter_values(&mut self, request: &NetdataRequest) {
        let mut report_fields: HashSet<Vec<u8>> = request.facets.iter().cloned().collect();
        if let Some(histogram) = &request.histogram {
            report_fields.insert(histogram.as_bytes().to_vec());
        }
        for filter in &request.filters {
            if !report_fields.contains(&filter.field) {
                continue;
            }
            let target = self.facets.entry(filter.field.clone()).or_default();
            for value in &filter.values {
                add_netdata_facet_count(target, value, 0);
            }
        }
    }
}

fn netdata_function_error(status: u64, message: &str) -> NetdataFunctionResponse {
    response_of(json!({
        "status": status,
        "errorMessage": message,
    }))
}

/// `value` is a JSON object.
fn response_of(value: Value) -> NetdataFunctionResponse {
    let Value::Object(members) = value else {
        unreachable!("a response is a JSON object");
    };
    NetdataFunctionResponse {
        members,
        histogram: None,
    }
}

fn query_message(
    timed_out: bool,
    unreadable_files: bool,
    scan_complete: bool,
    stats: &ExplorerStats,
) -> Value {
    let total = stats
        .sampling_sampled
        .saturating_add(stats.rows_unsampled)
        .saturating_add(stats.rows_estimated)
        .max(1);
    let real_percent = stats.sampling_sampled as f64 * 100.0 / total as f64;
    let unsampled_percent = stats.rows_unsampled as f64 * 100.0 / total as f64;
    let estimated_percent = stats.rows_estimated as f64 * 100.0 / total as f64;

    let mut title = String::new();
    let mut description = String::new();
    let mut status = "info";
    if stats.rows_unsampled != 0 || stats.rows_estimated != 0 {
        status = "notice";
    }
    if !scan_complete {
        title.push_str("Journals are still being scanned. ");
        description.push_str(
            "LIBRARY SCAN: The journal files are still being scanned, you are probably viewing incomplete data. ",
        );
        status = "warning";
    }
    if timed_out {
        title.push_str("Query timed-out, incomplete data. ");
        description.push_str(
            "QUERY TIMEOUT: The query timed out and may not include all the data of the selected window. ",
        );
        status = "warning";
    }
    if unreadable_files {
        title.push_str("Some journal files could not be read, incomplete data. ");
        description.push_str(
            "UNREADABLE FILES: Some journal files are damaged or could not be opened, so their data may be missing. ",
        );
        status = "warning";
    }
    if stats.rows_unsampled != 0 || stats.rows_estimated != 0 {
        title.push_str(&format!("{real_percent:.2}% real data"));
        description.push_str(&format!(
            "ACTUAL DATA: The filters counters reflect {real_percent:.2}% of the data. "
        ));
    }
    if stats.rows_unsampled != 0 {
        title.push_str(&format!(", {unsampled_percent:.2}% unsampled"));
        description.push_str(&format!(
            "UNSAMPLED DATA: {unsampled_percent:.2}% of the events exist and have been counted, but their values have not been evaluated, so they are not included in the filters counters. "
        ));
    }
    if stats.rows_estimated != 0 {
        title.push_str(&format!(", {estimated_percent:.2}% estimated"));
        description.push_str(&format!(
            "ESTIMATED DATA: The query selected a large amount of data, so to avoid delaying too much, the presented data are estimated by {estimated_percent:.2}%. "
        ));
    }

    json!({
        "title": title,
        "status": status,
        "description": description,
    })
}

fn merged_progress_stats(completed: &ExplorerStats, current: &ExplorerStats) -> ExplorerStats {
    let mut stats = completed.clone();
    stats.rows_examined = stats.rows_examined.saturating_add(current.rows_examined);
    stats.rows_matched = stats.rows_matched.saturating_add(current.rows_matched);
    stats.facet_rows_matched = stats
        .facet_rows_matched
        .saturating_add(current.facet_rows_matched);
    stats.rows_returned = stats.rows_returned.saturating_add(current.rows_returned);
    stats.rows_unsampled = stats.rows_unsampled.saturating_add(current.rows_unsampled);
    stats.rows_estimated = stats.rows_estimated.saturating_add(current.rows_estimated);
    stats.sampling_sampled = stats
        .sampling_sampled
        .saturating_add(current.sampling_sampled);
    stats.sampling_unsampled = stats
        .sampling_unsampled
        .saturating_add(current.sampling_unsampled);
    stats.sampling_estimated = stats
        .sampling_estimated
        .saturating_add(current.sampling_estimated);
    if current.last_realtime_usec > stats.last_realtime_usec {
        stats.last_realtime_usec = current.last_realtime_usec;
    }
    if current.max_source_realtime_delta_usec > stats.max_source_realtime_delta_usec {
        stats.max_source_realtime_delta_usec = current.max_source_realtime_delta_usec;
    }
    stats.data_refs_seen = stats.data_refs_seen.saturating_add(current.data_refs_seen);
    stats.data_refs_skipped = stats
        .data_refs_skipped
        .saturating_add(current.data_refs_skipped);
    stats.data_payloads_loaded = stats
        .data_payloads_loaded
        .saturating_add(current.data_payloads_loaded);
    stats.data_objects_classified = stats
        .data_objects_classified
        .saturating_add(current.data_objects_classified);
    stats.data_cache_hits = stats
        .data_cache_hits
        .saturating_add(current.data_cache_hits);
    stats.data_cache_misses = stats
        .data_cache_misses
        .saturating_add(current.data_cache_misses);
    stats.payloads_decompressed = stats
        .payloads_decompressed
        .saturating_add(current.payloads_decompressed);
    stats.fts_scans = stats.fts_scans.saturating_add(current.fts_scans);
    stats.facet_updates = stats.facet_updates.saturating_add(current.facet_updates);
    stats.histogram_updates = stats
        .histogram_updates
        .saturating_add(current.histogram_updates);
    stats.returned_row_expansions = stats
        .returned_row_expansions
        .saturating_add(current.returned_row_expansions);
    stats.early_stop_opportunities = stats
        .early_stop_opportunities
        .saturating_add(current.early_stop_opportunities);
    stats.early_stops = stats.early_stops.saturating_add(current.early_stops);
    stats
}

struct Columns {
    order: Vec<String>,
    map: Map<String, Value>,
}

struct QueryResponseArtifacts {
    reportable_facet_field_names: Vec<String>,
    columns: Columns,
    data: Vec<Value>,
    facets: Value,
    histogram: Option<HistogramChart>,
    message: Value,
    items: Value,
}

fn base_query_response(
    request: &NetdataRequest,
    combined: &CombinedResult,
    options: &NetdataFunctionRunOptions<'_>,
) -> NetdataFunctionResponse {
    response_of(json!({
        "_request": &request.echo,
        "versions": { "sources": sources_version(options) },
        "_journal_files": &combined.file_reports,
        "status": 200,
        "partial": combined.partial,
        "type": "table",
        "show_ids": true,
        "has_history": true,
        "pagination": {
            "enabled": true,
            "key": "anchor",
            "column": "timestamp",
            "units": "timestamp_usec",
        },
        "_stats": {
            "files_read": combined.matched_files,
            "files_skipped": combined.skipped_files,
            "file_errors": &combined.file_errors,
            "sdk_explorer": &combined.stats,
        },
        "expires": unix_now_seconds() + if request.data_only { 3600 } else { 0 },
    }))
}

fn response_items(request: &NetdataRequest, combined: &CombinedResult, returned: u64) -> Value {
    let unsampled = combined.stats.rows_unsampled;
    let estimated = combined.stats.rows_estimated;
    let fallback_rows_after_returned =
        response_fallback_rows_after_returned(&combined.stats, returned);
    let page_counters = combined
        .page_counters
        .unwrap_or_else(|| NetdataPageCounters {
            matched: combined.stats.rows_matched,
            before: 0,
            after: fallback_rows_after_returned,
        });
    json!({
        "evaluated": combined.stats.rows_examined.saturating_add(unsampled).saturating_add(estimated),
        "matched": page_counters.matched.saturating_add(unsampled).saturating_add(estimated),
        "unsampled": unsampled,
        "estimated": estimated,
        "returned": returned,
        "max_to_return": request.limit as u64,
        "before": page_counters.before,
        "after": page_counters.after,
    })
}

fn response_fallback_rows_after_returned(stats: &ExplorerStats, returned: u64) -> u64 {
    let source_rows = if stats.rows_unsampled != 0 || stats.rows_estimated != 0 {
        stats.rows_examined
    } else {
        stats.rows_matched
    };
    source_rows.saturating_sub(returned)
}

fn add_last_modified_if_needed(
    object: &mut Map<String, Value>,
    request: &NetdataRequest,
    combined: &CombinedResult,
) {
    if !request.data_only || request.tail {
        object.insert(
            "last_modified".to_string(),
            Value::from(combined.stats.last_realtime_usec),
        );
    }
}

fn add_sampling_if_needed(object: &mut Map<String, Value>, combined: &CombinedResult) {
    if combined.sampling_enabled {
        object.insert(
            "_sampling".to_string(),
            json!({
                "sampled": combined.stats.sampling_sampled,
                "unsampled": combined.stats.sampling_unsampled,
                "estimated": combined.stats.sampling_estimated,
            }),
        );
    }
}

fn response_analysis_keys(data_only: bool) -> (&'static str, &'static str, &'static str) {
    if data_only {
        ("facets_delta", "histogram_delta", "items_delta")
    } else {
        ("facets", "histogram", "items")
    }
}

fn merge_histogram(
    target: &mut Option<ExplorerHistogram>,
    source: ExplorerHistogram,
) -> Result<()> {
    let Some(target) = target else {
        *target = Some(source);
        return Ok(());
    };
    if target.field != source.field
        || target.buckets.len() != source.buckets.len()
        || target
            .buckets
            .iter()
            .zip(source.buckets.iter())
            .any(|(target_bucket, source_bucket)| {
                target_bucket.start_realtime_usec != source_bucket.start_realtime_usec
                    || target_bucket.end_realtime_usec != source_bucket.end_realtime_usec
            })
    {
        return Err(SdkError::Unsupported(
            "inconsistent Netdata histogram bucket shape",
        ));
    }
    for (value, counts) in source.values {
        target.add_counts(value, counts);
    }
    Ok(())
}

fn facet_group_is_reportable(values: &BTreeMap<Vec<u8>, u64>) -> bool {
    values
        .iter()
        .any(|(value, _count)| !value.is_empty() && value.as_slice() != UNSET_VALUE)
}

fn netdata_facet_value(value: &[u8]) -> &[u8] {
    cut_value(value, NETDATA_FACET_MAX_VALUE_LENGTH)
}

fn add_netdata_facet_count(target: &mut BTreeMap<Vec<u8>, u64>, value: &[u8], count: u64) {
    // An entry with an empty value counts as an entry without the field.
    let value = if value.is_empty() && count != 0 {
        UNSET_VALUE
    } else {
        value
    };
    *target
        .entry(netdata_facet_value(value).to_vec())
        .or_default() += count;
}

fn not_modified_before_scan_response(
    request: &NetdataRequest,
    selected: &SelectedJournalFiles,
) -> Option<NetdataFunctionResponse> {
    if request.if_modified_since_usec != 0 && !selected.files_are_newer {
        Some(netdata_function_error(
            304,
            "No new data since the previous call.",
        ))
    } else {
        None
    }
}

fn progress_context(file_index: usize, total_files: usize, started: Instant) -> ProgressContext {
    ProgressContext {
        current_file: file_index + 1,
        total_files,
        started,
    }
}

fn emit_netdata_progress(
    options: &mut NetdataFunctionRunOptions<'_>,
    progress: NetdataFunctionProgress,
) {
    if let Some(callback) = options.progress_callback.as_deref_mut() {
        callback(progress);
    }
}

fn emit_progress_for_combined(
    options: &mut NetdataFunctionRunOptions<'_>,
    combined: &CombinedResult,
    context: ProgressContext,
) {
    emit_netdata_progress(
        options,
        NetdataFunctionProgress {
            current_file: context.current_file,
            total_files: context.total_files,
            matched_files: combined.matched_files,
            skipped_files: combined.skipped_files,
            stats: combined.stats.clone(),
            elapsed: context.started.elapsed(),
        },
    );
}

fn emit_explorer_progress(
    options: &mut NetdataFunctionRunOptions<'_>,
    combined: &CombinedResult,
    progress: ExplorerProgress,
    context: ProgressContext,
) {
    let stats = merged_progress_stats(&combined.stats, &progress.stats);
    if let Some(callback) = options.progress_callback.as_deref_mut() {
        callback(NetdataFunctionProgress {
            current_file: context.current_file,
            total_files: context.total_files,
            matched_files: combined.matched_files,
            skipped_files: combined.skipped_files,
            stats,
            elapsed: context.started.elapsed(),
        });
    }
}

fn request_cancelled(options: &NetdataFunctionRunOptions<'_>) -> bool {
    options
        .cancellation_callback
        .is_some_and(|is_cancelled| is_cancelled())
}

fn file_report(
    file: &SelectedJournalFile,
    stats: &ExplorerStats,
    duration: Duration,
    sampling_enabled: bool,
) -> Value {
    let per_second = |count: u64| count as f64 / duration.as_secs_f64().max(1e-6);
    let mut report = json!({
        "_filename": file.path.display().to_string(),
        "_source_type": file.source_type,
        "_source": file.source_name.as_deref().unwrap_or_default(),
        "_last_modified_ut": file.order.file_last_modified_usec,
        "_msg_first_ut": file.order.msg_first_realtime_usec,
        "_msg_last_ut": file.order.msg_last_realtime_usec,
        "_journal_vs_realtime_delta_ut": file.order.journal_vs_realtime_delta_usec,
        "duration_ut": duration.as_micros() as u64,
        "rows_read": stats.rows_examined,
        "rows_useful": stats
            .rows_matched
            .saturating_sub(stats.rows_unsampled + stats.rows_estimated),
        "rows_per_second": per_second(stats.rows_examined),
    });
    if sampling_enabled {
        report["_sampling"] = json!({
            "sampled": stats.sampling_sampled,
            "unsampled": stats.sampling_unsampled,
            "estimated": stats.sampling_estimated,
        });
    }
    report
}

fn sources_version(options: &NetdataFunctionRunOptions<'_>) -> u64 {
    options
        .state
        .as_deref()
        .map_or(0, |state| state.sources_version())
}

/// The response of a scan that has nothing to show, for a reason that the client must know.
fn unusable_result_response(
    request: &NetdataRequest,
    combined: &CombinedResult,
) -> Option<NetdataFunctionResponse> {
    if combined.cancelled {
        return Some(netdata_function_error(499, "Request cancelled."));
    }
    if combined.matched_files == 0 && combined.partial && !combined.timed_out {
        return Some(netdata_function_error(
            500,
            "Failed to open systemd journal file.",
        ));
    }
    if request.if_modified_since_usec != 0
        && !combined.partial
        && combined.matched_files != 0
        && combined.stats.rows_matched == 0
    {
        return Some(netdata_function_error(
            304,
            "No additional useful data since the previous call.",
        ));
    }
    None
}

fn should_stop_before_file(
    combined: &mut CombinedResult,
    deadline: Option<&dyn Fn() -> Instant>,
    slowest_file: Duration,
    options: &NetdataFunctionRunOptions<'_>,
) -> bool {
    if request_cancelled(options) {
        combined.partial = true;
        combined.cancelled = true;
        return true;
    }
    // Leave time to build the response: do not start a file that may not finish.
    if deadline.is_some_and(|deadline| Instant::now() + slowest_file * 3 >= deadline()) {
        combined.partial = true;
        combined.timed_out = true;
        return true;
    }
    false
}

fn collect_column_fields_for_file(
    reader: &mut FileReader,
    request: &NetdataRequest,
    path: &Path,
    combined: &mut CombinedResult,
) {
    if request.data_only {
        return;
    }
    match reader.enumerate_fields_indexed() {
        Ok(fields) => combined.add_column_fields(fields),
        Err(err) => combined.file_errors.push(format!(
            "{}: FIELD index enumeration failed: {err}",
            path.display()
        )),
    }
}

struct ExploredFile {
    result: ExplorerResult,
    stop_reason: Option<ExplorerStopReason>,
    /// The scan ended here, but `result` has what was read before.
    error: Option<SdkError>,
}

fn delta_scan_can_stop(
    request: &NetdataRequest,
    page_window: &RefCell<NetdataPageWindow>,
    realtime_usec: u64,
    rows_matched: u64,
    realtime_delta_usec: u64,
) -> bool {
    let mut page_window = page_window.borrow_mut();
    page_window.observe(realtime_usec);
    // The counters of a tail request are about everything after its anchor, not only the page.
    request.data_only
        && request.delta
        && !(request.tail && request.anchor.is_some())
        && rows_matched % DATA_ONLY_CHECK_EVERY_ROWS == 0
        && page_window.can_stop_delta_file(realtime_usec, realtime_delta_usec)
}

#[allow(clippy::too_many_arguments)]
fn finish_explored_file(
    options: &mut NetdataFunctionRunOptions<'_>,
    request: &NetdataRequest,
    file: &SelectedJournalFile,
    query: &ExplorerQuery,
    result: ExplorerResult,
    stop_reason: Option<ExplorerStopReason>,
    combined: &mut CombinedResult,
    files: &[SelectedJournalFile],
    file_index: usize,
    progress: ProgressContext,
) -> Result<bool> {
    update_learned_realtime_delta(options, &file.path, &file.order, &result.stats);
    combined.merge(&file.path, result, query.direction, request.limit)?;
    emit_progress_for_combined(options, combined, progress);
    if request_cancelled(options) {
        combined.partial = true;
        combined.cancelled = true;
        return Ok(true);
    }
    if let Some(reason) = stop_reason {
        combined.partial = true;
        match reason {
            ExplorerStopReason::TimedOut => combined.timed_out = true,
            ExplorerStopReason::Cancelled => combined.cancelled = true,
        }
        return Ok(true);
    }
    Ok(request.data_only
        && !request.delta
        && !request.tail
        && combined.rows.len() >= request.limit
        && remaining_files_cannot_affect_data_page(combined, request, files, file_index + 1))
}

fn file_metadata(
    options: &NetdataFunctionRunOptions<'_>,
    path: &Path,
) -> Option<NetdataJournalFileMetadata> {
    options
        .state
        .as_deref()
        .and_then(|state| state.file_metadata(path))
}

fn update_learned_realtime_delta(
    options: &mut NetdataFunctionRunOptions<'_>,
    path: &Path,
    order: &JournalFileOrderInfo,
    stats: &ExplorerStats,
) {
    let learned_delta = stats.max_source_realtime_delta_usec;
    if learned_delta == 0 || learned_delta <= order.journal_vs_realtime_delta_usec {
        return;
    }
    let learned_delta = normalize_journal_vs_realtime_delta_usec(learned_delta);
    if learned_delta <= order.journal_vs_realtime_delta_usec {
        return;
    }
    if let Some(state) = options.state.as_deref_mut() {
        state.update_file_journal_vs_realtime_delta_usec(path, learned_delta);
    }
}

fn normalize_journal_vs_realtime_delta_usec(delta_usec: u64) -> u64 {
    delta_usec
        .max(NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC)
        .min(NETDATA_JOURNAL_VS_REALTIME_DELTA_MAX_USEC)
}

#[cfg(test)]
fn file_may_overlap_request(header: crate::FileHeader, request: &NetdataRequest) -> bool {
    if header.tail_entry_realtime == 0 {
        return true;
    }

    let first = header
        .head_entry_realtime
        .saturating_sub(NETDATA_JOURNAL_VS_REALTIME_DELTA_MAX_USEC);
    let last = header
        .tail_entry_realtime
        .saturating_add(NETDATA_JOURNAL_VS_REALTIME_DELTA_MAX_USEC);

    if request
        .after_realtime_usec
        .is_some_and(|after| last < after)
    {
        return false;
    }
    if request
        .before_realtime_usec
        .is_some_and(|before| first > before)
    {
        return false;
    }

    true
}

#[derive(Debug)]
struct SelectedJournalFile {
    path: PathBuf,
    source_type: u64,
    source_name: Option<String>,
    order: JournalFileOrderInfo,
}

#[derive(Debug, Default)]
struct SelectedJournalFiles {
    files: Vec<SelectedJournalFile>,
    files_are_newer: bool,
}

fn select_journal_files_for_request(
    paths: Vec<PathBuf>,
    request: &NetdataRequest,
    reader_options: ReaderOptions,
    options: &NetdataFunctionRunOptions<'_>,
) -> SelectedJournalFiles {
    let mut selected = Vec::new();
    for path in paths {
        let metadata = file_metadata(options, &path);
        let source_type = metadata
            .as_ref()
            .and_then(|metadata| metadata.source_type)
            .unwrap_or_else(|| journal_file_source_type(&path));
        let source_name = metadata
            .as_ref()
            .and_then(|metadata| metadata.source_name.clone())
            .or_else(|| journal_file_exact_source_name(&path));
        if !request.matches_source(source_type, source_name.as_deref()) {
            continue;
        }
        let order = journal_file_order_info(&path, reader_options, metadata.as_ref());
        if !journal_file_order_may_overlap_request(&order, request) {
            continue;
        }
        selected.push(SelectedJournalFile {
            path,
            source_type,
            source_name,
            order,
        });
    }
    selected.sort_by(|left, right| {
        compare_journal_file_order(&left.order, &right.order, request.direction)
            .then_with(|| left.path.cmp(&right.path))
    });
    let files_are_newer = selected
        .iter()
        .any(|file| file.order.msg_last_realtime_usec > request.if_modified_since_usec);
    SelectedJournalFiles {
        files: selected,
        files_are_newer,
    }
}

fn remaining_files_cannot_affect_data_page(
    combined: &CombinedResult,
    request: &NetdataRequest,
    files: &[SelectedJournalFile],
    next_file_index: usize,
) -> bool {
    let retained = combined.rows.iter().map(|row| row.row.realtime_usec);
    let page_end = match request.direction {
        Direction::Backward => retained.min(),
        Direction::Forward => retained.max(),
    };
    let Some(page_end) = page_end else {
        return next_file_index >= files.len();
    };
    // The files are in the order of their last entry, so in a forward scan any of the remaining
    // files may start before the page ends.
    files.iter().skip(next_file_index).all(|file| {
        let slack = file.order.journal_vs_realtime_delta_usec;
        match request.direction {
            Direction::Backward => {
                file.order.msg_last_realtime_usec < page_end.saturating_sub(slack)
            }
            Direction::Forward => {
                file.order.msg_first_realtime_usec > page_end.saturating_add(slack)
            }
        }
    })
}

fn journal_file_order_may_overlap_request(
    info: &JournalFileOrderInfo,
    request: &NetdataRequest,
) -> bool {
    if info.msg_last_realtime_usec == 0 {
        return true;
    }

    let first = info
        .msg_first_realtime_usec
        .saturating_sub(NETDATA_JOURNAL_VS_REALTIME_DELTA_MAX_USEC);
    let last = info
        .msg_last_realtime_usec
        .saturating_add(NETDATA_JOURNAL_VS_REALTIME_DELTA_MAX_USEC);

    if request
        .after_realtime_usec
        .is_some_and(|after| last < after)
    {
        return false;
    }
    if request
        .before_realtime_usec
        .is_some_and(|before| first > before)
    {
        return false;
    }

    true
}

fn boots_first_realtime(
    paths: &[PathBuf],
    reader_options: ReaderOptions,
    mut boot_ids: BTreeSet<Vec<u8>>,
    state: Option<&dyn NetdataFunctionState>,
) -> BTreeMap<Vec<u8>, u64> {
    let mut known = BTreeMap::new();
    if let Some(state) = state {
        boot_ids.retain(|boot_id| match state.boot_first_realtime_usec(boot_id) {
            Some(realtime) => {
                known.insert(boot_id.clone(), realtime);
                false
            }
            None => true,
        });
    }
    known.extend(collect_boot_first_realtime(
        paths,
        reader_options,
        &boot_ids,
    ));
    known
}

/// The time of the first entry in a file of each boot that is wanted.
pub fn file_boots_first_realtime(
    reader: &mut FileReader,
    is_wanted: impl Fn(&[u8]) -> bool,
) -> Vec<(Vec<u8>, u64)> {
    let mut boots = Vec::new();
    for boot_id in reader.query_unique("_BOOT_ID").unwrap_or_default() {
        if !is_wanted(&boot_id) {
            continue;
        }
        let mut match_payload = b"_BOOT_ID=".to_vec();
        match_payload.extend_from_slice(&boot_id);
        reader.flush_matches();
        reader.add_match(&match_payload);
        reader.seek_head();
        if reader.next().unwrap_or(false)
            && let Ok(realtime) = reader.get_realtime_usec()
        {
            boots.push((boot_id, realtime));
        }
    }
    reader.flush_matches();
    boots
}

fn collect_boot_first_realtime(
    paths: &[PathBuf],
    reader_options: ReaderOptions,
    needed_boot_ids: &BTreeSet<Vec<u8>>,
) -> BTreeMap<Vec<u8>, u64> {
    let mut out = BTreeMap::new();
    if needed_boot_ids.is_empty() {
        return out;
    }
    for path in paths {
        let Ok(mut reader) = FileReader::open_with_options(path, reader_options) else {
            continue;
        };
        for (boot_id, realtime) in
            file_boots_first_realtime(&mut reader, |boot_id| needed_boot_ids.contains(boot_id))
        {
            record_boot_first_realtime(&mut out, boot_id, realtime);
        }
    }
    out
}

fn response_boot_ids(
    column_order: &[String],
    rows: &[LocatedRow],
    facets: &BTreeMap<Vec<u8>, BTreeMap<Vec<u8>, u64>>,
    histogram: Option<&ExplorerHistogram>,
) -> BTreeSet<Vec<u8>> {
    let mut boot_ids = BTreeSet::new();
    let row_needs_boot_id = column_order.iter().any(|field| field == "_BOOT_ID");
    if row_needs_boot_id {
        for row in rows {
            if let Some(values) = row_fields(row).get("_BOOT_ID") {
                boot_ids.extend(values.iter().cloned());
            }
        }
    }
    if let Some(values) = facets.get(b"_BOOT_ID".as_slice()) {
        boot_ids.extend(
            values
                .keys()
                .filter(|value| !value.is_empty() && value.as_slice() != UNSET_VALUE)
                .cloned(),
        );
    }
    if let Some(histogram) = histogram.filter(|histogram| histogram.field == b"_BOOT_ID") {
        boot_ids.extend(
            histogram
                .values
                .keys()
                .filter(|value| !value.is_empty() && value.as_slice() != UNSET_VALUE)
                .cloned(),
        );
    }
    boot_ids
}

fn record_boot_first_realtime(
    target: &mut BTreeMap<Vec<u8>, u64>,
    boot_id: Vec<u8>,
    realtime_usec: u64,
) {
    let existing = target.entry(boot_id).or_insert(realtime_usec);
    if realtime_usec < *existing {
        *existing = realtime_usec;
    }
}

fn row_fields(row: &LocatedRow) -> BTreeMap<String, Vec<Vec<u8>>> {
    let mut fields = BTreeMap::new();
    for payload in &row.row.payloads {
        let Some((field, value)) = split_payload(payload) else {
            continue;
        };
        fields
            .entry(String::from_utf8_lossy(field).into_owned())
            .or_insert_with(Vec::new)
            .push(value.to_vec());
    }
    fields.insert(
        "ND_JOURNAL_FILE".to_string(),
        vec![row.file_path.display().to_string().into_bytes()],
    );
    if !fields.contains_key("ND_JOURNAL_PROCESS") {
        let process = dynamic_process_name(&fields);
        if !process.is_empty() {
            fields.insert("ND_JOURNAL_PROCESS".to_string(), vec![process.into_bytes()]);
        }
    }
    fields
}

fn dynamic_process_name(fields: &BTreeMap<String, Vec<Vec<u8>>>) -> String {
    let base = last_value(fields, "CONTAINER_NAME")
        .or_else(|| last_value(fields, "SYSLOG_IDENTIFIER"))
        .or_else(|| last_value(fields, "_COMM"))
        .map(|value| String::from_utf8_lossy(value).into_owned())
        .unwrap_or_default();
    if base.is_empty() {
        return "-".to_string();
    }
    match last_value(fields, "_PID") {
        Some(pid) if !pid.is_empty() => {
            let pid = String::from_utf8_lossy(pid);
            format!("{base}[{pid}]")
        }
        _ => base,
    }
}

/// The value that is shown and counted for a field that an entry has more than once.
/// An empty value is the same as no value.
fn last_value<'a>(fields: &'a BTreeMap<String, Vec<Vec<u8>>>, field: &str) -> Option<&'a [u8]> {
    fields
        .get(field)
        .and_then(|values| values.last())
        .map(Vec::as_slice)
        .filter(|value| !value.is_empty())
}

fn split_payload(payload: &[u8]) -> Option<(&[u8], &[u8])> {
    let split = payload.iter().position(|byte| *byte == b'=')?;
    Some((&payload[..split], &payload[split + 1..]))
}

/// Rows of one file that share a time are already in scan order, and the sort is stable.
fn sort_rows(rows: &mut [LocatedRow], direction: Direction) {
    rows.sort_by(|left, right| {
        let time = left.row.realtime_usec.cmp(&right.row.realtime_usec);
        match direction {
            Direction::Forward => time,
            Direction::Backward => time.reverse(),
        }
        .then_with(|| left.file_path.cmp(&right.file_path))
    });
}

fn retain_boundary_group(rows: &mut Vec<LocatedRow>, direction: Direction, limit: usize) {
    if limit == 0 || rows.is_empty() {
        if limit == 0 {
            rows.clear();
        }
        return;
    }
    if rows.len() <= limit {
        return;
    }
    let boundary_index = limit - 1;
    let boundary_timestamp = rows[boundary_index].row.realtime_usec;
    let keep_count = match direction {
        Direction::Backward => rows
            .iter()
            .position(|row| row.row.realtime_usec < boundary_timestamp)
            .unwrap_or(rows.len()),
        Direction::Forward => rows
            .iter()
            .rposition(|row| row.row.realtime_usec <= boundary_timestamp)
            .map(|index| index + 1)
            .unwrap_or(0),
    };
    rows.truncate(keep_count);
}

fn column_metadata(key: &str, index: usize) -> Value {
    let (visible, filter, full_width) = match key {
        "timestamp" => (true, "none", false),
        "rowOptions" => (false, "none", false),
        "_HOSTNAME" => (true, "facet", false),
        "ND_JOURNAL_PROCESS" | "MESSAGE" => (true, "none", key == "MESSAGE"),
        "ND_JOURNAL_FILE" | "_SOURCE_REALTIME_TIMESTAMP" => (false, "none", false),
        _ if systemd_column_is_facet(key) => (false, "facet", false),
        _ => (false, "none", false),
    };
    let column_type = if key == "timestamp" {
        "timestamp"
    } else if key == "rowOptions" {
        "none"
    } else {
        "string"
    };
    let visualization = if key == "rowOptions" {
        "rowOptions"
    } else {
        "value"
    };
    let mut metadata = json!({
        "index": index,
        "unique_key": key == "timestamp",
        "name": if key == "timestamp" { "Timestamp" } else { key },
        "visible": visible,
        "type": column_type,
        "visualization": visualization,
        "value_options": {
            "transform": if key == "timestamp" { "datetime_usec" } else { "none" },
            "decimal_points": 0,
            "default_value": if key == "timestamp" || key == "rowOptions" {
                Value::Null
            } else {
                Value::String("-".to_string())
            },
        },
        "sort": if key == "timestamp" { "descending" } else { "ascending" },
        "sortable": false,
        "sticky": false,
        "summary": "count",
        "filter": filter,
        "full_width": full_width,
        "wrap": key != "rowOptions",
        "default_expanded_filter": matches!(key, "PRIORITY" | "SYSLOG_FACILITY" | "MESSAGE_ID"),
    });
    if key == "rowOptions" {
        if let Some(object) = metadata.as_object_mut() {
            object.insert("dummy".to_string(), Value::Bool(true));
        }
    }
    metadata
}

fn systemd_column_is_facet(key: &str) -> bool {
    if key == "MESSAGE_ID" {
        return true;
    }
    if key.contains("MESSAGE") || key.contains("TIMESTAMP") || key.starts_with("__") {
        return false;
    }
    true
}

/// Orders the options of a facet by value, as numbers when all of them are. Message ids, boot
/// ids and facility numbers say nothing to a reader, so they are ordered by the text shown for them.
fn sort_facet_options(field: &str, options: &mut [Value]) {
    let by = match field {
        "MESSAGE_ID" | "_BOOT_ID" | "SYSLOG_FACILITY" => "name",
        _ => "id",
    };
    let text = |option: &Value| option[by].as_str().unwrap_or_default().to_string();
    let is_number = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    if options.iter().all(|option| is_number(&text(option))) {
        options.sort_by_cached_key(|option| {
            let digits = text(option).trim_start_matches('0').to_string();
            (digits.len(), digits)
        });
    } else {
        options.sort_by_cached_key(|option| {
            let text = text(option);
            (netdata_reorder_key(&text), text)
        });
    }
}

fn parse_fts_query_patterns(query: &str) -> (Vec<ExplorerFtsPattern>, Vec<Vec<u8>>, Vec<Vec<u8>>) {
    let bytes = query.as_bytes();
    let mut index = 0usize;
    let mut terms = Vec::new();
    let mut positives = Vec::new();
    let mut negatives = Vec::new();

    while let Some((pattern, negative)) = next_fts_pattern(bytes, &mut index) {
        push_fts_pattern(
            pattern,
            negative,
            &mut terms,
            &mut positives,
            &mut negatives,
        );
    }

    (terms, positives, negatives)
}

fn next_fts_pattern(bytes: &[u8], index: &mut usize) -> Option<(Vec<u8>, bool)> {
    while *index < bytes.len() {
        skip_fts_separators(bytes, index);
        let negative = consume_fts_negative_marker(bytes, index);
        let pattern = read_fts_pattern(bytes, index);
        if !pattern.is_empty() {
            return Some((pattern, negative));
        }
    }
    None
}

fn skip_fts_separators(bytes: &[u8], index: &mut usize) {
    while *index < bytes.len() && bytes[*index] == b'|' {
        *index += 1;
    }
}

fn consume_fts_negative_marker(bytes: &[u8], index: &mut usize) -> bool {
    if bytes.get(*index) == Some(&b'!') {
        *index += 1;
        true
    } else {
        false
    }
}

fn read_fts_pattern(bytes: &[u8], index: &mut usize) -> Vec<u8> {
    let mut pattern = Vec::new();
    let mut escaped = false;
    while *index < bytes.len() {
        let byte = bytes[*index];
        *index += 1;
        if byte == b'\\' && !escaped {
            escaped = true;
            continue;
        }
        if byte == b'|' && !escaped {
            break;
        }
        pattern.push(byte);
        escaped = false;
    }
    pattern
}

fn push_fts_pattern(
    pattern: Vec<u8>,
    negative: bool,
    terms: &mut Vec<ExplorerFtsPattern>,
    positives: &mut Vec<Vec<u8>>,
    negatives: &mut Vec<Vec<u8>>,
) {
    terms.push(ExplorerFtsPattern::substring(pattern.clone(), negative));
    if negative {
        negatives.push(pattern);
    } else {
        positives.push(pattern);
    }
}

fn parse_filters(value: Option<&Value>) -> Vec<ExplorerFilter> {
    let Some(Value::Object(selections)) = value else {
        return Vec::new();
    };
    let mut filters = Vec::new();
    for (field, values) in selections {
        if matches!(field.as_str(), "query" | "source" | "__logs_sources") {
            continue;
        }
        let Some(values) = parse_string_array(Some(values)) else {
            continue;
        };
        filters.push(ExplorerFilter::new(
            field.as_bytes().to_vec(),
            values
                .into_iter()
                .map(|value| normalize_filter_value(field, &value)),
        ));
    }
    filters
}

#[derive(Debug, Clone)]
struct SourceSelection {
    source_type: u64,
    exact_sources: Vec<String>,
}

fn parse_source_selection(value: Option<&Value>) -> SourceSelection {
    let mut selection = SourceSelection {
        source_type: SOURCE_TYPE_ALL,
        exact_sources: Vec::new(),
    };
    let Some(Value::Object(selections)) = value else {
        return selection;
    };
    let Some(values) = parse_string_array(selections.get("__logs_sources")) else {
        return selection;
    };
    selection.source_type = 0;
    for value in values {
        match source_type_for_name(&value) {
            Some(source_type) => selection.source_type |= source_type,
            None => selection.exact_sources.push(value),
        }
    }
    selection
}

/// Matches a source name that may have `*` in place of any text, such as `remote-*`.
fn wildcard_matches(pattern: &str, text: &str) -> bool {
    let Some((prefix, rest)) = pattern.split_once('*') else {
        return pattern == text;
    };
    let Some(mut text) = text.strip_prefix(prefix) else {
        return false;
    };
    let mut parts: Vec<&str> = rest.split('*').collect();
    let suffix = parts.pop().unwrap_or_default();
    for part in parts {
        let Some(position) = text.find(part) else {
            return false;
        };
        text = &text[position + part.len()..];
    }
    text.ends_with(suffix)
}

fn source_type_for_name(value: &str) -> Option<u64> {
    match value {
        "all" => Some(SOURCE_TYPE_ALL),
        "all-local-logs" => Some(SOURCE_TYPE_LOCAL_ALL),
        "all-remote-systems" => Some(SOURCE_TYPE_REMOTE_ALL),
        "all-local-system-logs" => Some(SOURCE_TYPE_LOCAL_SYSTEM),
        "all-local-user-logs" => Some(SOURCE_TYPE_LOCAL_USER),
        "all-local-namespaces" => Some(SOURCE_TYPE_LOCAL_NAMESPACE),
        "all-uncategorized" => Some(SOURCE_TYPE_LOCAL_OTHER),
        _ => None,
    }
}

/// The type bits of a journal file and the name of its source, when it has one.
pub fn journal_file_source(path: &Path) -> (u64, Option<String>) {
    (
        journal_file_source_type(path),
        journal_file_exact_source_name(path),
    )
}

/// Names of sources go through the parameters of the Function, so only some characters may be in
/// them, and they are short.
pub fn journal_source_name(prefix: &str, name: &str) -> String {
    const MAX_BYTES: usize = 63;
    let mut out = String::from(prefix);
    for c in name.chars() {
        let allowed = !c.is_ascii() || c.is_ascii_alphanumeric() || "#()-./:;<>[]_{}~".contains(c);
        let c = if allowed { c } else { '_' };
        if out.len() + c.len_utf8() > MAX_BYTES {
            break;
        }
        out.push(c);
    }
    out
}

fn journal_file_source_type(path: &Path) -> u64 {
    let text = path.to_string_lossy();
    // Names are bytes; classify them as bytes so non-UTF-8 names match too.
    let name = path
        .file_name()
        .map(|name| name.as_encoded_bytes())
        .unwrap_or_default();
    if text.contains("/remote/") {
        return SOURCE_TYPE_ALL | SOURCE_TYPE_REMOTE_ALL;
    }
    if local_namespace_source_name(path).is_some() {
        return SOURCE_TYPE_ALL | SOURCE_TYPE_LOCAL_ALL | SOURCE_TYPE_LOCAL_NAMESPACE;
    }
    if name.starts_with(b"system") {
        return SOURCE_TYPE_ALL | SOURCE_TYPE_LOCAL_ALL | SOURCE_TYPE_LOCAL_SYSTEM;
    }
    if name.starts_with(b"user") {
        return SOURCE_TYPE_ALL | SOURCE_TYPE_LOCAL_ALL | SOURCE_TYPE_LOCAL_USER;
    }
    SOURCE_TYPE_ALL | SOURCE_TYPE_LOCAL_ALL | SOURCE_TYPE_LOCAL_OTHER
}

fn local_namespace_source_name(path: &Path) -> Option<String> {
    let parent = path.parent()?.file_name()?.to_string_lossy();
    let (_, namespace) = parent.rsplit_once('.')?;
    (!namespace.is_empty()).then(|| journal_source_name("namespace-", namespace))
}

fn journal_file_exact_source_name(path: &Path) -> Option<String> {
    let text = path.to_string_lossy();
    if text.contains("/remote/") {
        let name = path.file_name()?.to_string_lossy();
        let name = name.as_ref();
        let source = name
            .split_once('@')
            .map(|(prefix, _)| prefix)
            .unwrap_or_else(|| {
                name.strip_suffix(".journal~.zst")
                    .or_else(|| name.strip_suffix(".journal.zst"))
                    .or_else(|| name.strip_suffix(".journal~"))
                    .or_else(|| name.strip_suffix(".journal"))
                    .unwrap_or(name)
            });
        return source
            .strip_prefix("remote-")
            .map(|name| journal_source_name("remote-", name));
    }
    local_namespace_source_name(path)
}

fn normalize_filter_value(field: &str, value: &str) -> Vec<u8> {
    if field == "PRIORITY" {
        if let Some(priority) = priority_name_to_number(value) {
            return priority.as_bytes().to_vec();
        }
    }
    value.as_bytes().to_vec()
}

fn parse_string_array(value: Option<&Value>) -> Option<Vec<String>> {
    let Value::Array(items) = value? else {
        return None;
    };
    Some(
        items
            .iter()
            .filter_map(Value::as_str)
            .map(ToOwned::to_owned)
            .collect(),
    )
}

fn request_direction(object: &Map<String, Value>) -> Direction {
    match get_str(object, "direction").unwrap_or("backward") {
        "forward" | "forwards" | "next" => Direction::Forward,
        _ => Direction::Backward,
    }
}

fn request_delta(data_only: bool, object: &Map<String, Value>) -> bool {
    data_only && get_bool(object, "delta").unwrap_or(false)
}

fn request_tail(data_only: bool, if_modified_since_usec: u64, object: &Map<String, Value>) -> bool {
    data_only && if_modified_since_usec != 0 && get_bool(object, "tail").unwrap_or(false)
}

fn request_anchor_and_direction(
    object: &Map<String, Value>,
    tail: bool,
    direction: Direction,
    after_realtime_usec: Option<u64>,
    before_realtime_usec: Option<u64>,
) -> (Option<u64>, Direction) {
    let anchor = get_u64(object, "anchor")
        .filter(|anchor| *anchor != 0)
        .map(normalize_timestamp_to_usec);
    let outside_window = anchor.is_some_and(|anchor| {
        after_realtime_usec.is_some_and(|after| anchor < after)
            || before_realtime_usec.is_some_and(|before| anchor > before)
    });
    if tail && anchor.is_some() {
        (anchor, Direction::Backward)
    } else if outside_window {
        (None, Direction::Backward)
    } else {
        (anchor, direction)
    }
}

fn request_limit(object: &Map<String, Value>) -> usize {
    get_u64(object, "last")
        .filter(|value| *value != 0)
        .map(|value| value as usize)
        .unwrap_or(DEFAULT_ITEMS_TO_RETURN)
}

/// The requested or default facets, and the fields that have a selection.
fn request_facets(
    requested_facets: &Option<Vec<String>>,
    filters: &[ExplorerFilter],
    config: &NetdataFunctionConfig,
) -> Vec<Vec<u8>> {
    let mut seen = HashSet::new();
    requested_facets
        .as_ref()
        .unwrap_or(&config.default_facets)
        .iter()
        .map(|facet| facet.as_bytes())
        .chain(filters.iter().map(|filter| filter.field.as_slice()))
        .filter(|facet| seen.insert(*facet))
        .map(<[u8]>::to_vec)
        .collect()
}

fn request_histogram(object: &Map<String, Value>) -> Option<String> {
    get_str(object, "histogram")
        .filter(|histogram| !histogram.is_empty())
        .map(ToOwned::to_owned)
}

fn request_histogram_or_default(
    requested_histogram: &Option<String>,
    config: &NetdataFunctionConfig,
) -> Option<String> {
    requested_histogram
        .clone()
        .or_else(|| config.default_histogram.clone())
}

fn request_query(object: &Map<String, Value>) -> Option<String> {
    get_str(object, "query")
        .filter(|query| !query.is_empty())
        .map(ToOwned::to_owned)
}

/// Checks the members of a request and converts numbers and booleans that came as text. A member of
/// a wrong type is an error, because ignoring it would answer another question than the one asked.
fn typed_request_members(
    object: &Map<String, Value>,
) -> std::result::Result<Map<String, Value>, String> {
    let mut members = object.clone();
    for (key, value) in &mut members {
        let converted = match key.as_str() {
            "info" | "delta" | "tail" | "slice" | "data_only" => boolean_member(value),
            "after" | "before" => integer_member::<i64>(value),
            "sampling" | "if_modified_since" | "anchor" | "last" => integer_member::<u64>(value),
            "direction" | "query" | "histogram" => text_member(value),
            "facets" => {
                require_strings(value, "member 'facets'", "facets array")?;
                continue;
            }
            "selections" => {
                let selections = value
                    .as_object()
                    .ok_or("member 'selections' is not an object")?;
                for (field, values) in selections.iter().filter(|(field, _)| *field != "query") {
                    let name = format!("selection '{field}'");
                    require_strings(values, &name, &format!("{name} array"))?;
                }
                continue;
            }
            _ => continue,
        };
        *value = converted.ok_or_else(|| format!("invalid value {value} for '{key}'"))?;
    }
    Ok(members)
}

fn require_strings(value: &Value, name: &str, array: &str) -> std::result::Result<(), String> {
    let items = value
        .as_array()
        .ok_or_else(|| format!("{name} is not an array"))?;
    match items.iter().position(|item| !item.is_string()) {
        Some(index) => Err(format!("{array} item {index} is not a string")),
        None => Ok(()),
    }
}

fn boolean_member(value: &Value) -> Option<Value> {
    let value = match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64()? != 0.0,
        Value::String(value) => match value.to_ascii_lowercase().as_str() {
            "true" | "yes" | "on" => true,
            "false" | "no" | "off" => false,
            _ => return None,
        },
        _ => return None,
    };
    Some(Value::from(value))
}

fn integer_member<T>(value: &Value) -> Option<Value>
where
    T: TryFrom<i128> + Into<Value>,
{
    let value = match value {
        Value::Null => 0,
        Value::Bool(value) => i128::from(*value),
        Value::Number(value) => match (value.as_i64(), value.as_u64(), value.as_f64()) {
            (Some(value), _, _) => i128::from(value),
            (_, Some(value), _) => i128::from(value),
            (_, _, value) => value? as i128,
        },
        Value::String(value) => value.trim_start().parse().ok()?,
        _ => return None,
    };
    T::try_from(value).ok().map(Into::into)
}

fn text_member(value: &Value) -> Option<Value> {
    match value {
        Value::Null => Some(Value::from("")),
        Value::String(_) => Some(value.clone()),
        Value::Bool(_) | Value::Number(_) => Some(Value::from(value.to_string())),
        _ => None,
    }
}

fn get_bool(object: &Map<String, Value>, key: &str) -> Option<bool> {
    object.get(key).and_then(Value::as_bool)
}

fn get_i64(object: &Map<String, Value>, key: &str) -> Option<i64> {
    object.get(key).and_then(Value::as_i64)
}

fn get_u64(object: &Map<String, Value>, key: &str) -> Option<u64> {
    object.get(key).and_then(Value::as_u64)
}

fn get_str<'a>(object: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    object.get(key).and_then(Value::as_str)
}

fn normalize_time_window(
    now_seconds: i64,
    after: Option<i64>,
    before: Option<i64>,
) -> (Option<u64>, Option<u64>) {
    let mut after = after.unwrap_or(0);
    let mut before = before.unwrap_or(0);

    if after == 0 && before == 0 {
        before = now_seconds;
        after = before.saturating_sub(DEFAULT_TIME_WINDOW_SECONDS);
    } else {
        (after, before) = relative_window_to_absolute(now_seconds, after, before);
    }

    if after > before {
        std::mem::swap(&mut after, &mut before);
    }
    if after == before {
        after = before.saturating_sub(DEFAULT_TIME_WINDOW_SECONDS);
    }

    (
        Some(normalize_timestamp_to_usec_with_rounding(
            after.max(0) as u64,
            false,
        )),
        Some(normalize_timestamp_to_usec_with_rounding(
            before.max(0) as u64,
            true,
        )),
    )
}

fn relative_window_to_absolute(now_seconds: i64, after: i64, before: i64) -> (i64, i64) {
    let mut after = after;
    let mut before = before;

    if before.unsigned_abs() <= API_RELATIVE_TIME_MAX_SECONDS as u64 {
        if before > 0 {
            before = -before;
        }
        before = now_seconds.saturating_add(before);
    }

    if after.unsigned_abs() <= API_RELATIVE_TIME_MAX_SECONDS as u64 {
        if after > 0 {
            after = -after;
        }
        if after == 0 {
            after = -NETDATA_MISSING_AFTER_RELATIVE_SECONDS;
        }
        after = before.saturating_add(after).saturating_add(1);
    }

    if after > before {
        std::mem::swap(&mut after, &mut before);
    }

    if before > now_seconds {
        let delta = before.saturating_sub(now_seconds);
        before = before.saturating_sub(delta);
        after = after.saturating_sub(delta);
    }

    (after, before)
}

struct RequestEchoInput<'a> {
    info: bool,
    after_realtime_usec: Option<u64>,
    before_realtime_usec: Option<u64>,
    if_modified_since_usec: u64,
    anchor: Option<u64>,
    direction: Direction,
    limit: usize,
    slice: bool,
    data_only: bool,
    delta: bool,
    tail: bool,
    sampling: u64,
    source_type: u64,
    requested_facets: Option<&'a [String]>,
    selections: Option<&'a Value>,
    histogram: Option<&'a str>,
    query: Option<&'a str>,
}

fn normalized_request_echo(input: &RequestEchoInput<'_>) -> Value {
    let mut out = json!({
        "info": input.info,
        "slice": input.slice,
        "data_only": input.data_only,
        "delta": input.delta,
        "tail": input.tail,
        "sampling": input.sampling,
        "source_type": input.source_type,
        "after": input.after_realtime_usec.unwrap_or(0) / 1_000_000,
        "before": input.before_realtime_usec.unwrap_or(0) / 1_000_000,
        "if_modified_since": input.if_modified_since_usec,
        "anchor": input.anchor.unwrap_or(0),
        "direction": match input.direction {
            Direction::Forward => "forward",
            Direction::Backward => "backward",
        },
        "last": input.limit,
        "query": input.query,
        "histogram": input.histogram,
    });
    if let Some(facets) = input.requested_facets {
        if let Some(object) = out.as_object_mut() {
            object.insert(
                "facets".to_string(),
                facets
                    .iter()
                    .map(|field| Value::String(field.clone()))
                    .collect(),
            );
        }
    }
    if let Some(Value::Object(selections)) = input.selections {
        let mut selections = selections.clone();
        if let Some(Value::Array(sources)) = selections.get_mut("__logs_sources") {
            for source in sources {
                *source = Value::Null;
            }
        }
        if let Some(object) = out.as_object_mut() {
            object.insert("selections".to_string(), Value::Object(selections));
        }
    }
    out
}

fn normalize_timestamp_to_usec(value: u64) -> u64 {
    normalize_timestamp_to_usec_with_rounding(value, false)
}

fn normalize_timestamp_to_usec_with_rounding(value: u64, end_of_second: bool) -> u64 {
    if value >= MIN_MICROSECOND_TIMESTAMP as u64 {
        value
    } else if end_of_second {
        value.saturating_mul(1_000_000).saturating_add(999_999)
    } else {
        value.saturating_mul(1_000_000)
    }
}

fn unix_now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or_default()
}

fn human_binary_size(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{}{}", bytes, UNITS[unit])
    } else if value.fract() == 0.0 {
        format!("{value:.0}{}", UNITS[unit])
    } else {
        let mut formatted = format!("{value:.2}");
        while formatted.contains('.') && formatted.ends_with('0') {
            formatted.pop();
        }
        if formatted.ends_with('.') {
            formatted.pop();
        }
        format!("{formatted}{}", UNITS[unit])
    }
}

fn human_duration_seconds(seconds: u64) -> String {
    let years = seconds / (365 * 86_400);
    let seconds = seconds % (365 * 86_400);
    let months = seconds / (30 * 86_400);
    let seconds = seconds % (30 * 86_400);
    let days = seconds / 86_400;
    let seconds = seconds % 86_400;
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let seconds = seconds % 60;
    let mut parts = Vec::new();
    if years != 0 {
        parts.push(format!("{years}y"));
    }
    if months != 0 {
        parts.push(format!("{months}mo"));
    }
    if days != 0 {
        parts.push(format!("{days}d"));
    }
    if hours != 0 {
        parts.push(format!("{hours}h"));
    }
    if minutes != 0 {
        parts.push(format!("{minutes}m"));
    }
    if seconds != 0 || parts.is_empty() {
        parts.push(format!("{seconds}s"));
    }
    parts.join(" ")
}

#[derive(Debug, Default)]
struct JournalFileCollection {
    files: Vec<PathBuf>,
    skipped: u64,
    errors: Vec<String>,
}

fn collect_journal_files(path: &Path) -> Result<JournalFileCollection> {
    if !path.is_dir() {
        return Err(SdkError::InvalidPath(format!(
            "not a directory: {}",
            path.display()
        )));
    }
    let mut collection = JournalFileCollection::default();
    let mut pending = VecDeque::from([(path.to_path_buf(), 0usize)]);
    let mut visited = HashSet::new();
    while let Some((directory, depth)) = pending.pop_front() {
        let visited_key = std::fs::canonicalize(&directory).unwrap_or_else(|_| directory.clone());
        if visited.contains(&visited_key) {
            continue;
        }
        if visited.len() >= NETDATA_MAX_DIRECTORY_SCAN_COUNT {
            collection.skipped = collection.skipped.saturating_add(1);
            collection.errors.push(format!(
                "{}: directory scan limit reached",
                directory.display()
            ));
            continue;
        }
        visited.insert(visited_key);
        let entries = match std::fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(err) if directory == path => return Err(err.into()),
            Err(err) => {
                collection.skipped = collection.skipped.saturating_add(1);
                collection
                    .errors
                    .push(format!("{}: {err}", directory.display()));
                continue;
            }
        };
        for entry in entries.flatten() {
            let entry_path = entry.path();
            if entry_path.is_file() && is_journal_file_name(&entry_path) {
                collection.files.push(entry_path);
            } else if depth < NETDATA_MAX_DIRECTORY_SCAN_DEPTH && entry_path.is_dir() {
                pending.push_back((entry_path, depth + 1));
            }
        }
    }
    collection.files.sort();
    dedup_journal_files_by_canonical_path(&mut collection.files);
    Ok(collection)
}

fn dedup_journal_files_by_canonical_path(files: &mut Vec<PathBuf>) {
    let mut seen = HashSet::new();
    files.retain(|path| {
        let key = std::fs::canonicalize(path).unwrap_or_else(|_| path.clone());
        seen.insert(key)
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct JournalFileOrderInfo {
    msg_first_realtime_usec: u64,
    msg_last_realtime_usec: u64,
    file_last_modified_usec: u64,
    journal_vs_realtime_delta_usec: u64,
}

fn journal_file_order_info(
    path: &Path,
    reader_options: ReaderOptions,
    metadata: Option<&NetdataJournalFileMetadata>,
) -> JournalFileOrderInfo {
    let file_last_modified_usec = std::fs::metadata(path)
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_micros().min(u128::from(u64::MAX)) as u64)
        .unwrap_or_default();
    let file_last_modified_usec = metadata
        .and_then(|metadata| metadata.file_last_modified_usec)
        .unwrap_or(file_last_modified_usec);
    let journal_vs_realtime_delta_usec = metadata
        .and_then(|metadata| metadata.journal_vs_realtime_delta_usec)
        .map(normalize_journal_vs_realtime_delta_usec)
        .unwrap_or(NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC);

    if let Some((Some(first), Some(last))) = metadata.map(|metadata| {
        (
            metadata.msg_first_realtime_usec,
            metadata.msg_last_realtime_usec,
        )
    }) {
        return JournalFileOrderInfo {
            msg_first_realtime_usec: first,
            msg_last_realtime_usec: last,
            file_last_modified_usec,
            journal_vs_realtime_delta_usec,
        };
    }

    let Ok(reader) = FileReader::open_with_options(path, reader_options) else {
        return JournalFileOrderInfo {
            msg_first_realtime_usec: 0,
            msg_last_realtime_usec: file_last_modified_usec,
            file_last_modified_usec,
            journal_vs_realtime_delta_usec,
        };
    };
    let header = reader.header();
    let msg_first_realtime_usec = metadata
        .and_then(|metadata| metadata.msg_first_realtime_usec)
        .unwrap_or(header.head_entry_realtime);
    let msg_last_realtime_usec = metadata
        .and_then(|metadata| metadata.msg_last_realtime_usec)
        .unwrap_or_else(|| {
            if header.tail_entry_realtime == 0 {
                file_last_modified_usec
            } else {
                header.tail_entry_realtime
            }
        });
    JournalFileOrderInfo {
        msg_first_realtime_usec,
        msg_last_realtime_usec,
        file_last_modified_usec,
        journal_vs_realtime_delta_usec,
    }
}

fn compare_journal_file_order(
    left: &JournalFileOrderInfo,
    right: &JournalFileOrderInfo,
    direction: Direction,
) -> Ordering {
    let backward = right
        .msg_last_realtime_usec
        .cmp(&left.msg_last_realtime_usec)
        .then_with(|| {
            right
                .file_last_modified_usec
                .cmp(&left.file_last_modified_usec)
        })
        .then_with(|| {
            right
                .msg_first_realtime_usec
                .cmp(&left.msg_first_realtime_usec)
        });
    match direction {
        Direction::Backward => backward,
        Direction::Forward => backward.reverse(),
    }
}

fn push_unique_many(target: &mut Vec<String>, values: &[String]) {
    for value in values {
        push_unique(target, value);
    }
}

fn string_fields(fields: &[Vec<u8>]) -> Vec<String> {
    fields
        .iter()
        .filter_map(|field| String::from_utf8(field.clone()).ok())
        .collect()
}

fn push_unique(target: &mut Vec<String>, value: impl AsRef<str>) {
    let value = value.as_ref();
    if !target.iter().any(|existing| existing == value) {
        target.push(value.to_string());
    }
}

/// Fields in the order the dashboard lists them: by name, without the leading underscores.
fn display_order(fields: &[String]) -> BTreeMap<String, usize> {
    let mut sorted = fields.to_vec();
    sorted.sort_by_cached_key(|field| netdata_reorder_key(field));
    sorted
        .into_iter()
        .enumerate()
        .map(|(index, field)| (field, index + 1))
        .collect()
}

fn netdata_reorder_key(value: &str) -> String {
    value
        .trim_start_matches(|character: char| character.is_ascii_punctuation())
        .to_ascii_lowercase()
}

fn histogram_update_every_seconds(histogram: &ExplorerHistogram) -> u64 {
    histogram
        .buckets
        .first()
        .map(|bucket| {
            bucket
                .end_realtime_usec
                .saturating_sub(bucket.start_realtime_usec)
                .checked_div(1_000_000)
                .unwrap_or(1)
                .max(1)
        })
        .unwrap_or(1)
}

enum TimestampPrecision {
    Seconds,
    Micros,
}

fn format_realtime_usec(timestamp: u64, precision: TimestampPrecision) -> String {
    let seconds = (timestamp / 1_000_000) as i64;
    let micros = (timestamp % 1_000_000) as u32;
    DateTime::<Utc>::from_timestamp(seconds, micros.saturating_mul(1000))
        .map(|datetime| match precision {
            TimestampPrecision::Seconds => datetime.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            TimestampPrecision::Micros => datetime.format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string(),
        })
        .unwrap_or_else(|| timestamp.to_string())
}

fn priority_name(raw: &str) -> Option<&'static str> {
    match parse_priority(raw)? {
        0 => Some("panic"),
        1 => Some("alert"),
        2 => Some("critical"),
        3 => Some("error"),
        4 => Some("warning"),
        5 => Some("notice"),
        6 => Some("info"),
        7 => Some("debug"),
        _ => None,
    }
}

fn priority_name_to_number(value: &str) -> Option<&'static str> {
    match value {
        "panic" | "emergency" | "emerg" => Some("0"),
        "alert" => Some("1"),
        "critical" | "crit" => Some("2"),
        "error" | "err" => Some("3"),
        "warning" | "warn" => Some("4"),
        "notice" => Some("5"),
        "info" => Some("6"),
        "debug" => Some("7"),
        _ => None,
    }
}

fn parse_priority(raw: &str) -> Option<u8> {
    raw.parse::<u8>().ok()
}

fn priority_to_row_severity(raw: &[u8]) -> &'static str {
    let raw = String::from_utf8_lossy(raw);
    match parse_priority(&raw) {
        Some(priority) if priority <= 3 => "critical",
        Some(4) => "warning",
        Some(5) => "notice",
        Some(priority) if priority >= 7 => "debug",
        _ => "normal",
    }
}

fn syslog_facility_name(raw: &str) -> Option<&'static str> {
    match raw.parse::<u8>().ok()? {
        0 => Some("kern"),
        1 => Some("user"),
        2 => Some("mail"),
        3 => Some("daemon"),
        4 => Some("auth"),
        5 => Some("syslog"),
        6 => Some("lpr"),
        7 => Some("news"),
        8 => Some("uucp"),
        9 => Some("cron"),
        10 => Some("authpriv"),
        11 => Some("ftp"),
        16 => Some("local0"),
        17 => Some("local1"),
        18 => Some("local2"),
        19 => Some("local3"),
        20 => Some("local4"),
        21 => Some("local5"),
        22 => Some("local6"),
        23 => Some("local7"),
        _ => None,
    }
}

const ERRNO_NAMES: &[(u32, &str)] = &[
    (1, "EPERM"),
    (2, "ENOENT"),
    (3, "ESRCH"),
    (4, "EINTR"),
    (5, "EIO"),
    (6, "ENXIO"),
    (7, "E2BIG"),
    (8, "ENOEXEC"),
    (9, "EBADF"),
    (10, "ECHILD"),
    (11, "EAGAIN"),
    (12, "ENOMEM"),
    (13, "EACCES"),
    (14, "EFAULT"),
    (15, "ENOTBLK"),
    (16, "EBUSY"),
    (17, "EEXIST"),
    (18, "EXDEV"),
    (19, "ENODEV"),
    (20, "ENOTDIR"),
    (21, "EISDIR"),
    (22, "EINVAL"),
    (23, "ENFILE"),
    (24, "EMFILE"),
    (25, "ENOTTY"),
    (26, "ETXTBSY"),
    (27, "EFBIG"),
    (28, "ENOSPC"),
    (29, "ESPIPE"),
    (30, "EROFS"),
    (31, "EMLINK"),
    (32, "EPIPE"),
    (33, "EDOM"),
    (34, "ERANGE"),
    (35, "EDEADLK"),
    (36, "ENAMETOOLONG"),
    (37, "ENOLCK"),
    (38, "ENOSYS"),
    (39, "ENOTEMPTY"),
    (40, "ELOOP"),
    (42, "ENOMSG"),
    (43, "EIDRM"),
    (44, "ECHRNG"),
    (45, "EL2NSYNC"),
    (46, "EL3HLT"),
    (47, "EL3RST"),
    (48, "ELNRNG"),
    (49, "EUNATCH"),
    (50, "ENOCSI"),
    (51, "EL2HLT"),
    (52, "EBADE"),
    (53, "EBADR"),
    (54, "EXFULL"),
    (55, "ENOANO"),
    (56, "EBADRQC"),
    (57, "EBADSLT"),
    (59, "EBFONT"),
    (60, "ENOSTR"),
    (61, "ENODATA"),
    (62, "ETIME"),
    (63, "ENOSR"),
    (64, "ENONET"),
    (65, "ENOPKG"),
    (66, "EREMOTE"),
    (67, "ENOLINK"),
    (68, "EADV"),
    (69, "ESRMNT"),
    (70, "ECOMM"),
    (71, "EPROTO"),
    (72, "EMULTIHOP"),
    (73, "EDOTDOT"),
    (74, "EBADMSG"),
    (75, "EOVERFLOW"),
    (76, "ENOTUNIQ"),
    (77, "EBADFD"),
    (78, "EREMCHG"),
    (79, "ELIBACC"),
    (80, "ELIBBAD"),
    (81, "ELIBSCN"),
    (82, "ELIBMAX"),
    (83, "ELIBEXEC"),
    (84, "EILSEQ"),
    (85, "ERESTART"),
    (86, "ESTRPIPE"),
    (87, "EUSERS"),
    (88, "ENOTSOCK"),
    (89, "EDESTADDRREQ"),
    (90, "EMSGSIZE"),
    (91, "EPROTOTYPE"),
    (92, "ENOPROTOOPT"),
    (93, "EPROTONOSUPPORT"),
    (94, "ESOCKTNOSUPPORT"),
    (95, "ENOTSUP"),
    (96, "EPFNOSUPPORT"),
    (97, "EAFNOSUPPORT"),
    (98, "EADDRINUSE"),
    (99, "EADDRNOTAVAIL"),
    (100, "ENETDOWN"),
    (101, "ENETUNREACH"),
    (102, "ENETRESET"),
    (103, "ECONNABORTED"),
    (104, "ECONNRESET"),
    (105, "ENOBUFS"),
    (106, "EISCONN"),
    (107, "ENOTCONN"),
    (108, "ESHUTDOWN"),
    (109, "ETOOMANYREFS"),
    (110, "ETIMEDOUT"),
    (111, "ECONNREFUSED"),
    (112, "EHOSTDOWN"),
    (113, "EHOSTUNREACH"),
    (114, "EALREADY"),
    (115, "EINPROGRESS"),
    (116, "ESTALE"),
    (117, "EUCLEAN"),
    (118, "ENOTNAM"),
    (119, "ENAVAIL"),
    (120, "EISNAM"),
    (121, "EREMOTEIO"),
    (122, "EDQUOT"),
    (123, "ENOMEDIUM"),
    (124, "EMEDIUMTYPE"),
    (125, "ECANCELED"),
    (126, "ENOKEY"),
    (127, "EKEYEXPIRED"),
    (128, "EKEYREVOKED"),
    (129, "EKEYREJECTED"),
    (130, "EOWNERDEAD"),
    (131, "ENOTRECOVERABLE"),
    (132, "ERFKILL"),
    (133, "EHWPOISON"),
];

fn errno_name(raw: &str) -> Option<String> {
    let errno = raw.parse::<u32>().ok()?;
    let name = ERRNO_NAMES
        .iter()
        .find_map(|(candidate, name)| (*candidate == errno).then_some(*name))?;
    Some(format!("{errno} ({name})"))
}

fn cap_effective_display(raw: &str) -> String {
    if !raw.bytes().next().is_some_and(|byte| byte.is_ascii_digit()) {
        return raw.to_string();
    }
    let Ok(value) = u64::from_str_radix(raw, 16) else {
        return raw.to_string();
    };
    if value == 0 {
        return raw.to_string();
    }
    const CAPABILITIES: &[&str] = &[
        "CHOWN",
        "DAC_OVERRIDE",
        "DAC_READ_SEARCH",
        "FOWNER",
        "FSETID",
        "KILL",
        "SETGID",
        "SETUID",
        "SETPCAP",
        "LINUX_IMMUTABLE",
        "NET_BIND_SERVICE",
        "NET_BROADCAST",
        "NET_ADMIN",
        "NET_RAW",
        "IPC_LOCK",
        "IPC_OWNER",
        "SYS_MODULE",
        "SYS_RAWIO",
        "SYS_CHROOT",
        "SYS_PTRACE",
        "SYS_PACCT",
        "SYS_ADMIN",
        "SYS_BOOT",
        "SYS_NICE",
        "SYS_RESOURCE",
        "SYS_TIME",
        "SYS_TTY_CONFIG",
        "MKNOD",
        "LEASE",
        "AUDIT_WRITE",
        "AUDIT_CONTROL",
        "SETFCAP",
        "MAC_OVERRIDE",
        "MAC_ADMIN",
        "SYSLOG",
        "WAKE_ALARM",
        "BLOCK_SUSPEND",
        "AUDIT_READ",
        "PERFMON",
        "BPF",
        "CHECKPOINT_RESTORE",
    ];
    let names: Vec<&str> = CAPABILITIES
        .iter()
        .enumerate()
        .filter_map(|(index, name)| ((value & (1u64 << index)) != 0).then_some(*name))
        .collect();
    if names.is_empty() {
        raw.to_string()
    } else {
        format!("{raw} ({})", names.join(" | "))
    }
}

fn systemd_field_display_value(
    context: &DisplayContext,
    scope: DisplayScope,
    field: &str,
    value: &[u8],
    resolve_user_group_names: bool,
) -> Value {
    let raw = String::from_utf8_lossy(value);
    match field {
        "PRIORITY" => Value::String(priority_name(&raw).unwrap_or(&raw).to_string()),
        "SYSLOG_FACILITY" => Value::String(syslog_facility_name(&raw).unwrap_or(&raw).to_string()),
        "ERRNO" => Value::String(errno_name(&raw).unwrap_or_else(|| raw.to_string())),
        "MESSAGE_ID" => Value::String(match (message_id_name(&raw), scope) {
            (Some(name), DisplayScope::Data) => format!("{raw} ({name})"),
            (Some(name), DisplayScope::Facet | DisplayScope::Histogram) => name.to_string(),
            (None, _) => raw.into_owned(),
        }),
        "_BOOT_ID" => Value::String(match (context.boot_first_realtime.get(value), scope) {
            (Some(timestamp), DisplayScope::Data) => format!(
                "{} ({})  ",
                raw,
                format_realtime_usec(*timestamp, TimestampPrecision::Seconds)
            ),
            (Some(timestamp), DisplayScope::Facet | DisplayScope::Histogram) => {
                format_realtime_usec(*timestamp, TimestampPrecision::Seconds)
            }
            (None, _) => raw.into_owned(),
        }),
        "_UID"
        | "_SYSTEMD_OWNER_UID"
        | "OBJECT_SYSTEMD_OWNER_UID"
        | "OBJECT_UID"
        | "_AUDIT_LOGINUID"
        | "OBJECT_AUDIT_LOGINUID" => {
            if resolve_user_group_names {
                Value::String(cached_uid_display(context, raw.as_ref()))
            } else {
                Value::String(raw.into_owned())
            }
        }
        "_GID" | "OBJECT_GID" => {
            if resolve_user_group_names {
                Value::String(cached_gid_display(context, raw.as_ref()))
            } else {
                Value::String(raw.into_owned())
            }
        }
        "_CAP_EFFECTIVE" => Value::String(cap_effective_display(&raw)),
        "_SOURCE_REALTIME_TIMESTAMP" => Value::String(match raw.parse::<u64>() {
            Ok(timestamp) if timestamp != 0 => {
                format!(
                    "{} ({})",
                    raw,
                    format_realtime_usec(timestamp, TimestampPrecision::Micros)
                )
            }
            _ => raw.into_owned(),
        }),
        _ => Value::String(raw.into_owned()),
    }
}

fn known_name(names: &BTreeMap<u32, String>, raw: &str) -> Option<String> {
    names.get(&raw.parse().ok()?).cloned()
}

fn cached_uid_display(context: &DisplayContext, raw: &str) -> String {
    if let Some(value) = context.uid_display_cache.borrow().get(raw) {
        return value.clone();
    }
    let value = known_name(&context.user_names, raw)
        .or_else(|| resolve_uid_name(raw))
        .unwrap_or_else(|| raw.to_string());
    context
        .uid_display_cache
        .borrow_mut()
        .insert(raw.to_string(), value.clone());
    value
}

fn cached_gid_display(context: &DisplayContext, raw: &str) -> String {
    if let Some(value) = context.gid_display_cache.borrow().get(raw) {
        return value.clone();
    }
    let value = known_name(&context.group_names, raw)
        .or_else(|| resolve_gid_name(raw))
        .unwrap_or_else(|| raw.to_string());
    context
        .gid_display_cache
        .borrow_mut()
        .insert(raw.to_string(), value.clone());
    value
}

#[cfg(unix)]
fn resolve_uid_name(raw: &str) -> Option<String> {
    let uid = raw.parse::<libc::uid_t>().ok()?;
    let mut pwd = std::mem::MaybeUninit::<libc::passwd>::uninit();
    let mut result = std::ptr::null_mut();
    let mut buffer = vec![0 as libc::c_char; 16_384];
    let rc = unsafe {
        libc::getpwuid_r(
            uid,
            pwd.as_mut_ptr(),
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut result,
        )
    };
    if rc != 0 || result.is_null() {
        return None;
    }
    let pwd = unsafe { pwd.assume_init() };
    Some(
        unsafe { CStr::from_ptr(pwd.pw_name) }
            .to_string_lossy()
            .into_owned(),
    )
}

#[cfg(not(unix))]
fn resolve_uid_name(_raw: &str) -> Option<String> {
    None
}

#[cfg(unix)]
fn resolve_gid_name(raw: &str) -> Option<String> {
    let gid = raw.parse::<libc::gid_t>().ok()?;
    let mut grp = std::mem::MaybeUninit::<libc::group>::uninit();
    let mut result = std::ptr::null_mut();
    let mut buffer = vec![0 as libc::c_char; 16_384];
    let rc = unsafe {
        libc::getgrgid_r(
            gid,
            grp.as_mut_ptr(),
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut result,
        )
    };
    if rc != 0 || result.is_null() {
        return None;
    }
    let grp = unsafe { grp.assume_init() };
    Some(
        unsafe { CStr::from_ptr(grp.gr_name) }
            .to_string_lossy()
            .into_owned(),
    )
}

#[cfg(not(unix))]
fn resolve_gid_name(_raw: &str) -> Option<String> {
    None
}

const MESSAGE_ID_NAMES: &[(&str, &str)] = &[
    ("f77379a8490b408bbe5f6940505a777b", "Journal started"),
    ("d93fb3c9c24d451a97cea615ce59c00b", "Journal stopped"),
    (
        "a596d6fe7bfa4994828e72309e95d61e",
        "Journal messages suppressed",
    ),
    (
        "e9bf28e6e834481bb6f48f548ad13606",
        "Journal messages missed",
    ),
    (
        "ec387f577b844b8fa948f33cad9a75e6",
        "Journal disk space usage",
    ),
    ("fc2e22bc6ee647b6b90729ab34a250b1", "Coredump"),
    ("5aadd8e954dc4b1a8c954d63fd9e1137", "Coredump truncated"),
    ("1f4e0a44a88649939aaea34fc6da8c95", "Backtrace"),
    ("8d45620c1a4348dbb17410da57c60c66", "User Session created"),
    (
        "3354939424b4456d9802ca8333ed424a",
        "User Session terminated",
    ),
    ("fcbefc5da23d428093f97c82a9290f7b", "Seat started"),
    ("e7852bfe46784ed0accde04bc864c2d5", "Seat removed"),
    (
        "24d8d4452573402496068381a6312df2",
        "VM or container started",
    ),
    (
        "58432bd3bace477cb514b56381b8a758",
        "VM or container stopped",
    ),
    ("c7a787079b354eaaa9e77b371893cd27", "Time change"),
    ("45f82f4aef7a4bbf942ce861d1f20990", "Timezone change"),
    (
        "50876a9db00f4c40bde1a2ad381c3a1b",
        "System configuration issues",
    ),
    (
        "b07a249cd024414a82dd00cd181378ff",
        "System start-up completed",
    ),
    (
        "eed00a68ffd84e31882105fd973abdd1",
        "User start-up completed",
    ),
    ("6bbd95ee977941e497c48be27c254128", "Sleep start"),
    ("8811e6df2a8e40f58a94cea26f8ebf14", "Sleep stop"),
    (
        "98268866d1d54a499c4e98921d93bc40",
        "System shutdown initiated",
    ),
    (
        "c14aaf76ec284a5fa1f105f88dfb061c",
        "System factory reset initiated",
    ),
    ("d9ec5e95e4b646aaaea2fd05214edbda", "Container init crashed"),
    (
        "3ed0163e868a4417ab8b9e210407a96c",
        "System reboot failed after crash",
    ),
    ("645c735537634ae0a32b15a7c6cba7d4", "Init execution froze"),
    (
        "5addb3a06a734d3396b794bf98fb2d01",
        "Init crashed no coredump",
    ),
    ("5c9e98de4ab94c6a9d04d0ad793bd903", "Init crashed no fork"),
    (
        "5e6f1f5e4db64a0eaee3368249d20b94",
        "Init crashed unknown signal",
    ),
    (
        "83f84b35ee264f74a3896a9717af34cb",
        "Init crashed systemd signal",
    ),
    (
        "3a73a98baf5b4b199929e3226c0be783",
        "Init crashed process signal",
    ),
    (
        "2ed18d4f78ca47f0a9bc25271c26adb4",
        "Init crashed waitpid failed",
    ),
    (
        "56b1cd96f24246c5b607666fda952356",
        "Init crashed coredump failed",
    ),
    ("4ac7566d4d7548f4981f629a28f0f829", "Init crashed coredump"),
    (
        "38e8b1e039ad469291b18b44c553a5b7",
        "Crash shell failed to fork",
    ),
    (
        "872729b47dbe473eb768ccecd477beda",
        "Crash shell failed to execute",
    ),
    ("658a67adc1c940b3b3316e7e8628834a", "Selinux failed"),
    ("e6f456bd92004d9580160b2207555186", "Battery low warning"),
    (
        "267437d33fdd41099ad76221cc24a335",
        "Battery low powering off",
    ),
    (
        "79e05b67bc4545d1922fe47107ee60c5",
        "Manager mainloop failed",
    ),
    ("dbb136b10ef4457ba47a795d62f108c9", "Manager no xdgdir path"),
    (
        "ed158c2df8884fa584eead2d902c1032",
        "Init failed to drop capability bounding set of usermode",
    ),
    (
        "42695b500df048298bee37159caa9f2e",
        "Init failed to drop capability bounding set",
    ),
    (
        "bfc2430724ab44499735b4f94cca9295",
        "User manager can't disable new privileges",
    ),
    (
        "59288af523be43a28d494e41e26e4510",
        "Manager failed to start default target",
    ),
    (
        "689b4fcc97b4486ea5da92db69c9e314",
        "Manager failed to isolate default target",
    ),
    (
        "5ed836f1766f4a8a9fc5da45aae23b29",
        "Manager failed to collect passed file descriptors",
    ),
    (
        "6a40fbfbd2ba4b8db02fb40c9cd090d7",
        "Init failed to fix up environment variables",
    ),
    (
        "0e54470984ac419689743d957a119e2e",
        "Manager failed to allocate",
    ),
    (
        "d67fa9f847aa4b048a2ae33535331adb",
        "Manager failed to write Smack",
    ),
    (
        "af55a6f75b544431b72649f36ff6d62c",
        "System shutdown critical error",
    ),
    (
        "d18e0339efb24a068d9c1060221048c2",
        "Init failed to fork off valgrind",
    ),
    ("7d4958e842da4a758f6c1cdc7b36dcc5", "Unit starting"),
    ("39f53479d3a045ac8e11786248231fbf", "Unit started"),
    ("be02cf6855d2428ba40df7e9d022f03d", "Unit failed"),
    ("de5b426a63be47a7b6ac3eaac82e2f6f", "Unit stopping"),
    ("9d1aaa27d60140bd96365438aad20286", "Unit stopped"),
    ("d34d037fff1847e6ae669a370e694725", "Unit reloading"),
    ("7b05ebc668384222baa8881179cfda54", "Unit reloaded"),
    ("5eb03494b6584870a536b337290809b3", "Unit restart scheduled"),
    ("ae8f7b866b0347b9af31fe1c80b127c0", "Unit resources"),
    ("7ad2d189f7e94e70a38c781354912448", "Unit success"),
    ("0e4284a0caca4bfc81c0bb6786972673", "Unit skipped"),
    ("d9b373ed55a64feb8242e02dbe79a49c", "Unit failure result"),
    (
        "641257651c1b4ec9a8624d7a40a9e1e7",
        "Process execution failed",
    ),
    ("98e322203f7a4ed290d09fe03c09fe15", "Unit process exited"),
    ("0027229ca0644181a76c4e92458afa2e", "Syslog forward missed"),
    (
        "1dee0369c7fc4736b7099b38ecb46ee7",
        "Mount point is not empty",
    ),
    ("d989611b15e44c9dbf31e3c81256e4ed", "Unit oomd kill"),
    ("fe6faa94e7774663a0da52717891d8ef", "Unit out of memory"),
    ("b72ea4a2881545a0b50e200e55b9b06f", "Lid opened"),
    ("b72ea4a2881545a0b50e200e55b9b070", "Lid closed"),
    ("f5f416b862074b28927a48c3ba7d51ff", "System docked"),
    ("51e171bd585248568110144c517cca53", "System undocked"),
    ("b72ea4a2881545a0b50e200e55b9b071", "Power key"),
    ("3e0117101eb243c1b9a50db3494ab10b", "Power key long press"),
    ("9fa9d2c012134ec385451ffe316f97d0", "Reboot key"),
    ("f1c59a58c9d943668965c337caec5975", "Reboot key long press"),
    ("b72ea4a2881545a0b50e200e55b9b072", "Suspend key"),
    ("bfdaf6d312ab4007bc1fe40a15df78e8", "Suspend key long press"),
    ("b72ea4a2881545a0b50e200e55b9b073", "Hibernate key"),
    (
        "167836df6f7f428e98147227b2dc8945",
        "Hibernate key long press",
    ),
    ("c772d24e9a884cbeb9ea12625c306c01", "Invalid configuration"),
    (
        "1675d7f172174098b1108bf8c7dc8f5d",
        "DNSSEC validation failed",
    ),
    (
        "4d4408cfd0d144859184d1e65d7c8a65",
        "DNSSEC trust anchor revoked",
    ),
    ("36db2dfa5a9045e1bd4af5f93e1cf057", "DNSSEC turned off"),
    ("b61fdac612e94b9182285b998843061f", "Username unsafe"),
    (
        "1b3bb94037f04bbf81028e135a12d293",
        "Mount point path not suitable",
    ),
    (
        "010190138f494e29a0ef6669749531aa",
        "Device path not suitable",
    ),
    ("b480325f9c394a7b802c231e51a2752c", "Nobody user unsuitable"),
    (
        "1c0454c1bd2241e0ac6fefb4bc631433",
        "Systemd udev settle deprecated",
    ),
    ("7c8a41f37b764941a0e1780b1be2f037", "Time initial sync"),
    ("7db73c8af0d94eeb822ae04323fe6ab6", "Time initial bump"),
    ("9e7066279dc8403da79ce4b1a69064b2", "Shutdown scheduled"),
    ("249f6fb9e6e2428c96f3f0875681ffa3", "Shutdown canceled"),
    ("3f7d5ef3e54f4302b4f0b143bb270cab", "TPM PCR Extended"),
    ("f9b0be465ad540d0850ad32172d57c21", "Memory Trimmed"),
    ("a8fa8dacdb1d443e9503b8be367a6adb", "SysV Service Found"),
    (
        "187c62eb1e7f463bb530394f52cb090f",
        "Portable Service attached",
    ),
    (
        "76c5c754d628490d8ecba4c9d042112b",
        "Portable Service detached",
    ),
    (
        "9cf56b8baf9546cf9478783a8de42113",
        "systemd-networkd sysctl changed by foreign process",
    ),
    (
        "ad7089f928ac4f7ea00c07457d47ba8a",
        "SRK into TPM authorization failure",
    ),
    (
        "b2bcbaf5edf948e093ce50bbea0e81ec",
        "Secure Attention Key (SAK) was pressed",
    ),
    ("7fc63312330b479bb32e598d47cef1a8", "dbus activate no unit"),
    (
        "ee9799dab1e24d81b7bee7759a543e1b",
        "dbus activate masked unit",
    ),
    ("a0fa58cafd6f4f0c8d003d16ccf9e797", "dbus broker exited"),
    ("c8c6cde1c488439aba371a664353d9d8", "dbus dirwatch"),
    ("8af3357071af4153af414daae07d38e7", "dbus dispatch stats"),
    ("199d4300277f495f84ba4028c984214c", "dbus no sopeergroup"),
    (
        "b209c0d9d1764ab38d13b8e00d1784d6",
        "dbus protocol violation",
    ),
    ("6fa70fa776044fa28be7a21daf42a108", "dbus receive failed"),
    (
        "0ce0fa61d1a9433dabd67417f6b8e535",
        "dbus service failed open",
    ),
    ("24dc708d9e6a4226a3efe2033bb744de", "dbus service invalid"),
    ("f15d2347662d483ea9bcd8aa1a691d28", "dbus sighup"),
    (
        "0ce153587afa4095832d233c17a88001",
        "Gnome SM startup succeeded",
    ),
    (
        "10dd2dc188b54a5e98970f56499d1f73",
        "Gnome SM unrecoverable failure",
    ),
    ("f3ea493c22934e26811cd62abe8e203a", "Gnome shell started"),
    ("c7b39b1e006b464599465e105b361485", "Flatpak cache"),
    ("75ba3deb0af041a9a46272ff85d9e73e", "Flathub pulls"),
    ("f02bce89a54e4efab3a94a797d26204a", "Flathub pull errors"),
    ("dd11929c788e48bdbb6276fb5f26b08a", "Boltd starting"),
    ("1e6061a9fbd44501b3ccc368119f2b69", "Netdata startup"),
    (
        "ed4cdb8f1beb4ad3b57cb3cae2d162fa",
        "Netdata connection from child",
    ),
    (
        "6e2e3839067648968b646045dbf28d66",
        "Netdata connection to parent",
    ),
    (
        "9ce0cb58ab8b44df82c4bf1ad9ee22de",
        "Netdata alert transition",
    ),
    (
        "6db0018e83e34320ae2a659d78019fb7",
        "Netdata alert notification",
    ),
    ("23e93dfccbf64e11aac858b9410d8a82", "Netdata fatal message"),
    (
        "8ddaf5ba33a74078b609250db1e951f3",
        "Sensor state transition",
    ),
    (
        "ec87a56120d5431bace51e2fb8bba243",
        "Netdata log flood protection",
    ),
    (
        "acb33cb95778476baac702eb7e4e151d",
        "Netdata Cloud connection",
    ),
    (
        "d1f59606dd4d41e3b217a0cfcae8e632",
        "Netdata extreme cardinality",
    ),
    ("02f47d350af5449197bf7a95b605a468", "Netdata exit reason"),
    (
        "4fdf40816c124623a032b7fe73beacb8",
        "Netdata dynamic configuration",
    ),
];

fn message_id_name(raw: &str) -> Option<&'static str> {
    MESSAGE_ID_NAMES
        .iter()
        .find_map(|(candidate, name)| (*candidate == raw).then_some(*name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ExplorerHistogramBucket;
    use journal_core::file::{JournalFile, JournalFileOptions, JournalWriter, MmapMut};
    use journal_core::repository::File as RepoFile;
    use std::cell::Cell;
    use std::collections::HashMap;
    use tempfile::TempDir;

    #[derive(Default)]
    struct TestNetdataState {
        metadata: HashMap<PathBuf, NetdataJournalFileMetadata>,
        updates: Vec<(PathBuf, u64)>,
    }

    impl NetdataFunctionState for TestNetdataState {
        fn file_metadata(&self, path: &Path) -> Option<NetdataJournalFileMetadata> {
            self.metadata.get(path).cloned()
        }

        fn update_file_journal_vs_realtime_delta_usec(&mut self, path: &Path, delta_usec: u64) {
            self.updates.push((path.to_path_buf(), delta_usec));
        }
    }

    fn matches_path(request: &NetdataRequest, path: impl AsRef<Path>) -> bool {
        let path = path.as_ref();
        request.matches_source(
            journal_file_source_type(path),
            journal_file_exact_source_name(path).as_deref(),
        )
    }

    fn test_uuid(seed: u8) -> uuid::Uuid {
        uuid::Uuid::from_bytes([seed; 16])
    }

    fn write_netdata_test_journal(directory: &std::path::Path, count: usize) {
        write_named_netdata_test_journal(
            directory,
            "netdata-api-test.journal",
            count,
            1_700_000_000_000_000,
        );
    }

    fn write_named_netdata_test_journal(
        directory: &std::path::Path,
        name: &str,
        count: usize,
        start_realtime_usec: u64,
    ) {
        write_stepped_netdata_test_journal(directory, name, count, start_realtime_usec, 1);
    }

    fn write_stepped_netdata_test_journal(
        directory: &std::path::Path,
        name: &str,
        count: usize,
        start_realtime_usec: u64,
        step_realtime_usec: u64,
    ) {
        std::fs::create_dir_all(directory).expect("create journal dir");
        let path = directory.join(name);
        let repo_file = RepoFile::from_path(&path).expect("repo file");
        let options = JournalFileOptions::new(test_uuid(1), test_uuid(2), test_uuid(3));
        let mut file = JournalFile::<MmapMut>::create(&repo_file, options).expect("create journal");
        let mut writer = JournalWriter::new(&mut file, 1, test_uuid(4)).expect("writer");
        for index in 0..count {
            let message = format!("MESSAGE=row-{index}");
            let service = if index % 2 == 0 {
                b"SERVICE=even".as_slice()
            } else {
                b"SERVICE=odd".as_slice()
            };
            let payloads: [&[u8]; 3] = [message.as_bytes(), service, b"PRIORITY=6"];
            let realtime = start_realtime_usec
                .saturating_add((index as u64).saturating_mul(step_realtime_usec));
            writer
                .add_entry(&mut file, &payloads, realtime, realtime)
                .expect("write entry");
        }
        file.sync().expect("sync journal");
    }

    struct NetdataCollectedPages {
        messages: Vec<String>,
        timestamps: Vec<u64>,
    }

    fn collect_netdata_pages(
        directory: &std::path::Path,
        direction: Direction,
        page_size: usize,
    ) -> NetdataCollectedPages {
        let mut out = NetdataCollectedPages {
            messages: Vec::new(),
            timestamps: Vec::new(),
        };
        let mut anchor = None;
        for page in 0..100 {
            let mut request = json!({
                "after": 1_700_000_000,
                "before": 1_800_000_000,
                "last": page_size,
                "direction": direction_name(direction),
                "data_only": true,
            });
            if let Some(anchor) = anchor {
                request["anchor"] = Value::from(anchor);
            }
            let response = run_netdata_contract_request(directory, request);
            assert_eq!(
                response["status"], 200,
                "page {page} response = {response:#}"
            );
            let messages = response_column_strings(&response, "MESSAGE");
            let timestamps = response_column_u64s(&response, "timestamp");
            assert_eq!(messages.len(), timestamps.len());
            if messages.is_empty() {
                break;
            }
            out.messages.extend(messages);
            out.timestamps.extend(timestamps.iter().copied());
            anchor = Some(match direction {
                Direction::Forward => timestamps[0],
                Direction::Backward => *timestamps.last().expect("page timestamp"),
            });
            if timestamps.len() < page_size {
                break;
            }
        }
        assert!(!out.messages.is_empty(), "pagination returned no rows");
        out
    }

    fn run_netdata_contract_request(directory: &std::path::Path, request: Value) -> Value {
        NetdataJournalFunction::systemd_journal_plugin_compatible()
            .run_directory_request_json_with_options(
                directory,
                &request,
                NetdataFunctionRunOptions::from_timeout_seconds(0),
            )
            .map(parsed)
            .expect("run function")
    }

    fn parsed(response: NetdataFunctionResponse) -> Value {
        serde_json::to_value(&response).expect("response as JSON")
    }

    fn direction_name(direction: Direction) -> &'static str {
        match direction {
            Direction::Forward => "forward",
            Direction::Backward => "backward",
        }
    }

    fn response_column_strings(response: &Value, field: &str) -> Vec<String> {
        let index = response_column_index(response, field);
        response["data"]
            .as_array()
            .expect("data")
            .iter()
            .map(|row| {
                row.as_array().expect("row")[index]
                    .as_str()
                    .expect("string cell")
                    .to_string()
            })
            .collect()
    }

    fn response_column_u64s(response: &Value, field: &str) -> Vec<u64> {
        let index = response_column_index(response, field);
        response["data"]
            .as_array()
            .expect("data")
            .iter()
            .map(|row| {
                row.as_array().expect("row")[index]
                    .as_u64()
                    .expect("u64 cell")
            })
            .collect()
    }

    fn response_column_index(response: &Value, field: &str) -> usize {
        response["columns"][field]["index"]
            .as_u64()
            .expect("column index") as usize
    }

    fn response_facet_count(response: &Value, key: &str, field: &str, value: &str) -> u64 {
        for facet in response[key].as_array().expect("facets") {
            if facet["id"] != field {
                continue;
            }
            for option in facet["options"].as_array().expect("facet options") {
                if option["id"] == value {
                    return option["count"].as_u64().expect("facet count");
                }
            }
            panic!("{key} facet {field} missing value {value}");
        }
        panic!("{key} missing facet {field}");
    }

    fn response_histogram_total(response: &Value, key: &str, value: &str) -> u64 {
        let chart = &response[key]["chart"];
        let names = chart["view"]["dimensions"]["names"]
            .as_array()
            .expect("histogram names");
        let dimension_index = names
            .iter()
            .position(|name| name.as_str() == Some(value))
            .expect("histogram dimension");
        chart["result"]["data"]
            .as_array()
            .expect("histogram data")
            .iter()
            .map(|point| {
                point.as_array().expect("histogram point")[dimension_index + 1]
                    .as_array()
                    .expect("histogram cell")[0]
                    .as_u64()
                    .unwrap_or_default()
            })
            .sum()
    }

    fn assert_unique_messages(messages: &[String]) {
        let mut seen = HashSet::new();
        for message in messages {
            assert!(
                seen.insert(message),
                "duplicate message {message} in {messages:?}"
            );
        }
    }

    #[test]
    fn parses_netdata_selections_as_and_fields_or_values() {
        let request = json!({
            "after": 200_000_000,
            "before": 200_000_100,
            "direction": "forward",
            "last": 25,
            "facets": ["PRIORITY"],
            "selections": {
                "PRIORITY": ["warning", "error"],
                "_HOSTNAME": ["node-a"],
                "__logs_sources": ["all-local-system-logs"],
            }
        });

        let parsed = NetdataRequest::parse(&request, &NetdataFunctionConfig::systemd_journal())
            .expect("parse request");
        assert_eq!(parsed.after_realtime_usec, Some(200_000_000_000_000));
        assert_eq!(parsed.before_realtime_usec, Some(200_000_100_999_999));
        assert_eq!(parsed.direction, Direction::Forward);
        assert_eq!(parsed.limit, 25);
        assert_eq!(parsed.filters.len(), 2);
        assert_eq!(parsed.filters[0].field, b"PRIORITY");
        assert_eq!(parsed.filters[0].values, vec![b"4".to_vec(), b"3".to_vec()]);
        assert_eq!(parsed.filters[1].field, b"_HOSTNAME");
        assert_eq!(parsed.filters[1].values, vec![b"node-a".to_vec()]);
    }

    #[test]
    fn netdata_last_one_keeps_echo_and_uses_effective_minimum_two() {
        let request = json!({
            "after": 200_000_000,
            "before": 200_000_100,
            "last": 1
        });

        let parsed = NetdataRequest::parse(&request, &NetdataFunctionConfig::systemd_journal())
            .expect("parse request");
        let query =
            parsed.to_explorer_query(1, None, NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC);

        assert_eq!(parsed.echo.get("last").and_then(Value::as_u64), Some(1));
        assert_eq!(parsed.limit, 2);
        assert_eq!(query.limit, 2);
    }

    #[test]
    fn netdata_facet_counts_use_native_sliced_filter_semantics() {
        let request = json!({
            "after": 200_000_000,
            "before": 200_000_100,
            "facets": ["PRIORITY"],
            "selections": {
                "PRIORITY": ["warning"]
            }
        });

        let parsed = NetdataRequest::parse(&request, &NetdataFunctionConfig::systemd_journal())
            .expect("parse request");
        let query =
            parsed.to_explorer_query(1, None, NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC);

        assert!(!query.exclude_facet_field_filters);
    }

    #[test]
    fn only_unsliced_requests_count_what_the_filter_of_a_facet_leaves_out() {
        let mut request = json!({
            "after": 200_000_000,
            "before": 200_000_100,
            "facets": ["PRIORITY", "_BOOT_ID"],
            "selections": {
                "PRIORITY": ["warning"],
                "_BOOT_ID": ["738043aea7b3417cbc3e9941ad26f769"]
            }
        });

        for slice in [true, false] {
            request["slice"] = Value::from(slice);
            let parsed = NetdataRequest::parse(&request, &NetdataFunctionConfig::systemd_journal())
                .expect("parse request");
            let query =
                parsed.to_explorer_query(1, None, NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC);
            assert_eq!(query.exclude_facet_field_filters, !slice);
            assert_eq!(query.sampling.is_some(), slice);
        }
    }

    #[test]
    fn parses_netdata_fts_query_like_simple_pattern() {
        let (terms, positives, negatives) =
            parse_fts_query_patterns(r"error|warning|!debug|escaped\|pipe|\!literal| a*B");

        assert_eq!(
            positives,
            vec![
                b"error".to_vec(),
                b"warning".to_vec(),
                b"escaped|pipe".to_vec(),
                b"!literal".to_vec(),
                b" a*B".to_vec(),
            ]
        );
        assert_eq!(negatives, vec![b"debug".to_vec()]);
        assert_eq!(terms.len(), 6);
        assert!(!terms[0].negative);
        assert!(terms[2].negative);
        assert_eq!(
            terms[5],
            ExplorerFtsPattern {
                parts: vec![b" a".to_vec(), b"B".to_vec()],
                negative: false,
            }
        );

        let request = json!({
            "query": r"alpha|!debug|needle\|pipe",
            "facets": ["PRIORITY"],
        });
        let parsed = NetdataRequest::parse(&request, &NetdataFunctionConfig::systemd_journal())
            .expect("parse request");
        let query =
            parsed.to_explorer_query(1, None, NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC);
        assert_eq!(
            query.fts_patterns,
            vec![b"alpha".to_vec(), b"needle|pipe".to_vec()]
        );
        assert_eq!(query.fts_negative_patterns, vec![b"debug".to_vec()]);
        assert_eq!(query.fts_terms.len(), 3);
    }

    #[test]
    fn netdata_requests_never_enable_debug_row_traversal_column_collection() {
        let request = json!({
            "facets": ["PRIORITY", "_HOSTNAME"],
            "histogram": "PRIORITY",
            "last": 25
        });

        let parsed = NetdataRequest::parse(&request, &NetdataFunctionConfig::systemd_journal())
            .expect("parse request");
        let query =
            parsed.to_explorer_query(1, None, NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC);

        assert!(!query.debug_collect_column_fields_by_row_traversal);
    }

    #[test]
    fn netdata_timestamp_column_does_not_advertise_range_filter() {
        let dir = TempDir::new().expect("tempdir");
        write_netdata_test_journal(dir.path(), 1);
        let response = run_netdata_contract_request(
            dir.path(),
            json!({
                "after": 1_700_000_000,
                "before": 1_700_000_010,
                "last": 5,
            }),
        );

        let columns = response["columns"].as_object().expect("columns");
        assert_eq!(columns["timestamp"]["filter"], "none");
        for (field, metadata) in columns {
            assert_ne!(
                metadata["filter"], "range",
                "column {field} advertises an unsupported range filter"
            );
        }
    }

    #[test]
    fn netdata_function_reports_requested_facet_groups_even_when_absent() {
        let dir = TempDir::new().expect("tempdir");
        write_netdata_test_journal(dir.path(), 10);
        let request = json!({
            "after": 1_700_000_000,
            "before": 1_700_000_010,
            "facets": ["SERVICE", "MISSING_FIELD"],
            "histogram": "SERVICE",
            "last": 5,
            "slice": true
        });
        let function = NetdataJournalFunction::systemd_journal_plugin_compatible();

        let response = function
            .run_directory_request_json_with_options(
                dir.path(),
                &request,
                NetdataFunctionRunOptions::from_timeout_seconds(0),
            )
            .map(parsed)
            .expect("run function");

        let columns = response["columns"].as_object().expect("columns");
        assert!(columns.contains_key("SERVICE"));
        assert!(columns.contains_key("MISSING_FIELD"));
        let facets = response["facets"].as_array().expect("facets");
        assert_eq!(
            facets
                .iter()
                .filter_map(|facet| facet["id"].as_str())
                .collect::<Vec<_>>(),
            vec!["SERVICE", "MISSING_FIELD"]
        );
        assert_eq!(
            facets[1]["options"].as_array().expect("missing options"),
            &Vec::<Value>::new()
        );
        let accepted = response["accepted_params"]
            .as_array()
            .expect("accepted params");
        assert!(accepted.iter().any(|value| value == "SERVICE"));
        assert!(accepted.iter().any(|value| value == "MISSING_FIELD"));
        let histograms = response["available_histograms"]
            .as_array()
            .expect("available histograms");
        assert!(histograms.iter().any(|value| value["id"] == "SERVICE"));
        assert!(
            histograms
                .iter()
                .any(|value| value["id"] == "MISSING_FIELD")
        );
    }

    #[test]
    fn netdata_function_reports_zero_count_existing_facets_for_empty_results() {
        let dir = TempDir::new().expect("tempdir");
        write_netdata_test_journal(dir.path(), 10);
        let request = json!({
            "after": 1_700_000_000,
            "before": 1_700_000_010,
            "facets": ["PRIORITY"],
            "histogram": "PRIORITY",
            "selections": {
                "SERVICE": ["missing"]
            },
            "last": 5,
            "slice": true
        });
        let function = NetdataJournalFunction::systemd_journal_plugin_compatible();

        let response = function
            .run_directory_request_json_with_options(
                dir.path(),
                &request,
                NetdataFunctionRunOptions::from_timeout_seconds(0),
            )
            .map(parsed)
            .expect("run function");

        let facets = response["facets"].as_array().expect("facets");
        assert_eq!(facets.len(), 2);
        assert_eq!(facets[0]["id"], "PRIORITY");
        assert_eq!(facets[1]["id"], "SERVICE");
        let options = facets[0]["options"].as_array().expect("options");
        assert!(options.iter().any(|option| {
            option["id"] == "6" && option["name"] == "info" && option["count"] == 0
        }));
        assert_eq!(response["items"]["matched"], 0);
    }

    #[test]
    fn netdata_function_api_reports_progress() {
        let dir = TempDir::new().expect("tempdir");
        write_netdata_test_journal(dir.path(), 9_000);
        let request = json!({
            "after": 1_700_000_000,
            "before": 1_700_000_010,
            "facets": ["SERVICE"],
            "histogram": "SERVICE",
            "last": 0
        });
        let function = NetdataJournalFunction::systemd_journal_plugin_compatible();
        let mut reports = 0u64;
        let mut progress = |progress: NetdataFunctionProgress| {
            reports = reports.saturating_add(1);
            assert_eq!(progress.current_file, 1);
            assert_eq!(progress.total_files, 1);
            assert!(progress.stats.rows_examined <= 9_000);
        };
        let mut options = NetdataFunctionRunOptions::from_timeout_seconds(0);
        options.progress_interval = Duration::ZERO;
        options.progress_callback = Some(&mut progress);

        let response = function
            .run_directory_request_json_with_options(dir.path(), &request, options)
            .map(parsed)
            .expect("run function");

        assert_eq!(response["status"], 200);
        assert!(reports > 0);
        assert_eq!(response["last_modified"], 1_700_000_000_008_999u64);
    }

    #[test]
    fn netdata_function_api_reports_file_end_progress_for_small_scans() {
        let dir = TempDir::new().expect("tempdir");
        write_netdata_test_journal(dir.path(), 10);
        let request = json!({
            "after": 1_700_000_000,
            "before": 1_700_000_010,
            "facets": ["SERVICE"],
            "histogram": "SERVICE",
            "last": 0
        });
        let function = NetdataJournalFunction::systemd_journal_plugin_compatible();
        let mut reports = 0u64;
        let mut last_rows_examined = 0u64;
        let mut progress = |progress: NetdataFunctionProgress| {
            reports = reports.saturating_add(1);
            last_rows_examined = progress.stats.rows_examined;
        };
        let mut options = NetdataFunctionRunOptions::from_timeout_seconds(0);
        options.progress_callback = Some(&mut progress);

        let response = function
            .run_directory_request_json_with_options(dir.path(), &request, options)
            .map(parsed)
            .expect("run function");

        assert_eq!(response["status"], 200);
        assert_eq!(reports, 1);
        assert_eq!(last_rows_examined, 10);
    }

    #[test]
    fn netdata_function_progress_counts_only_query_files() {
        let dir = TempDir::new().expect("tempdir");
        write_named_netdata_test_journal(
            dir.path(),
            "old-window.journal",
            10,
            1_600_000_000_000_000,
        );
        write_named_netdata_test_journal(
            dir.path(),
            "current-window.journal",
            10,
            1_700_000_000_000_000,
        );
        let request = json!({
            "after": 1_700_000_000,
            "before": 1_700_000_010,
            "facets": ["SERVICE"],
            "histogram": "SERVICE",
            "last": 0
        });
        let function = NetdataJournalFunction::systemd_journal_plugin_compatible();
        let mut reports = Vec::new();
        let mut progress = |progress: NetdataFunctionProgress| {
            reports.push((progress.current_file, progress.total_files));
        };
        let mut options = NetdataFunctionRunOptions::from_timeout_seconds(0);
        options.progress_callback = Some(&mut progress);

        let response = function
            .run_directory_request_json_with_options(dir.path(), &request, options)
            .map(parsed)
            .expect("run function");

        assert_eq!(response["status"], 200);
        assert_eq!(response["_stats"]["files_read"], 1);
        assert_eq!(reports, vec![(1, 1)]);
    }

    #[test]
    fn netdata_function_api_reports_cancellation() {
        let dir = TempDir::new().expect("tempdir");
        write_netdata_test_journal(dir.path(), 9_000);
        let request = json!({
            "after": 1_700_000_000,
            "before": 1_700_000_010,
            "facets": ["SERVICE"],
            "histogram": "SERVICE",
            "last": 0
        });
        let function = NetdataJournalFunction::systemd_journal_plugin_compatible();
        let is_cancelled = || true;
        let mut options = NetdataFunctionRunOptions::from_timeout_seconds(0);
        options.cancellation_callback = Some(&is_cancelled);

        let response = function
            .run_directory_request_json_with_options(dir.path(), &request, options)
            .map(parsed)
            .expect("run function");

        assert_eq!(response["status"], 499);
        assert_eq!(response["errorMessage"], "Request cancelled.");
        assert_eq!(
            response.as_object().expect("response object").len(),
            2,
            "plugin-compatible function errors only include status and errorMessage"
        );
    }

    #[test]
    fn netdata_function_api_cancels_during_active_scan() {
        let dir = TempDir::new().expect("tempdir");
        write_netdata_test_journal(dir.path(), 9_000);
        let request = json!({
            "after": 1_700_000_000,
            "before": 1_700_000_010,
            "facets": ["SERVICE"],
            "histogram": "SERVICE",
            "last": 0
        });
        let function = NetdataJournalFunction::systemd_journal_plugin_compatible();
        let should_cancel = Cell::new(false);
        let mut reports = 0u64;
        let mut progress = |progress: NetdataFunctionProgress| {
            reports = reports.saturating_add(1);
            if progress.stats.rows_examined > 0 {
                should_cancel.set(true);
            }
        };
        let is_cancelled = || should_cancel.get();
        let mut options = NetdataFunctionRunOptions::from_timeout_seconds(0);
        options.progress_interval = Duration::ZERO;
        options.progress_callback = Some(&mut progress);
        options.cancellation_callback = Some(&is_cancelled);

        let response = function
            .run_directory_request_json_with_options(dir.path(), &request, options)
            .map(parsed)
            .expect("run function");

        assert_eq!(response["status"], 499);
        assert_eq!(response["errorMessage"], "Request cancelled.");
        assert!(reports > 0);
        assert!(should_cancel.get());
    }

    #[test]
    fn netdata_function_api_honors_cancellation_after_final_file_progress() {
        let dir = TempDir::new().expect("tempdir");
        write_netdata_test_journal(dir.path(), 10);
        let request = json!({
            "after": 1_700_000_000,
            "before": 1_700_000_010,
            "facets": ["SERVICE"],
            "histogram": "SERVICE",
            "last": 0
        });
        let function = NetdataJournalFunction::systemd_journal_plugin_compatible();
        let should_cancel = Cell::new(false);
        let mut progress = |_progress: NetdataFunctionProgress| {
            should_cancel.set(true);
        };
        let is_cancelled = || should_cancel.get();
        let mut options = NetdataFunctionRunOptions::from_timeout_seconds(0);
        options.progress_callback = Some(&mut progress);
        options.cancellation_callback = Some(&is_cancelled);

        let response = function
            .run_directory_request_json_with_options(dir.path(), &request, options)
            .map(parsed)
            .expect("run function");

        assert_eq!(response["status"], 499);
        assert_eq!(response["errorMessage"], "Request cancelled.");
        assert!(should_cancel.get());
    }

    #[test]
    fn netdata_function_api_reports_timeout_as_partial_table() {
        let dir = TempDir::new().expect("tempdir");
        write_netdata_test_journal(dir.path(), 10);
        let request = json!({
            "after": 1_700_000_000,
            "before": 1_700_000_010,
            "facets": ["SERVICE"],
            "histogram": "SERVICE",
            "last": 0
        });
        let function = NetdataJournalFunction::systemd_journal_plugin_compatible();
        let options = NetdataFunctionRunOptions {
            timeout: Some(Duration::ZERO),
            ..NetdataFunctionRunOptions::default()
        };

        let response = function
            .run_directory_request_json_with_options(dir.path(), &request, options)
            .map(parsed)
            .expect("run function");

        assert_eq!(response["status"], 200);
        assert_eq!(response["partial"], true);
        assert_eq!(response["message"]["status"], "warning");
        assert_eq!(
            response["message"]["title"],
            "Query timed-out, incomplete data. "
        );
    }

    #[test]
    fn netdata_function_api_reports_sampling_counters() {
        let dir = TempDir::new().expect("tempdir");
        write_stepped_netdata_test_journal(
            dir.path(),
            "netdata-api-test.journal",
            5_000,
            1_700_000_000_000_000,
            1_000,
        );
        let request = json!({
            "after": 1_700_000_000,
            "before": 1_700_000_005,
            "facets": ["SERVICE"],
            "histogram": "SERVICE",
            "last": 5,
            "sampling": 20
        });
        let function = NetdataJournalFunction::systemd_journal_plugin_compatible();

        let response = function
            .run_directory_request_json_with_options(
                dir.path(),
                &request,
                NetdataFunctionRunOptions::from_timeout_seconds(0),
            )
            .map(parsed)
            .expect("run function");

        assert_eq!(response["status"], 200);
        assert!(
            response["_sampling"]["sampled"]
                .as_u64()
                .unwrap_or_default()
                > 0
        );
        assert!(
            response["_sampling"]["unsampled"]
                .as_u64()
                .unwrap_or_default()
                > 0
        );
        assert!(
            response["_sampling"]["estimated"]
                .as_u64()
                .unwrap_or_default()
                > 0
        );
        assert_eq!(
            response["items"]["estimated"],
            response["_sampling"]["estimated"]
        );
        assert!(
            response["items"]["unsampled"].as_u64().unwrap_or_default()
                < response["_sampling"]["unsampled"]
                    .as_u64()
                    .unwrap_or_default()
        );
        assert_eq!(response["message"]["status"], "notice");
    }

    #[test]
    fn netdata_function_api_disables_sampling_for_data_only() {
        let dir = TempDir::new().expect("tempdir");
        write_netdata_test_journal(dir.path(), 5_000);
        let request = json!({
            "after": 1_700_000_000,
            "before": 1_700_000_010,
            "data_only": true,
            "last": 5,
            "sampling": 20
        });
        let function = NetdataJournalFunction::systemd_journal_plugin_compatible();

        let response = function
            .run_directory_request_json_with_options(
                dir.path(),
                &request,
                NetdataFunctionRunOptions::from_timeout_seconds(0),
            )
            .map(parsed)
            .expect("run function");

        assert_eq!(response["status"], 200);
        assert!(response.get("_sampling").is_none());
    }

    #[test]
    fn normalizes_missing_time_window_to_last_hour_like_plugin() {
        assert_eq!(
            normalize_time_window(1_000_000_000, None, None),
            (Some(999_996_400_000_000), Some(1_000_000_000_999_999))
        );
    }

    #[test]
    fn normalizes_inverted_time_window_like_plugin() {
        assert_eq!(
            normalize_time_window(1_000_000_000, Some(200_000_100), Some(200_000_000)),
            (Some(200_000_000_000_000), Some(200_000_100_999_999))
        );
    }

    #[test]
    fn normalizes_equal_time_window_like_plugin() {
        assert_eq!(
            normalize_time_window(1_000_000_000, Some(200_000_000), Some(200_000_000)),
            (Some(199_996_400_000_000), Some(200_000_000_999_999))
        );
    }

    #[test]
    fn normalizes_relative_time_window_like_plugin() {
        assert_eq!(
            normalize_time_window(1_000_000_000, Some(100), Some(200)),
            (Some(999_999_701_000_000), Some(999_999_800_999_999))
        );
    }

    #[test]
    fn normalizes_missing_after_with_supplied_before_like_plugin() {
        assert_eq!(
            normalize_time_window(1_000_000_000, None, Some(200_000_000)),
            (Some(199_999_401_000_000), Some(200_000_000_999_999))
        );
    }

    #[test]
    fn systemd_profile_transforms_priority_and_facility_for_display() {
        let profile = SystemdJournalProfile;
        let context = DisplayContext::default();
        assert_eq!(
            profile.field_display_value(&context, DisplayScope::Data, "PRIORITY", b"7"),
            json!("debug")
        );
        assert_eq!(
            profile.field_display_value(&context, DisplayScope::Data, "SYSLOG_FACILITY", b"3"),
            json!("daemon")
        );
        assert_eq!(priority_to_row_severity(b"3"), "critical");
        assert_eq!(priority_to_row_severity(b"6"), "normal");
    }

    #[test]
    fn dynamic_process_name_matches_plugin_fallback_order() {
        let mut fields = BTreeMap::new();
        fields.insert("SYSLOG_IDENTIFIER".to_string(), vec![b"syslog".to_vec()]);
        fields.insert("_COMM".to_string(), vec![b"comm".to_vec()]);
        fields.insert("_PID".to_string(), vec![b"42".to_vec()]);
        fields.insert("SYSLOG_PID".to_string(), vec![b"99".to_vec()]);
        assert_eq!(dynamic_process_name(&fields), "syslog[42]");

        fields.insert("CONTAINER_NAME".to_string(), vec![b"container".to_vec()]);
        assert_eq!(dynamic_process_name(&fields), "container[42]");

        fields.remove("CONTAINER_NAME");
        fields.remove("SYSLOG_IDENTIFIER");
        fields.remove("_PID");
        assert_eq!(dynamic_process_name(&fields), "comm");

        fields.insert("_PID".to_string(), vec![Vec::new()]);
        assert_eq!(dynamic_process_name(&fields), "comm");

        fields.remove("_COMM");
        fields.remove("_PID");
        fields.insert("_EXE".to_string(), vec![b"/usr/bin/app".to_vec()]);
        assert_eq!(dynamic_process_name(&fields), "-");
    }

    #[test]
    fn facet_values_are_truncated_and_collapsed_like_plugin() {
        let prefix = vec![b'a'; NETDATA_FACET_MAX_VALUE_LENGTH];
        let mut first = prefix.clone();
        first.extend_from_slice(b"-first");
        let mut second = prefix.clone();
        second.extend_from_slice(b"-second");

        let mut values = BTreeMap::new();
        add_netdata_facet_count(&mut values, &first, 2);
        add_netdata_facet_count(&mut values, &second, 3);

        assert_eq!(values.len(), 1);
        assert_eq!(values.get(&prefix), Some(&5));
    }

    #[test]
    fn histogram_chart_metadata_includes_empty_dimension_arrays() {
        let function = NetdataJournalFunction::systemd_journal_plugin_compatible();
        let empty = function.build_histogram(
            &DisplayContext::default(),
            ExplorerHistogram {
                field: b"TRAP_SEVERITY".to_vec(),
                buckets: vec![ExplorerHistogramBucket {
                    start_realtime_usec: 1_700_000_000_000_000,
                    end_realtime_usec: 1_700_000_005_000_000,
                }],
                values: HashMap::new(),
            },
            None,
        );

        let empty = serde_json::to_value(&empty).unwrap();
        assert_eq!(empty["chart"]["view"]["dimensions"]["names"], json!([]));
        assert_eq!(empty["chart"]["view"]["dimensions"]["ids"], json!([]));
        assert_eq!(empty["chart"]["db"]["dimensions"]["names"], json!([]));

        let mut values = HashMap::new();
        values.insert(b"warning".to_vec(), vec![7]);
        let with_value = function.build_histogram(
            &DisplayContext::default(),
            ExplorerHistogram {
                field: b"TRAP_SEVERITY".to_vec(),
                buckets: vec![ExplorerHistogramBucket {
                    start_realtime_usec: 1_700_000_000_000_000,
                    end_realtime_usec: 1_700_000_005_000_000,
                }],
                values,
            },
            None,
        );

        let with_value = serde_json::to_value(&with_value).unwrap();
        assert_eq!(
            with_value["chart"]["view"]["dimensions"]["names"],
            json!(["warning"])
        );
        assert_eq!(
            with_value["chart"]["view"]["dimensions"]["sts"]["min"],
            json!([7])
        );
    }

    #[test]
    fn histogram_chart_has_the_format_of_the_plugin() {
        let bucket = |start_realtime_usec| ExplorerHistogramBucket {
            start_realtime_usec,
            end_realtime_usec: start_realtime_usec + 5_000_000,
        };
        let histogram = ExplorerHistogram {
            field: b"PRIORITY".to_vec(),
            buckets: vec![bucket(1_700_000_000_000_000), bucket(1_700_000_005_000_000)],
            values: HashMap::from([
                (b"6".to_vec(), vec![1, 2]),
                (UNSET_VALUE.to_vec(), vec![0, 1]),
            ]),
        };
        // No selected entry has the last one.
        let known_values = [b"6".as_slice(), b"3", b"", UNSET_VALUE].map(|value| (value.into(), 0));
        let chart = NetdataJournalFunction::systemd_journal_plugin_compatible().build_histogram(
            &DisplayContext::default(),
            histogram,
            Some(&BTreeMap::from(known_values)),
        );
        let mut chart = serde_json::to_value(&chart).unwrap();
        chart["chart"]["agents"][0]["now"].take();

        let ids = json!(["-", "3", "6"]);
        let names = json!(["-", "error", "info"]);
        let units = json!(["events", "events", "events"]);
        let stats = json!({
            "min": [0, 0, 1], "max": [1, 0, 2], "avg": [0.5, 0.0, 1.5],
            "arp": [0, 0, 0], "con": [25.0, 0.0, 75.0],
        });
        let all = json!({ "min": 0, "max": 2, "avg": 1.0, "con": 100.0 });
        let one = json!({ "sl": 1, "qr": 1 });
        let three = json!({ "sl": 3, "qr": 3 });
        let dimension = |priority: usize, queried: u64| {
            json!({
                "id": ids[priority], "nm": names[priority], "pri": priority,
                "ds": { "sl": queried, "qr": queried },
                "sts": {
                    "min": stats["min"][priority], "max": stats["max"][priority],
                    "avg": stats["avg"][priority], "con": stats["con"][priority],
                },
            })
        };
        let expected = json!({
            "id": "PRIORITY",
            "name": "PRIORITY",
            "chart": {
                "summary": {
                    "nodes": [{
                        "mg": "default", "nm": "facets.histogram", "ni": 0,
                        "st": { "ai": 0, "code": 200, "msg": "" },
                        "is": one, "ds": three, "sts": all,
                    }],
                    "contexts": [{ "id": "facets.histogram", "is": one, "ds": three, "sts": all }],
                    "instances": [{ "id": "facets.histogram", "ni": 0, "ds": three, "sts": all }],
                    "dimensions": [dimension(0, 1), dimension(1, 0), dimension(2, 1)],
                    "labels": [],
                    "alerts": [],
                },
                "totals": { "nodes": one, "contexts": one, "instances": one, "dimensions": three },
                "result": {
                    "labels": ["time", "-", "error", "info"],
                    "point": { "value": 0, "arp": 1, "pa": 2 },
                    "data": [
                        [1_700_000_000_000u64, [0, 0, 0], [null, 0, 0], [1, 0, 0]],
                        [1_700_000_005_000u64, [1, 0, 0], [null, 0, 0], [2, 0, 0]],
                    ],
                },
                "db": {
                    "tiers": 1, "update_every": 5, "units": "events",
                    "dimensions": { "ids": ids, "names": names, "units": units, "sts": stats },
                    "per_tier": [{ "tier": 0, "queries": 1, "points": 4, "update_every": 5 }],
                },
                "view": {
                    "title": "Events Distribution by PRIORITY",
                    "update_every": 5, "after": 1_700_000_000, "before": 1_700_000_010,
                    "units": "events", "chart_type": "stackedBar",
                    "dimensions": {
                        "grouped_by": ["dimension"], "ids": ids, "names": names,
                        "colors": [null, null, null], "units": units, "sts": stats,
                    },
                    "min": 0, "max": 2,
                },
                "agents": [{ "mg": "default", "nm": "facets.histogram", "now": null, "ai": 0 }],
            },
        });
        assert_eq!(chart, expected);
    }

    #[test]
    fn sort_and_limit_retains_full_raw_boundary_group_when_last_cuts_through_it() {
        let mut rows = vec![
            test_located_row_in_file("c.journal", 100, "c0"),
            test_located_row_in_file("b.journal", 100, "b0"),
            test_located_row_in_file("a.journal", 100, "a0"),
        ];
        rows.sort_by(|left, right| {
            left.file_path
                .cmp(&right.file_path)
                .then_with(|| left.row.cursor.cmp(&right.row.cursor))
        });
        sort_rows(&mut rows, Direction::Backward);
        retain_boundary_group(&mut rows, Direction::Backward, 2);

        assert_eq!(rows.len(), 3);
        let messages: Vec<&str> = rows
            .iter()
            .map(|row| row.file_path.to_str().unwrap())
            .collect();
        assert_eq!(messages, vec!["a.journal", "b.journal", "c.journal"]);
    }

    #[test]
    fn sort_and_limit_retains_full_raw_boundary_group_for_forward_query() {
        let mut rows = vec![
            test_located_row_in_file("c.journal", 100, "c0"),
            test_located_row_in_file("b.journal", 100, "b0"),
            test_located_row_in_file("a.journal", 100, "a0"),
        ];
        rows.sort_by(|left, right| {
            left.file_path
                .cmp(&right.file_path)
                .then_with(|| left.row.cursor.cmp(&right.row.cursor))
        });
        sort_rows(&mut rows, Direction::Forward);
        retain_boundary_group(&mut rows, Direction::Forward, 2);

        assert_eq!(rows.len(), 3);
    }

    #[test]
    fn sort_and_limit_keeps_cross_file_equal_timestamps_for_anchor_continuity() {
        let mut rows = vec![
            test_located_row_in_file("c.journal", 100, "c0"),
            test_located_row_in_file("b.journal", 100, "b0"),
            test_located_row_in_file("a.journal", 100, "a0"),
            test_located_row_in_file("d.journal", 90, "d0"),
        ];
        sort_rows(&mut rows, Direction::Backward);

        let boundary_group: Vec<u64> = rows
            .iter()
            .filter(|row| row.row.realtime_usec == 100)
            .map(|row| row.row.realtime_usec)
            .collect();
        assert_eq!(boundary_group.len(), 3);
    }

    #[test]
    fn backward_realtime_anchor_is_exclusive_for_non_data_only_requests() {
        let config = NetdataFunctionConfig::systemd_journal();
        let parsed = NetdataRequest::parse(
            &json!({
                "after": 1_700_000_000,
                "before": 1_700_000_010,
                "anchor": 1_700_000_005_000_000u64,
                "direction": "backward",
                "last": 5
            }),
            &config,
        )
        .expect("parse non-data-only backward request");
        let query =
            parsed.to_explorer_query(1, None, NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC);

        assert_eq!(query.page.older_than_usec, Some(1_700_000_005_000_000));
        assert_eq!(query.page.ignore_rows_outside, parsed.data_only);
    }

    #[test]
    fn backward_realtime_anchor_remains_exclusive_for_data_only_requests() {
        let config = NetdataFunctionConfig::systemd_journal();
        let parsed = NetdataRequest::parse(
            &json!({
                "after": 1_700_000_000,
                "before": 1_700_000_010,
                "anchor": 1_700_000_005_000_000u64,
                "data_only": true,
                "direction": "backward",
                "last": 5
            }),
            &config,
        )
        .expect("parse data-only backward request");
        let query =
            parsed.to_explorer_query(1, None, NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC);

        assert_eq!(query.page.older_than_usec, Some(1_700_000_005_000_000));
        assert_eq!(query.page.ignore_rows_outside, parsed.data_only);
    }

    #[test]
    fn sort_and_limit_clears_rows_when_limit_is_zero() {
        let mut rows = vec![
            test_located_row_in_file("a.journal", 100, "a0"),
            test_located_row_in_file("b.journal", 90, "b0"),
        ];
        sort_rows(&mut rows, Direction::Backward);
        retain_boundary_group(&mut rows, Direction::Backward, 0);

        assert!(rows.is_empty());
    }

    #[test]
    fn page_window_counts_forward_anchor_like_netdata_facets() {
        let config = NetdataFunctionConfig::systemd_journal();
        let request = NetdataRequest::parse(
            &json!({
                "after": 1_700_000_000,
                "before": 1_700_000_010,
                "anchor": 1_700_000_005_000_000u64,
                "direction": "forward",
                "last": 2
            }),
            &config,
        )
        .expect("parse request");
        let mut window = NetdataPageWindow::for_request(&request);

        for realtime_usec in [
            1_700_000_003_000_000,
            1_700_000_004_000_000,
            1_700_000_006_000_000,
            1_700_000_007_000_000,
            1_700_000_008_000_000,
        ] {
            window.observe(realtime_usec);
        }

        let counters = window.counters();
        assert_eq!(counters.matched, 3);
        assert_eq!(counters.before, 1);
        assert_eq!(counters.after, 2);
    }

    #[test]
    fn page_window_counts_backward_anchor_like_netdata_facets() {
        let config = NetdataFunctionConfig::systemd_journal();
        let request = NetdataRequest::parse(
            &json!({
                "after": 1_700_000_000,
                "before": 1_700_000_010,
                "anchor": 1_700_000_008_000_000u64,
                "direction": "backward",
                "last": 2
            }),
            &config,
        )
        .expect("parse request");
        let mut window = NetdataPageWindow::for_request(&request);

        for realtime_usec in [
            1_700_000_009_000_000,
            1_700_000_007_000_000,
            1_700_000_006_000_000,
            1_700_000_005_000_000,
        ] {
            window.observe(realtime_usec);
        }

        let counters = window.counters();
        assert_eq!(counters.matched, 3);
        assert_eq!(counters.before, 1);
        assert_eq!(counters.after, 1);
    }

    #[test]
    fn page_window_counts_tail_anchor_like_netdata_facets() {
        let config = NetdataFunctionConfig::systemd_journal();
        let request = NetdataRequest::parse(
            &json!({
                "after": 1_700_000_000,
                "before": 1_700_000_010,
                "anchor": 1_700_000_008_000_000u64,
                "if_modified_since": 1_700_000_008_000_000u64,
                "data_only": true,
                "tail": true,
                "last": 2
            }),
            &config,
        )
        .expect("parse request");
        let mut window = NetdataPageWindow::for_request(&request);

        for realtime_usec in [
            1_700_000_009_000_000,
            1_700_000_008_000_000,
            1_700_000_007_000_000,
        ] {
            window.observe(realtime_usec);
        }

        let counters = window.counters();
        assert_eq!(counters.matched, 1);
        assert_eq!(counters.before, 0);
        assert_eq!(counters.after, 2);
    }

    #[test]
    fn netdata_function_tail_with_only_filtered_out_new_rows_is_not_modified() {
        let dir = TempDir::new().expect("tempdir");
        let start_realtime_usec = 1_700_000_000_000_000;
        write_stepped_netdata_test_journal(
            dir.path(),
            "netdata-api-test.journal",
            2,
            start_realtime_usec,
            1_000_000,
        );
        let request = json!({
            "after": 1_700_000_000,
            "before": 1_700_000_002,
            "anchor": start_realtime_usec,
            "if_modified_since": start_realtime_usec,
            "data_only": true,
            "tail": true,
            "last": 5,
            "selections": {
                "SERVICE": ["even"]
            }
        });
        let function = NetdataJournalFunction::systemd_journal_plugin_compatible();

        let response = function
            .run_directory_request_json_with_options(
                dir.path(),
                &request,
                NetdataFunctionRunOptions::from_timeout_seconds(0),
            )
            .map(parsed)
            .expect("run function");

        assert_eq!(response["status"], 304);
    }

    #[test]
    fn netdata_function_pages_with_anchor_without_duplicate_or_missing_rows() {
        let dir = TempDir::new().expect("tempdir");
        let start_realtime_usec = 1_700_000_000_000_000;
        write_stepped_netdata_test_journal(
            dir.path(),
            "paging-contract.journal",
            7,
            start_realtime_usec,
            1,
        );

        let backward = collect_netdata_pages(dir.path(), Direction::Backward, 2);
        assert_eq!(
            backward.messages,
            vec![
                "row-6", "row-5", "row-4", "row-3", "row-2", "row-1", "row-0"
            ]
        );
        assert_unique_messages(&backward.messages);
        assert_eq!(
            backward.timestamps,
            vec![
                start_realtime_usec + 6,
                start_realtime_usec + 5,
                start_realtime_usec + 4,
                start_realtime_usec + 3,
                start_realtime_usec + 2,
                start_realtime_usec + 1,
                start_realtime_usec,
            ]
        );

        let forward = collect_netdata_pages(dir.path(), Direction::Forward, 2);
        assert_eq!(
            forward.messages,
            vec![
                "row-1", "row-0", "row-3", "row-2", "row-5", "row-4", "row-6"
            ]
        );
        assert_unique_messages(&forward.messages);
        assert_eq!(
            forward.timestamps,
            vec![
                start_realtime_usec + 1,
                start_realtime_usec,
                start_realtime_usec + 3,
                start_realtime_usec + 2,
                start_realtime_usec + 5,
                start_realtime_usec + 4,
                start_realtime_usec + 6,
            ]
        );
    }

    #[test]
    fn netdata_function_boundary_expansion_does_not_report_more_rows() {
        let dir = TempDir::new().expect("tempdir");
        let boundary_realtime_usec = 1_700_000_000_000_000;
        for name in ["a.journal", "b.journal", "c.journal"] {
            write_named_netdata_test_journal(dir.path(), name, 1, boundary_realtime_usec);
        }

        for direction in [Direction::Backward, Direction::Forward] {
            let response = run_netdata_contract_request(
                dir.path(),
                json!({
                    "after": 1_700_000_000,
                    "before": 1_700_000_001,
                    "last": 2,
                    "direction": direction_name(direction),
                    "facets": ["PRIORITY"],
                    "histogram": "PRIORITY"
                }),
            );
            assert_eq!(response["status"], 200);
            assert_eq!(response_column_u64s(&response, "timestamp").len(), 3);
            assert_eq!(response["items"]["returned"], 3);
            assert_eq!(response["items"]["max_to_return"], 2);
            assert_eq!(response["items"]["after"], 0);
            assert_eq!(response["items"]["before"], 0);
        }
    }

    #[test]
    fn netdata_function_tail_polls_return_only_rows_after_anchor_then_304() {
        let dir = TempDir::new().expect("tempdir");
        let start_realtime_usec = 1_700_000_000_000_000;
        write_stepped_netdata_test_journal(
            dir.path(),
            "tail-contract.journal",
            5,
            start_realtime_usec,
            1,
        );
        let anchor = start_realtime_usec + 2;

        for requested_direction in [Direction::Backward, Direction::Forward] {
            let response = run_netdata_contract_request(
                dir.path(),
                json!({
                    "after": 1_700_000_000,
                    "before": 1_700_000_010,
                    "last": 5,
                    "direction": direction_name(requested_direction),
                    "data_only": true,
                    "tail": true,
                    "if_modified_since": anchor,
                    "anchor": anchor,
                }),
            );
            assert_eq!(response["status"], 200);
            assert_eq!(response["_request"]["direction"], "backward");
            assert_eq!(
                response_column_strings(&response, "MESSAGE"),
                vec!["row-4", "row-3"]
            );
            assert_eq!(
                response_column_u64s(&response, "timestamp"),
                vec![start_realtime_usec + 4, start_realtime_usec + 3]
            );
        }

        let no_change = run_netdata_contract_request(
            dir.path(),
            json!({
                "after": 1_700_000_000,
                "before": 1_700_000_010,
                "last": 5,
                "direction": "backward",
                "data_only": true,
                "tail": true,
                "if_modified_since": start_realtime_usec + 4,
                "anchor": start_realtime_usec + 4,
            }),
        );
        assert_eq!(no_change["status"], 304);
        assert_eq!(
            no_change["errorMessage"],
            "No new data since the previous call."
        );
    }

    #[test]
    fn netdata_function_tail_delta_reports_exact_incremental_facets_and_histogram() {
        let dir = TempDir::new().expect("tempdir");
        let start_realtime_usec = 1_700_000_000_000_000;
        write_stepped_netdata_test_journal(
            dir.path(),
            "delta-contract.journal",
            5,
            start_realtime_usec,
            1,
        );
        let anchor = start_realtime_usec + 1;

        let response = run_netdata_contract_request(
            dir.path(),
            json!({
                "after": 1_700_000_000,
                "before": 1_700_000_010,
                "last": 2,
                "direction": "backward",
                "data_only": true,
                "delta": true,
                "tail": true,
                "if_modified_since": anchor,
                "anchor": anchor,
                "facets": ["SERVICE"],
                "histogram": "SERVICE",
            }),
        );

        assert_eq!(response["status"], 200);
        assert_eq!(
            response_column_strings(&response, "MESSAGE"),
            vec!["row-4", "row-3"]
        );
        assert_eq!(
            response_facet_count(&response, "facets_delta", "SERVICE", "even"),
            2
        );
        assert_eq!(
            response_facet_count(&response, "facets_delta", "SERVICE", "odd"),
            1
        );
        assert_eq!(
            response_histogram_total(&response, "histogram_delta", "even"),
            2
        );
        assert_eq!(
            response_histogram_total(&response, "histogram_delta", "odd"),
            1
        );
        let items = response["items_delta"].as_object().expect("items_delta");
        assert_eq!(items["matched"], 3);
        assert_eq!(items["returned"], 2);
        assert_eq!(items["after"], 2);
    }

    #[test]
    fn systemd_profile_keeps_user_group_ids_raw_by_default() {
        let context = DisplayContext::default();
        let profile = SystemdJournalProfile;
        assert_eq!(
            profile.field_display_value(&context, DisplayScope::Facet, "_UID", b"0"),
            json!("0")
        );
        assert_eq!(
            profile.field_display_value(&context, DisplayScope::Facet, "_GID", b"0"),
            json!("0")
        );
    }

    #[cfg(unix)]
    #[test]
    fn plugin_compatible_profile_resolves_user_group_ids_explicitly() {
        let context = DisplayContext::default();
        let profile = SystemdJournalPluginProfile;
        assert_eq!(
            profile.field_display_value(&context, DisplayScope::Facet, "_UID", b"0"),
            json!("root")
        );
        assert_eq!(
            profile.field_display_value(&context, DisplayScope::Facet, "_GID", b"0"),
            json!("root")
        );
    }

    #[cfg(unix)]
    #[test]
    fn plugin_compatible_profile_caches_user_group_resolution() {
        let context = DisplayContext::default();
        let profile = SystemdJournalPluginProfile;

        assert_eq!(
            profile.field_display_value(&context, DisplayScope::Facet, "_UID", b"0"),
            json!("root")
        );
        assert_eq!(
            profile.field_display_value(&context, DisplayScope::Data, "_UID", b"0"),
            json!("root")
        );
        assert_eq!(
            profile.field_display_value(&context, DisplayScope::Facet, "_GID", b"0"),
            json!("root")
        );
        assert_eq!(
            profile.field_display_value(&context, DisplayScope::Data, "_GID", b"0"),
            json!("root")
        );

        assert_eq!(context.uid_display_cache.borrow().len(), 1);
        assert_eq!(context.gid_display_cache.borrow().len(), 1);
    }

    #[test]
    fn file_overlap_uses_netdata_max_realtime_slack() {
        let file_first_seconds = 200_000_000u64;
        let file_last_seconds = 200_000_100u64;
        let slack_seconds = NETDATA_JOURNAL_VS_REALTIME_DELTA_MAX_USEC / 1_000_000;
        let header = crate::FileHeader {
            signature: *b"LPKSHHRH",
            compatible_flags: 0,
            incompatible_flags: 0,
            state: 0,
            file_id: [0; 16],
            machine_id: [0; 16],
            header_size: 0,
            arena_size: 0,
            data_hash_table_size: 0,
            field_hash_table_size: 0,
            n_objects: 0,
            n_entries: 0,
            head_entry_realtime: file_first_seconds * 1_000_000,
            tail_entry_realtime: file_last_seconds * 1_000_000,
            tail_entry_monotonic: 0,
            head_entry_seqnum: 0,
            tail_entry_seqnum: 0,
            tail_entry_boot_id: [0; 16],
            seqnum_id: [0; 16],
            n_data: 0,
            n_fields: 0,
            n_tags: 0,
            n_entry_arrays: 0,
            data_hash_chain_depth: 0,
            field_hash_chain_depth: 0,
        };
        let config = NetdataFunctionConfig::systemd_journal();

        let inside_slack = NetdataRequest::parse(
            &json!({
                "after": file_last_seconds + slack_seconds - 1,
                "before": file_last_seconds + slack_seconds + 500
            }),
            &config,
        )
        .expect("parse request");
        assert!(file_may_overlap_request(header, &inside_slack));

        let outside_slack = NetdataRequest::parse(
            &json!({
                "after": file_last_seconds + slack_seconds + 1,
                "before": file_last_seconds + slack_seconds + 500
            }),
            &config,
        )
        .expect("parse request");
        assert!(!file_may_overlap_request(header, &outside_slack));
    }

    #[test]
    fn journal_file_order_matches_plugin_comparator_shape() {
        let older = JournalFileOrderInfo {
            msg_first_realtime_usec: 100,
            msg_last_realtime_usec: 200,
            file_last_modified_usec: 200,
            journal_vs_realtime_delta_usec: NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC,
        };
        let newer = JournalFileOrderInfo {
            msg_first_realtime_usec: 100,
            msg_last_realtime_usec: 300,
            file_last_modified_usec: 100,
            journal_vs_realtime_delta_usec: NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC,
        };
        assert_eq!(
            compare_journal_file_order(&newer, &older, Direction::Backward),
            Ordering::Less
        );
        assert_eq!(
            compare_journal_file_order(&newer, &older, Direction::Forward),
            Ordering::Greater
        );

        let newer_mtime = JournalFileOrderInfo {
            msg_first_realtime_usec: 100,
            msg_last_realtime_usec: 200,
            file_last_modified_usec: 300,
            journal_vs_realtime_delta_usec: NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC,
        };
        assert_eq!(
            compare_journal_file_order(&newer_mtime, &older, Direction::Backward),
            Ordering::Less
        );

        let newer_first = JournalFileOrderInfo {
            msg_first_realtime_usec: 150,
            msg_last_realtime_usec: 200,
            file_last_modified_usec: 200,
            journal_vs_realtime_delta_usec: NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC,
        };
        assert_eq!(
            compare_journal_file_order(&newer_first, &older, Direction::Backward),
            Ordering::Less
        );
    }

    #[test]
    fn boot_first_realtime_keeps_earliest_timestamp_like_plugin() {
        let mut boot_first = BTreeMap::new();
        record_boot_first_realtime(&mut boot_first, b"boot-a".to_vec(), 300);
        record_boot_first_realtime(&mut boot_first, b"boot-a".to_vec(), 100);
        record_boot_first_realtime(&mut boot_first, b"boot-a".to_vec(), 200);

        assert_eq!(boot_first.get(b"boot-a".as_slice()), Some(&100));
    }

    #[test]
    fn merge_histogram_rejects_inconsistent_bucket_shape() {
        let mut target = Some(ExplorerHistogram {
            field: b"PRIORITY".to_vec(),
            buckets: vec![ExplorerHistogramBucket {
                start_realtime_usec: 1_000_000,
                end_realtime_usec: 2_000_000,
            }],
            values: HashMap::new(),
        });
        let source = ExplorerHistogram {
            field: b"PRIORITY".to_vec(),
            buckets: vec![ExplorerHistogramBucket {
                start_realtime_usec: 1_000_000,
                end_realtime_usec: 1_500_000,
            }],
            values: HashMap::new(),
        };

        let err = merge_histogram(&mut target, source).expect_err("shape mismatch");
        assert!(matches!(
            err,
            SdkError::Unsupported("inconsistent Netdata histogram bucket shape")
        ));
    }

    #[test]
    fn collect_journal_files_recurses_nested_directories() {
        let dir = TempDir::new().expect("tempdir");
        let nested = dir.path().join("machine").join("nested");
        write_named_netdata_test_journal(&nested, "system.journal", 1, 1_700_000_000_000_000);

        let collection = collect_journal_files(dir.path()).expect("collect files");

        assert_eq!(collection.files.len(), 1);
        assert_eq!(collection.skipped, 0);
        assert!(collection.errors.is_empty());
        assert_eq!(
            collection.files[0]
                .file_name()
                .and_then(|name| name.to_str()),
            Some("system.journal")
        );
    }

    #[cfg(unix)]
    #[test]
    fn collect_journal_files_deduplicates_symlinked_directories() {
        let dir = TempDir::new().expect("tempdir");
        let real = dir.path().join("real");
        let link = dir.path().join("link");
        write_named_netdata_test_journal(&real, "system.journal", 1, 1_700_000_000_000_000);
        std::os::unix::fs::symlink(&real, &link).expect("symlink");

        let collection = collect_journal_files(dir.path()).expect("collect files");

        assert_eq!(collection.files.len(), 1);
        assert_eq!(collection.skipped, 0);
        assert!(collection.errors.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn collect_journal_files_deduplicates_symlinked_files() {
        let dir = TempDir::new().expect("tempdir");
        write_named_netdata_test_journal(dir.path(), "system.journal", 1, 1_700_000_000_000_000);
        std::os::unix::fs::symlink(
            dir.path().join("system.journal"),
            dir.path().join("system-copy.journal"),
        )
        .expect("symlink");

        let collection = collect_journal_files(dir.path()).expect("collect files");

        assert_eq!(collection.files.len(), 1);
        assert_eq!(collection.skipped, 0);
        assert!(collection.errors.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn collect_journal_files_reports_unreadable_subdirectories() {
        use std::os::unix::fs::PermissionsExt;

        if unsafe { libc::geteuid() } == 0 {
            return;
        }

        let dir = TempDir::new().expect("tempdir");
        std::fs::write(dir.path().join("visible.journal"), b"").expect("journal");
        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).expect("locked dir");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))
            .expect("lock dir");

        let collection = collect_journal_files(dir.path()).expect("collect files");

        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700))
            .expect("unlock dir");
        assert_eq!(collection.files.len(), 1);
        assert_eq!(collection.skipped, 1);
        assert_eq!(collection.errors.len(), 1);
        assert!(collection.errors[0].contains("locked"));
    }

    #[test]
    fn source_summary_fills_missing_caller_metadata_from_header() {
        let dir = TempDir::new().expect("tempdir");
        write_named_netdata_test_journal(dir.path(), "system.journal", 2, 1_700_000_000_000_000);
        let path = dir.path().join("system.journal");
        let mut state = TestNetdataState::default();
        state.metadata.insert(
            path.clone(),
            NetdataJournalFileMetadata {
                msg_first_realtime_usec: Some(1_699_999_999_000_000),
                ..NetdataJournalFileMetadata::default()
            },
        );
        let options = NetdataFunctionRunOptions {
            state: Some(&mut state),
            ..NetdataFunctionRunOptions::default()
        };

        let summary = JournalSourceSummary::from_paths(&[path], ReaderOptions::default(), &options);

        assert_eq!(summary.first_realtime_usec, Some(1_699_999_999_000_000));
        assert_eq!(summary.last_realtime_usec, Some(1_700_000_000_000_001));
    }

    #[test]
    fn source_summary_coverage_is_off_below_one_second() {
        let first = 1_700_000_000_000_000;
        let mut summary = JournalSourceSummary {
            files: 1,
            total_size: 0,
            first_realtime_usec: Some(first),
            last_realtime_usec: Some(first + 999_999),
        };

        assert!(summary.info().contains("covering off"));

        summary.last_realtime_usec = Some(first + 1_000_000);
        assert!(summary.info().contains("covering 1s"));
    }

    #[test]
    fn netdata_function_uses_default_source_selector_metadata() {
        let dir = TempDir::new().expect("tempdir");
        let response = NetdataJournalFunction::systemd_journal_plugin_compatible()
            .run_directory_request_json(dir.path(), &json!({"info": true}))
            .map(parsed)
            .expect("run info request");
        let source = response["required_params"]
            .as_array()
            .expect("required params")
            .iter()
            .find(|param| param["id"] == "__logs_sources")
            .expect("source selector param");

        assert_eq!(source["id"], "__logs_sources");
        assert_eq!(source["name"], DEFAULT_SOURCE_SELECTOR_NAME);
        assert_eq!(source["help"], DEFAULT_SOURCE_SELECTOR_HELP);
    }

    #[test]
    fn netdata_function_uses_custom_source_selector_metadata() {
        let dir = TempDir::new().expect("tempdir");
        let mut config = NetdataFunctionConfig::systemd_journal();
        config.source_selector_name = "Trap Jobs".to_string();
        config.source_selector_help = "Select the trap job to query".to_string();
        let function = NetdataJournalFunction::new(config, SystemdJournalPluginProfile);

        let response = function
            .run_directory_request_json(dir.path(), &json!({"info": true}))
            .map(parsed)
            .expect("run info request");
        let source = response["required_params"]
            .as_array()
            .expect("required params")
            .iter()
            .find(|param| param["id"] == "__logs_sources")
            .expect("source selector param");

        assert_eq!(source["id"], "__logs_sources");
        assert_eq!(source["name"], "Trap Jobs");
        assert_eq!(source["help"], "Select the trap job to query");
    }

    #[test]
    fn netdata_function_empty_source_selector_metadata_falls_back_to_defaults() {
        let dir = TempDir::new().expect("tempdir");
        let mut config = NetdataFunctionConfig::systemd_journal();
        config.source_selector_name.clear();
        config.source_selector_help.clear();
        let function = NetdataJournalFunction::new(config, SystemdJournalPluginProfile);

        let response = function
            .run_directory_request_json(dir.path(), &json!({"info": true}))
            .map(parsed)
            .expect("run info request");
        let source = response["required_params"]
            .as_array()
            .expect("required params")
            .iter()
            .find(|param| param["id"] == "__logs_sources")
            .expect("source selector param");

        assert_eq!(source["id"], "__logs_sources");
        assert_eq!(source["name"], DEFAULT_SOURCE_SELECTOR_NAME);
        assert_eq!(source["help"], DEFAULT_SOURCE_SELECTOR_HELP);
    }

    #[test]
    fn source_selection_echoes_and_filters_known_groups() {
        let config = NetdataFunctionConfig::systemd_journal();
        let request = NetdataRequest::parse(
            &json!({
                "selections": {
                    "__logs_sources": ["all-local-system-logs"]
                }
            }),
            &config,
        )
        .expect("parse source-filtered request");

        assert_eq!(request.source_type, SOURCE_TYPE_LOCAL_SYSTEM);
        assert_eq!(
            request.echo.get("source_type").and_then(Value::as_u64),
            Some(SOURCE_TYPE_LOCAL_SYSTEM)
        );
        assert!(
            request
                .echo
                .pointer("/selections/__logs_sources/0")
                .is_some_and(Value::is_null)
        );
        assert!(matches_path(
            &request,
            "/var/log/journal/machine/system.journal"
        ));
        assert!(!matches_path(
            &request,
            "/var/log/journal/machine/user-1000.journal"
        ));
    }

    #[test]
    fn source_selection_uses_caller_metadata_before_filename_fallback() {
        let dir = TempDir::new().expect("tempdir");
        write_named_netdata_test_journal(dir.path(), "user-1000.journal", 1, 1_700_000_000_000_000);
        let path = dir.path().join("user-1000.journal");
        let config = NetdataFunctionConfig::systemd_journal();
        let request = NetdataRequest::parse(
            &json!({
                "after": 1_700_000_000,
                "before": 1_700_000_001,
                "selections": {
                    "__logs_sources": ["all-local-system-logs"]
                }
            }),
            &config,
        )
        .expect("parse source-filtered request");
        assert!(!matches_path(&request, &path));

        let mut state = TestNetdataState::default();
        state.metadata.insert(
            path.clone(),
            NetdataJournalFileMetadata {
                source_type: Some(NETDATA_SOURCE_TYPE_LOCAL_SYSTEM),
                source_name: Some("system-registry".to_string()),
                ..NetdataJournalFileMetadata::default()
            },
        );
        let options = NetdataFunctionRunOptions {
            state: Some(&mut state),
            ..NetdataFunctionRunOptions::default()
        };
        let selected =
            select_journal_files_for_request(vec![path], &request, config.reader_options, &options);

        assert_eq!(selected.files.len(), 1);
    }

    #[test]
    fn netdata_function_state_receives_learned_source_realtime_delta() {
        let dir = TempDir::new().expect("tempdir");
        let commit_realtime_usec = 1_700_000_030_000_000;
        let source_realtime_usec = commit_realtime_usec - 30_000_000;
        write_source_realtime_delta_journal(
            dir.path(),
            "system.journal",
            commit_realtime_usec,
            source_realtime_usec,
        );
        let request = json!({
            "after": 1_700_000_029,
            "before": 1_700_000_031,
            "facets": ["SERVICE"],
            "histogram": "SERVICE",
            "last": 1,
            "sampling": 0
        });
        let function = NetdataJournalFunction::systemd_journal_plugin_compatible();
        let mut state = TestNetdataState::default();
        let options = NetdataFunctionRunOptions {
            state: Some(&mut state),
            ..NetdataFunctionRunOptions::from_timeout_seconds(0)
        };

        let response = function
            .run_directory_request_json_with_options(dir.path(), &request, options)
            .map(parsed)
            .expect("run function");

        assert_eq!(response["status"], 200);
        assert_eq!(state.updates.len(), 1);
        assert_eq!(state.updates[0].1, 30_000_000);
    }

    #[test]
    fn source_classification_matches_plugin_filename_shape() {
        assert_eq!(
            journal_file_source_type(Path::new("/var/log/journal/machine/system.journal")),
            SOURCE_TYPE_ALL | SOURCE_TYPE_LOCAL_ALL | SOURCE_TYPE_LOCAL_SYSTEM
        );
        assert_eq!(
            journal_file_source_type(Path::new("/var/log/journal/machine/user-1000.journal")),
            SOURCE_TYPE_ALL | SOURCE_TYPE_LOCAL_ALL | SOURCE_TYPE_LOCAL_USER
        );
        assert_eq!(
            journal_file_source_type(Path::new("/var/log/journal/machine/other.journal")),
            SOURCE_TYPE_ALL | SOURCE_TYPE_LOCAL_ALL | SOURCE_TYPE_LOCAL_OTHER
        );
        assert_eq!(
            journal_file_source_type(Path::new(
                "/var/log/journal/machine.namespace/system.journal"
            )),
            SOURCE_TYPE_ALL | SOURCE_TYPE_LOCAL_ALL | SOURCE_TYPE_LOCAL_NAMESPACE
        );
        assert_eq!(
            journal_file_source_type(Path::new(
                "/var/log/journal/remote/remote-host-a@machine.journal"
            )),
            SOURCE_TYPE_ALL | SOURCE_TYPE_REMOTE_ALL
        );
    }

    #[test]
    fn exact_source_names_follow_plugin_prefixes() {
        assert_eq!(
            journal_file_exact_source_name(Path::new(
                "/var/log/journal/machine.namespace/system.journal"
            ))
            .as_deref(),
            Some("namespace-namespace")
        );
        assert_eq!(
            journal_file_exact_source_name(Path::new(
                "/var/log/journal/remote/remote-host-a@machine.journal"
            ))
            .as_deref(),
            Some("remote-host-a")
        );
        assert_eq!(
            journal_file_exact_source_name(Path::new(
                "/var/log/journal/remote/remote-host-b.journal~.zst"
            ))
            .as_deref(),
            Some("remote-host-b")
        );
    }

    /// File names are bytes on Unix, so non-UTF-8 names must be listed and
    /// classified too.
    #[cfg(unix)]
    #[test]
    fn non_utf8_journal_names_are_listed_and_classified() {
        use std::os::unix::ffi::OsStrExt;
        let dir = TempDir::new().expect("tempdir");
        // The temp directory name has a dot, which marks a namespace parent.
        let machine = dir.path().join("machine");
        std::fs::create_dir(&machine).expect("create machine dir");
        let name = std::ffi::OsStr::from_bytes(b"system\xff.journal");
        std::fs::write(machine.join(name), b"").expect("write file");

        let collection = collect_journal_files(dir.path()).expect("collect files");
        assert_eq!(collection.files, vec![machine.join(name)]);
        assert_eq!(
            journal_file_source_type(&collection.files[0]),
            SOURCE_TYPE_ALL | SOURCE_TYPE_LOCAL_ALL | SOURCE_TYPE_LOCAL_SYSTEM
        );

        let remote = Path::new("/var/log/journal/remote")
            .join(std::ffi::OsStr::from_bytes(b"remote-h\xffst@x.journal"));
        assert_eq!(
            journal_file_exact_source_name(&remote).as_deref(),
            Some("remote-h\u{fffd}st")
        );
    }

    #[test]
    fn disposed_journal_extension_matches_plugin_scan_contract() {
        assert!(is_journal_file_name(Path::new("active.journal")));
        assert!(is_journal_file_name(Path::new("archived.journal~")));
        assert!(is_journal_file_name(Path::new("active.journal.zst")));
        assert!(is_journal_file_name(Path::new("archived.journal~.zst")));
    }

    fn test_located_row_in_file(file_path: &str, realtime_usec: u64, cursor: &str) -> LocatedRow {
        LocatedRow {
            file_path: PathBuf::from(file_path),
            row: ExplorerRow {
                entry_offset: None,
                realtime_usec,
                cursor: cursor.to_string(),
                payloads: Vec::new(),
            },
        }
    }

    fn write_source_realtime_delta_journal(
        directory: &std::path::Path,
        name: &str,
        commit_realtime_usec: u64,
        source_realtime_usec: u64,
    ) {
        std::fs::create_dir_all(directory).expect("create journal dir");
        let path = directory.join(name);
        let repo_file = RepoFile::from_path(&path).expect("repo file");
        let options = JournalFileOptions::new(test_uuid(1), test_uuid(2), test_uuid(3));
        let mut file = JournalFile::<MmapMut>::create(&repo_file, options).expect("create journal");
        let mut writer = JournalWriter::new(&mut file, 1, test_uuid(4)).expect("writer");
        let source = format!("_SOURCE_REALTIME_TIMESTAMP={source_realtime_usec}");
        let payloads: [&[u8]; 4] = [
            b"MESSAGE=source lag test".as_slice(),
            b"SERVICE=delta".as_slice(),
            b"PRIORITY=6".as_slice(),
            source.as_bytes(),
        ];
        writer
            .add_entry(
                &mut file,
                &payloads,
                commit_realtime_usec,
                commit_realtime_usec,
            )
            .expect("write entry");
        file.sync().expect("sync journal");
    }

    /// Writes one entry per `(commit, source, message)`, in order. An entry
    /// without a source timestamp has `source == commit`.
    fn write_timed_test_journal(
        directory: &std::path::Path,
        name: &str,
        entries: &[(u64, u64, String)],
    ) {
        std::fs::create_dir_all(directory).expect("create journal dir");
        let path = directory.join(name);
        let repo_file = RepoFile::from_path(&path).expect("repo file");
        let options = JournalFileOptions::new(test_uuid(1), test_uuid(2), test_uuid(3));
        let mut file = JournalFile::<MmapMut>::create(&repo_file, options).expect("create journal");
        let mut writer = JournalWriter::new(&mut file, 1, test_uuid(4)).expect("writer");
        for (commit, source, message) in entries {
            let message = format!("MESSAGE={message}");
            let source_field = format!("_SOURCE_REALTIME_TIMESTAMP={source}");
            let mut payloads: Vec<&[u8]> = vec![message.as_bytes(), b"PRIORITY=6"];
            if source != commit {
                payloads.push(source_field.as_bytes());
            }
            writer
                .add_entry(&mut file, &payloads, *commit, *commit)
                .expect("write entry");
        }
        file.sync().expect("sync journal");
    }

    const PAGING_START_USEC: u64 = 1_700_000_100_000_000;

    #[test]
    fn rows_with_equal_timestamps_follow_sequence_order() {
        // More than 16 entries: sequence numbers in cursors are hexadecimal, so
        // comparing cursors as text puts entry 16 before entry 2.
        let directory = TempDir::new().unwrap();
        let entries: Vec<_> = (0..40)
            .map(|index| (PAGING_START_USEC, PAGING_START_USEC, format!("m{index}")))
            .collect();
        write_timed_test_journal(directory.path(), "equal.journal", &entries);
        let written: Vec<String> = entries.iter().map(|entry| entry.2.clone()).collect();
        let newest_first: Vec<String> = written.iter().rev().cloned().collect();

        for direction in ["backward", "forward"] {
            let response = run_netdata_contract_request(
                directory.path(),
                json!({
                    "after": 1_700_000_000,
                    "before": 1_800_000_000,
                    "last": 100,
                    "direction": direction,
                }),
            );
            assert_eq!(
                response_column_strings(&response, "MESSAGE"),
                newest_first,
                "{direction}"
            );
        }
    }

    #[test]
    fn paging_returns_every_row_once_when_timestamps_repeat() {
        let directory = TempDir::new().unwrap();
        // A burst wider than a page, followed by rows whose own timestamps fall
        // inside the range the burst is spread over.
        let mut entries: Vec<_> = (0..25)
            .map(|index| {
                (
                    PAGING_START_USEC,
                    PAGING_START_USEC,
                    format!("burst{index}"),
                )
            })
            .collect();
        entries.extend((1..10).map(|index| {
            let realtime = PAGING_START_USEC + index;
            (realtime, realtime, format!("after{index}"))
        }));
        write_timed_test_journal(directory.path(), "burst.journal", &entries);
        let mut want: Vec<String> = entries.iter().map(|entry| entry.2.clone()).collect();
        want.sort();

        for direction in [Direction::Backward, Direction::Forward] {
            for page_size in [3, 7, 25, 200] {
                let pages = collect_netdata_pages(directory.path(), direction, page_size);
                let mut got = pages.messages.clone();
                got.sort();
                assert_eq!(got, want, "{direction:?} pages of {page_size}");
                let unique: HashSet<_> = pages.timestamps.iter().collect();
                assert_eq!(unique.len(), pages.timestamps.len());
            }
        }
    }

    #[test]
    fn page_holds_the_newest_rows_when_source_timestamps_are_out_of_order() {
        // The last committed entries have the oldest source timestamps, so the
        // first rows of a backward scan do not belong on the first page.
        let directory = TempDir::new().unwrap();
        let mut entries: Vec<_> = (0..10)
            .map(|index| {
                let realtime = PAGING_START_USEC + index * 1_000;
                (realtime, realtime, format!("recent{index}"))
            })
            .collect();
        entries.extend((0..5).map(|index| {
            (
                PAGING_START_USEC + 20_000 + index,
                PAGING_START_USEC - 1_000_000 + index,
                format!("late{index}"),
            )
        }));
        write_timed_test_journal(directory.path(), "late.journal", &entries);

        let response = run_netdata_contract_request(
            directory.path(),
            json!({
                "after": 1_700_000_000,
                "before": 1_800_000_000,
                "last": 5,
                "direction": "backward",
            }),
        );
        assert_eq!(
            response_column_strings(&response, "MESSAGE"),
            ["recent9", "recent8", "recent7", "recent6", "recent5"]
        );
    }

    #[test]
    fn paging_returns_every_row_once_when_files_share_timestamps() {
        let directory = TempDir::new().unwrap();
        let mut want = Vec::new();
        for file in ["a", "b"] {
            let entries: Vec<_> = (0..12)
                .map(|index| {
                    let realtime = PAGING_START_USEC + index / 6;
                    (realtime, realtime, format!("{file}{index}"))
                })
                .collect();
            want.extend(entries.iter().map(|entry| entry.2.clone()));
            write_timed_test_journal(directory.path(), &format!("{file}.journal"), &entries);
        }
        want.sort();
        for direction in [Direction::Backward, Direction::Forward] {
            for page_size in [2, 5, 200] {
                let mut got =
                    collect_netdata_pages(directory.path(), direction, page_size).messages;
                got.sort();
                assert_eq!(got, want, "{direction:?} pages of {page_size}");
            }
        }
    }

    #[test]
    fn tail_returns_all_new_rows_that_share_a_timestamp() {
        let directory = TempDir::new().unwrap();
        let entries: Vec<_> = [(0, "old"), (1, "new0"), (1, "new1"), (1, "new2")]
            .into_iter()
            .map(|(offset, message)| {
                let realtime = PAGING_START_USEC + offset;
                (realtime, realtime, message.to_string())
            })
            .collect();
        write_timed_test_journal(directory.path(), "tail.journal", &entries);
        let response = run_netdata_contract_request(
            directory.path(),
            json!({
                "after": 1_700_000_000,
                "before": 1_800_000_000,
                "data_only": true,
                "tail": true,
                "if_modified_since": PAGING_START_USEC,
                "anchor": PAGING_START_USEC,
            }),
        );
        assert_eq!(
            response_column_strings(&response, "MESSAGE"),
            ["new2", "new1", "new0"]
        );
    }

    #[test]
    fn facet_options_are_ordered_by_value() {
        let ordered = |field: &str, options: &[(&str, &str)]| -> Vec<String> {
            let mut options: Vec<Value> = options
                .iter()
                .map(|(id, name)| json!({"id": id, "name": name}))
                .collect();
            sort_facet_options(field, &mut options);
            options
                .iter()
                .map(|option| option["id"].as_str().unwrap().to_string())
                .collect()
        };
        // Numbers as numbers, whatever the shown name is.
        assert_eq!(
            ordered("_UID", &[("1000", "alice"), ("0", "root"), ("33", "www")]),
            ["0", "33", "1000"]
        );
        // Text without case and leading punctuation.
        assert_eq!(
            ordered(
                "_EXE",
                &[("/usr/b", ""), ("Zed", ""), ("10", ""), ("/bin/a", "")]
            ),
            ["10", "/bin/a", "/usr/b", "Zed"]
        );
        // Ids that mean nothing to a reader, by the text shown for them.
        assert_eq!(
            ordered("MESSAGE_ID", &[("aa", "Unit started"), ("bb", "Boot")]),
            ["bb", "aa"]
        );
    }

    #[test]
    fn default_facets_without_entries_are_not_reported() {
        let directory = TempDir::new().unwrap();
        write_netdata_test_journal(directory.path(), 3);
        let ids = |request: Value| -> Vec<String> {
            run_netdata_contract_request(directory.path(), request)["facets"]
                .as_array()
                .unwrap()
                .iter()
                .map(|facet| facet["id"].as_str().unwrap().to_string())
                .collect()
        };
        let window = json!({"after": 1_699_999_000, "before": 1_700_001_000});
        let defaults = ids(window.clone());
        assert!(defaults.contains(&"PRIORITY".to_string()));
        assert!(!defaults.contains(&"CONTAINER_NAME".to_string()));

        let mut request = window;
        request["facets"] = json!(["CONTAINER_NAME", "PRIORITY"]);
        assert_eq!(ids(request), ["CONTAINER_NAME", "PRIORITY"]);
    }

    fn run_files(files: &[PathBuf], request: Value, state: Option<&mut TestNetdataState>) -> Value {
        let mut options = NetdataFunctionRunOptions::from_timeout_seconds(0);
        options.state = state.map(|state| state as &mut dyn NetdataFunctionState);
        NetdataJournalFunction::systemd_journal_plugin_compatible()
            .run_files_request_json(files.to_vec(), &request, options)
            .map(parsed)
            .expect("run function")
    }

    fn write_payload_test_journal(
        directory: &std::path::Path,
        name: &str,
        entries: &[(u64, &[&str])],
    ) -> PathBuf {
        let path = directory.join(name);
        let repo_file = RepoFile::from_path(&path).expect("repo file");
        let options = JournalFileOptions::new(test_uuid(1), test_uuid(2), test_uuid(3));
        let mut file = JournalFile::<MmapMut>::create(&repo_file, options).expect("create journal");
        let mut writer = JournalWriter::new(&mut file, 1, test_uuid(4)).expect("writer");
        for (realtime, payloads) in entries {
            let payloads: Vec<&[u8]> = payloads.iter().map(|payload| payload.as_bytes()).collect();
            writer
                .add_entry(&mut file, &payloads, *realtime, *realtime)
                .expect("write entry");
        }
        file.sync().expect("sync journal");
        path
    }

    fn facet_counts(response: &Value, field: &str) -> BTreeMap<String, u64> {
        ["facets", "facets_delta"]
            .iter()
            .filter_map(|key| response[key].as_array())
            .flatten()
            .filter(|facet| facet["id"] == field)
            .flat_map(|facet| facet["options"].as_array().expect("options"))
            .map(|option| {
                (
                    option["id"].as_str().expect("id").to_string(),
                    option["count"].as_u64().expect("count"),
                )
            })
            .filter(|(_, count)| *count != 0)
            .collect()
    }

    fn counts(expected: &[(&str, u64)]) -> BTreeMap<String, u64> {
        expected
            .iter()
            .map(|(value, count)| (value.to_string(), *count))
            .collect()
    }

    fn row_times(response: &Value) -> Vec<u64> {
        response["data"]
            .as_array()
            .expect("data")
            .iter()
            .map(|row| row[0].as_u64().expect("timestamp"))
            .collect()
    }

    #[test]
    fn forward_pages_include_a_long_file_that_ends_last() {
        let directory = TempDir::new().unwrap();
        let second = 1_000_000;
        // The files are read in the order they end: a, b, c. File c has entries from the start.
        for (name, count, start, step) in [
            ("a.journal", 100, 0, second),
            ("b.journal", 100, 1_000 * second, second),
            ("c.journal", 100, second / 2, 20 * second),
        ] {
            let start = PAGING_START_USEC + start;
            write_stepped_netdata_test_journal(directory.path(), name, count, start, step);
        }
        let mut request = json!({
            "after": 1_700_000_000, "before": 1_700_010_000,
            "direction": "forward", "data_only": true, "last": 50,
        });
        let mut seen = HashSet::new();
        loop {
            let times = row_times(&run_netdata_contract_request(
                directory.path(),
                request.clone(),
            ));
            let Some(newest) = times.iter().max() else {
                break;
            };
            request["anchor"] = Value::from(*newest);
            seen.extend(times);
        }
        assert_eq!(seen.len(), 300);
    }

    #[test]
    fn tail_counters_cover_everything_after_the_anchor() {
        let directory = TempDir::new().unwrap();
        let (count, step) = (2_000, 1_000_000);
        write_stepped_netdata_test_journal(
            directory.path(),
            "a.journal",
            count,
            PAGING_START_USEC,
            step,
        );
        let anchor = PAGING_START_USEC + 499 * step;
        let response = run_netdata_contract_request(
            directory.path(),
            json!({
                "after": 1_700_000_000, "before": 1_700_010_000,
                "data_only": true, "delta": true, "tail": true, "last": 20,
                "anchor": anchor, "if_modified_since": anchor,
                "facets": ["PRIORITY"], "histogram": "PRIORITY",
            }),
        );
        assert_eq!(row_times(&response).len(), 20);
        assert_eq!(response["items_delta"]["matched"], 1_500);
        assert_eq!(facet_counts(&response, "PRIORITY"), counts(&[("6", 1_500)]));
    }

    #[test]
    fn a_page_far_from_the_start_of_a_sampled_scan_is_not_skipped() {
        let request = NetdataRequest::parse(
            &json!({"anchor": 1_700_000_500_000_000_u64, "last": 2,
                "after": 1_700_000_000, "before": 1_700_001_000}),
            &NetdataFunctionConfig::systemd_journal(),
        )
        .expect("parse request");
        let mut window = NetdataPageWindow::for_request(&request);
        let anchor = request.anchor.expect("anchor");
        assert!(window.candidate_to_keep(anchor + 1));
        window.observe(anchor - 10);
        window.observe(anchor - 20);
        assert!(window.candidate_to_keep(anchor - 15));
        assert!(!window.candidate_to_keep(anchor + 1));
        assert!(!window.candidate_to_keep(anchor - 30));
    }

    #[test]
    fn selections_on_several_fields_count_only_the_selected_entries() {
        let directory = TempDir::new().unwrap();
        let entries: [(u64, &[&str]); 5] = [
            (PAGING_START_USEC, &["A=1", "B=1", "C=x"]),
            (PAGING_START_USEC + 1, &["A=1", "B=2", "C=x"]),
            (PAGING_START_USEC + 2, &["A=2", "B=1", "C=y"]),
            (PAGING_START_USEC + 3, &["A=1", "B=1", "C=y"]),
            (PAGING_START_USEC + 4, &["A=3", "C=x"]),
        ];
        write_payload_test_journal(directory.path(), "a.journal", &entries);
        let mut request = json!({
            "after": 1_700_000_000, "before": 1_700_000_200,
            "facets": ["C"], "selections": {"A": ["1"], "B": ["1"]},
        });
        let response = run_netdata_contract_request(directory.path(), request.clone());
        assert_eq!(row_times(&response).len(), 2);
        assert_eq!(facet_counts(&response, "A"), counts(&[("1", 2)]));
        assert_eq!(facet_counts(&response, "B"), counts(&[("1", 2)]));
        assert_eq!(facet_counts(&response, "C"), counts(&[("x", 1), ("y", 1)]));

        request["slice"] = Value::from(false);
        let response = run_netdata_contract_request(directory.path(), request);
        assert_eq!(row_times(&response).len(), 2);
        assert_eq!(facet_counts(&response, "A"), counts(&[("1", 2), ("2", 1)]));
        assert_eq!(facet_counts(&response, "B"), counts(&[("1", 2), ("2", 1)]));
    }

    #[test]
    fn a_field_counts_and_shows_its_last_value() {
        let directory = TempDir::new().unwrap();
        let entries: [(u64, &[&str]); 3] = [
            (
                PAGING_START_USEC,
                &["UNIT=first", "UNIT=last", "PRIORITY=6"],
            ),
            (PAGING_START_USEC + 1, &["UNIT=", "PRIORITY=6"]),
            (PAGING_START_USEC + 2, &["PRIORITY=6"]),
        ];
        write_payload_test_journal(directory.path(), "a.journal", &entries);
        let response = run_netdata_contract_request(
            directory.path(),
            json!({
                "after": 1_700_000_000, "before": 1_700_000_200,
                "facets": ["UNIT"], "histogram": "UNIT",
            }),
        );
        assert_eq!(facet_counts(&response, "UNIT"), counts(&[("last", 1)]));
        let unit = response["columns"]["UNIT"]["index"]
            .as_u64()
            .expect("index") as usize;
        let shown: Vec<&Value> = response["data"]
            .as_array()
            .expect("data")
            .iter()
            .map(|row| &row[unit])
            .collect();
        assert_eq!(shown, [&Value::Null, &Value::Null, &Value::from("last")]);
        let result = &response["histogram"]["chart"]["result"];
        let labels = result["labels"].as_array().expect("labels");
        let count = |label: &str| -> u64 {
            let index = labels.iter().position(|value| value == label);
            let index = index.unwrap_or_else(|| panic!("{label} is not in {labels:?}"));
            result["data"]
                .as_array()
                .expect("points")
                .iter()
                .filter_map(|point| point[index][0].as_u64())
                .sum()
        };
        assert_eq!((count("first"), count("last"), count("-")), (0, 1, 2));
        assert!(!labels.contains(&Value::from("")));
    }

    #[test]
    fn last_modified_is_the_newest_scanned_entry() {
        let directory = TempDir::new().unwrap();
        write_netdata_test_journal(directory.path(), 5);
        let response = run_netdata_contract_request(
            directory.path(),
            json!({
                "after": 1_699_999_000, "before": 1_700_001_000, "query": "no such text",
            }),
        );
        assert_eq!(row_times(&response).len(), 0);
        assert_eq!(response["last_modified"], 1_700_000_000_000_004_u64);
    }

    #[test]
    fn no_selected_source_is_every_source() {
        let directory = TempDir::new().unwrap();
        write_netdata_test_journal(directory.path(), 5);
        let window = json!({
            "after": 1_699_999_000, "before": 1_700_001_000,
            "selections": {"__logs_sources": []},
        });
        let response = run_netdata_contract_request(directory.path(), window);
        assert_eq!(row_times(&response).len(), 5);
    }

    #[test]
    fn repeated_facets_are_one_and_impossible_field_names_are_refused() {
        let parse = |request: Value| {
            NetdataRequest::parse(&request, &NetdataFunctionConfig::systemd_journal())
        };
        let request = parse(json!({"facets": ["A", "B", "A"], "selections": {"B": ["1"]}}));
        assert_eq!(
            request.expect("parse request").facets,
            [b"A".to_vec(), b"B".to_vec()]
        );
        for request in [
            json!({"facets": ["A", ""]}),
            json!({"facets": ["A=B"]}),
            json!({"histogram": "A=B"}),
            json!({"selections": {"A=B": ["1"]}}),
        ] {
            assert!(parse(request.clone()).is_err(), "{request}");
        }
    }

    #[test]
    fn a_damaged_entry_costs_only_itself() {
        let directory = TempDir::new().unwrap();
        let count = 200;
        write_netdata_test_journal(directory.path(), count);
        let path = directory.path().join("netdata-api-test.journal");
        let healthy = std::fs::read(&path).unwrap();
        let time = 1_700_000_000_000_100_u64.to_le_bytes();
        // Type 3 objects are entries, and their time is 24 bytes after their start.
        let entry = (0..healthy.len() - 32)
            .step_by(8)
            .find(|offset| healthy[*offset] == 3 && healthy[offset + 24..offset + 32] == time)
            .expect("entry");
        let damages: [(usize, &[u8]); 4] =
            [(0, &[9]), (8, &[0; 8]), (24, &[0; 8]), (0, &[0xff; 64])];
        for (at, bytes) in damages {
            let mut damaged = healthy.clone();
            damaged[entry + at..entry + at + bytes.len()].copy_from_slice(bytes);
            std::fs::write(&path, damaged).unwrap();
            for direction in ["backward", "forward"] {
                for selections in [json!({}), json!({"PRIORITY": ["6"]})] {
                    let response = run_netdata_contract_request(
                        directory.path(),
                        json!({
                            "after": 1_699_999_000, "before": 1_700_001_000, "last": 500,
                            "direction": direction, "selections": selections,
                            "facets": ["PRIORITY"],
                        }),
                    );
                    let case = format!("{at} {direction} {selections}");
                    assert_eq!(response["status"], 200, "{case}");
                    assert_eq!(row_times(&response).len(), count - 1, "{case}");
                    assert_eq!(
                        facet_counts(&response, "PRIORITY"),
                        counts(&[("6", count as u64 - 1)]),
                        "{case}"
                    );
                    assert_eq!(
                        response["_stats"]["sdk_explorer"]["damaged_entries"], 1,
                        "{case}"
                    );
                }
            }
        }
    }

    /// The offset of each array of the main entry list, and the offsets of its items.
    fn entry_arrays(bytes: &[u8]) -> Vec<(usize, Vec<usize>)> {
        array_items(bytes, le64(bytes, 176), le64(bytes, 152))
    }

    /// The same for the entries that have a value. The first entry of a value is not in an array.
    fn value_arrays(bytes: &[u8], payload: &[u8]) -> Vec<(usize, Vec<usize>)> {
        let payload = bytes
            .windows(payload.len())
            .position(|window| window == payload);
        let data = payload.expect("value") - 64;
        array_items(bytes, le64(bytes, data + 48), le64(bytes, data + 56) - 1)
    }

    fn le64(bytes: &[u8], at: usize) -> usize {
        u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap()) as usize
    }

    fn array_items(bytes: &[u8], mut array: usize, mut left: usize) -> Vec<(usize, Vec<usize>)> {
        let mut arrays = Vec::new();
        while left > 0 {
            let items = (le64(bytes, array + 8) - 24) / 8;
            let used = items.min(left);
            arrays.push((array, (0..used).map(|item| array + 24 + item * 8).collect()));
            left -= used;
            array = le64(bytes, array + 16);
        }
        arrays
    }

    /// One entry each second, with four priorities and three units.
    fn write_priorities_journal(path: &Path, count: u64, step: impl Fn(u64) -> u64) {
        let repo_file = RepoFile::from_path(path).unwrap();
        let options = JournalFileOptions::new(test_uuid(1), test_uuid(2), test_uuid(3));
        let mut file = JournalFile::<MmapMut>::create(&repo_file, options).unwrap();
        let mut writer = JournalWriter::new(&mut file, 1, test_uuid(4)).unwrap();
        for index in 0..count {
            let time = 1_700_000_000_000_000 + (index + step(index)) * 1_000_000;
            let priority = format!("PRIORITY={}", index % 4);
            let unit = format!("UNIT=u{}", index % 3);
            let payloads = [priority.as_bytes(), unit.as_bytes()];
            writer
                .add_entry(&mut file, &payloads, time, index + 1)
                .unwrap();
        }
        file.sync().unwrap();
    }

    #[test]
    fn missing_items_in_the_list_of_a_value_count_as_damage() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join("netdata-api-test.journal");
        write_priorities_journal(&path, 900, |_| 0);
        let mut damaged = std::fs::read(&path).unwrap();
        let arrays = value_arrays(&damaged, b"PRIORITY=3");
        let (_, items) = &arrays[arrays.len() - 2];
        for item in &items[20..40] {
            damaged[*item..item + 8].fill(0);
        }
        std::fs::write(&path, damaged).unwrap();
        for direction in ["backward", "forward"] {
            let selections = json!({"PRIORITY": ["3"]});
            let response = damage_query(directory.path(), direction, &selections);
            assert_eq!(response["items"]["matched"], 225 - 20, "{direction}");
            let damaged = &response["_stats"]["sdk_explorer"]["damaged_entries"];
            assert_eq!(*damaged, 20, "{direction}");
        }
    }

    #[test]
    fn every_pass_over_a_damaged_file_reads_the_same_entries() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join("netdata-api-test.journal");
        write_priorities_journal(&path, 1500, |_| 0);
        let healthy = std::fs::read(&path).unwrap();
        let arrays = entry_arrays(&healthy);
        let (array, items) = &arrays[arrays.len() - 2];
        let mut looped = healthy.clone();
        looped[array + 16..array + 24].copy_from_slice(&(*array as u64).to_le_bytes());
        let mut holes = healthy;
        for item in &items[100..400] {
            holes[*item..item + 8].fill(0);
        }
        let start = 1_700_000_000;
        for (name, bytes) in [("loop", looped), ("holes", holes)] {
            std::fs::write(&path, bytes).unwrap();
            for direction in ["backward", "forward"] {
                for (after, before) in [(0, 1500), (750, 1500), (0, 599)] {
                    let expected = (after..=before)
                        .filter(|index| *index < 1500 && index % 4 == 3 && index % 3 != 0)
                        .count();
                    let response = run_netdata_contract_request(
                        directory.path(),
                        json!({
                            "after": start + after, "before": start + before, "last": 500,
                            "direction": direction, "slice": false, "facets": ["PRIORITY"],
                            "selections": {"PRIORITY": ["3"], "UNIT": ["u1", "u2"]},
                        }),
                    );
                    let case = format!("{name} {direction} {after}");
                    assert_eq!(row_times(&response).len(), expected, "{case}");
                    assert_eq!(
                        facet_counts(&response, "PRIORITY")["3"],
                        expected as u64,
                        "{case}"
                    );
                }
            }
        }
    }

    #[test]
    fn a_clock_step_that_misleads_the_main_list_does_not_hide_selected_entries() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join("netdata-api-test.journal");
        let count = 3000;
        let mut tested = 0;
        for ahead in (0..count - 400).step_by(97) {
            let stepped = ahead..ahead + 200;
            write_priorities_journal(&path, count, |index| {
                if stepped.contains(&index) { 86_400 } else { 0 }
            });
            let bytes = std::fs::read(&path).unwrap();
            let offsets: Vec<_> = entry_arrays(&bytes)
                .iter()
                .flat_map(|(_, items)| items)
                .map(|item| le64(&bytes, *item))
                .collect();
            let misled = |arrays: &[(usize, Vec<usize>)]| {
                arrays
                    .iter()
                    .flat_map(|(_, items)| [items[0], items[items.len() - 1]])
                    .map(|item| offsets.binary_search(&le64(&bytes, item)).unwrap() as u64)
                    .any(|index| stepped.contains(&index))
            };
            if !misled(&entry_arrays(&bytes)) || misled(&value_arrays(&bytes, b"PRIORITY=3")) {
                continue;
            }
            tested += 1;
            let end = 1_700_000_000 + count;
            for direction in ["backward", "forward"] {
                let response = run_netdata_contract_request(
                    directory.path(),
                    json!({
                        "after": end - 100, "before": end, "last": 200, "direction": direction,
                        "selections": {"PRIORITY": ["3"]},
                    }),
                );
                assert_eq!(row_times(&response).len(), 25, "{ahead} {direction}");
            }
        }
        assert!(tested > 2, "{tested}");
    }

    #[test]
    fn many_damaged_entries_are_passed_quickly_and_the_query_can_stop() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join("netdata-api-test.journal");
        let count = 20_000;
        write_priorities_journal(&path, count, |_| 0);
        let healthy = std::fs::read(&path).unwrap();
        let entries: Vec<_> = entry_arrays(&healthy)
            .iter()
            .flat_map(|(_, items)| items)
            .map(|item| le64(&healthy, *item))
            .collect();
        let run = |lost: std::ops::Range<usize>| {
            let mut damaged = healthy.clone();
            for entry in &entries[lost] {
                damaged[*entry..entry + 64].fill(0);
            }
            std::fs::write(&path, damaged).unwrap();
            let checks = Cell::new(0);
            let cancelled = || {
                checks.set(checks.get() + 1);
                false
            };
            let mut options = NetdataFunctionRunOptions::from_timeout_seconds(0);
            options.cancellation_callback = Some(&cancelled);
            let start = Instant::now();
            let response = NetdataJournalFunction::systemd_journal_plugin_compatible()
                .run_files_request_json(
                    vec![path.clone()],
                    &json!({"after": 1_699_999_000, "before": 1_700_100_000, "last": 5}),
                    options,
                )
                .map(parsed)
                .expect("run function");
            (response, checks.get(), start.elapsed())
        };
        let (response, _, elapsed) = run(10_000..19_000);
        assert_eq!(response["items"]["matched"], count - 9_000);
        // One walk over all the entries for each damaged one takes minutes.
        assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");

        let (_, checks_of_few_steps, _) = run(1..20_000);
        assert!(checks_of_few_steps >= 2, "{checks_of_few_steps}");
    }

    fn damage_query(directory: &Path, direction: &str, selections: &Value) -> Value {
        run_netdata_contract_request(
            directory,
            json!({
                "after": 1_699_999_000, "before": 1_700_001_000, "last": 500,
                "direction": direction, "selections": selections, "facets": ["PRIORITY"],
            }),
        )
    }

    #[test]
    fn missing_items_of_an_entry_array_cost_only_themselves() {
        let directory = TempDir::new().unwrap();
        let count = 400;
        write_netdata_test_journal(directory.path(), count);
        let path = directory.path().join("netdata-api-test.journal");
        let healthy = std::fs::read(&path).unwrap();
        let arrays = entry_arrays(&healthy);
        assert!(arrays.len() > 3, "{}", arrays.len());
        let items: Vec<_> = arrays
            .iter()
            .flat_map(|(_, items)| items)
            .copied()
            .collect();
        let second = arrays[0].1.len();
        for missing in [
            0..1,
            second - 1..second + 2,
            second..second + arrays[1].1.len(),
            150..250,
            count - 1..count,
        ] {
            let mut damaged = healthy.clone();
            for item in &items[missing.clone()] {
                damaged[*item..item + 8].fill(0);
            }
            std::fs::write(&path, damaged).unwrap();
            for direction in ["backward", "forward"] {
                let response = damage_query(directory.path(), direction, &json!({}));
                assert_eq!(
                    row_times(&response).len(),
                    count - missing.len(),
                    "{missing:?} {direction}"
                );
                // The entries of a value have their own list.
                let selections = json!({"PRIORITY": ["6"]});
                let response = damage_query(directory.path(), direction, &selections);
                assert_eq!(row_times(&response).len(), count, "{missing:?} {direction}");
            }
        }
    }

    #[test]
    fn a_clock_that_moved_back_does_not_hide_the_newest_entries() {
        let directory = TempDir::new().unwrap();
        let path = directory.path().join("netdata-api-test.journal");
        let (start, count) = (1_700_000_000_000_000_u64, 3000);
        let mut tested = 0;
        for ahead in (0..count - 400).step_by(173) {
            let repo_file = RepoFile::from_path(&path).unwrap();
            let options = JournalFileOptions::new(test_uuid(1), test_uuid(2), test_uuid(3));
            let mut file = JournalFile::<MmapMut>::create(&repo_file, options).unwrap();
            let mut writer = JournalWriter::new(&mut file, 1, test_uuid(4)).unwrap();
            for index in 0..count {
                let step = if (ahead..ahead + 300).contains(&index) {
                    86_400
                } else {
                    0
                };
                let time = start + (index + step) * 1_000_000;
                writer
                    .add_entry(&mut file, &[b"PRIORITY=6"], time, index + 1)
                    .unwrap();
            }
            file.sync().unwrap();
            // The ends of the arrays guide the search, in libsystemd too.
            let mut first = 0;
            let misled = entry_arrays(&std::fs::read(&path).unwrap())
                .iter()
                .any(|(_, items)| {
                    let last = first + items.len() as u64 - 1;
                    let ends = [std::mem::replace(&mut first, last + 1), last];
                    ends.iter().any(|end| (ahead..ahead + 300).contains(end))
                });
            if misled {
                continue;
            }
            tested += 1;
            let end = 1_700_000_000 + count;
            for selections in [json!({}), json!({"PRIORITY": ["6"]})] {
                let response = run_netdata_contract_request(
                    directory.path(),
                    json!({
                        "after": end - 100, "before": end, "last": 200, "selections": selections,
                    }),
                );
                assert_eq!(row_times(&response).len(), 100, "{ahead} {selections}");
            }
        }
        assert!(tested > 5, "{tested}");
    }

    #[test]
    fn a_damaged_entry_array_hides_only_the_later_ones() {
        let directory = TempDir::new().unwrap();
        let count = 400;
        write_netdata_test_journal(directory.path(), count);
        let path = directory.path().join("netdata-api-test.journal");
        let healthy = std::fs::read(&path).unwrap();
        let arrays = entry_arrays(&healthy);
        let before: usize = arrays[..2].iter().map(|(_, items)| items.len()).sum();
        let array = arrays[2].0;
        let back = (arrays[0].0 as u64).to_le_bytes();
        let damages: [(&str, usize, &[u8]); 4] = [
            ("empty header", array, &[0; 24]),
            ("no size", array + 8, &[0; 8]),
            ("other type", array, &[1]),
            ("link back", arrays[1].0 + 16, &back),
        ];
        for (name, at, bytes) in damages {
            let mut damaged = healthy.clone();
            damaged[at..at + bytes.len()].copy_from_slice(bytes);
            std::fs::write(&path, damaged).unwrap();
            for direction in ["backward", "forward"] {
                let response = damage_query(directory.path(), direction, &json!({}));
                assert_eq!(row_times(&response).len(), before, "{name} {direction}");
                assert_eq!(response["partial"], true, "{name} {direction}");
            }
        }
    }

    #[test]
    fn files_of_several_directories_are_one_result() {
        let (first, second) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        write_named_netdata_test_journal(first.path(), "a.journal", 2, PAGING_START_USEC);
        write_named_netdata_test_journal(second.path(), "b.journal", 3, PAGING_START_USEC + 10);
        let files = [
            first.path().join("a.journal"),
            second.path().join("b.journal"),
        ];
        let response = run_files(
            &files,
            json!({"after": 1_700_000_000, "before": 1_800_000_000}),
            None,
        );
        assert_eq!(response["status"], 200);
        assert_eq!(response["partial"], false);
        assert_eq!(response["items"]["matched"], 5);
        let names: Vec<_> = response["_journal_files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|file| (file["_filename"].clone(), file["rows_useful"].clone()))
            .collect();
        assert_eq!(
            names,
            [
                (json!(files[1].display().to_string()), json!(3)),
                (json!(files[0].display().to_string()), json!(2)),
            ]
        );
    }

    #[test]
    fn unreadable_files_make_the_result_partial_and_fail_it_when_none_is_left() {
        let directory = TempDir::new().unwrap();
        write_named_netdata_test_journal(directory.path(), "good.journal", 2, PAGING_START_USEC);
        let (good, bad) = (
            directory.path().join("good.journal"),
            directory.path().join("bad.journal"),
        );
        std::fs::write(&bad, b"not a journal").unwrap();
        let request = json!({"after": 1_700_000_000, "before": 1_900_000_000});

        let response = run_files(&[good, bad.clone()], request.clone(), None);
        assert_eq!(response["status"], 200);
        assert_eq!(response["partial"], true);
        assert_eq!(response["items"]["matched"], 2);

        let response = run_files(&[bad], request.clone(), None);
        assert_eq!(response["status"], 500);

        let response = run_files(&[], request, None);
        assert_eq!(response["status"], 200);
        assert_eq!(response["data"], json!([]));
    }

    #[test]
    fn sources_are_selected_by_name_or_wildcard() {
        for (pattern, name, want) in [
            ("remote-a", "remote-a", true),
            ("remote-a", "remote-ab", false),
            ("remote-*", "remote-ab", true),
            ("*-ab", "remote-ab", true),
            ("r*te*b", "remote-ab", true),
            ("r*x*b", "remote-ab", false),
            ("*", "", true),
            ("ab*b", "ab", false),
        ] {
            assert_eq!(wildcard_matches(pattern, name), want, "{pattern} {name}");
        }
    }

    #[test]
    fn known_file_times_are_used_without_opening_the_file() {
        let missing = Path::new("/nonexistent/system.journal");
        let metadata = NetdataJournalFileMetadata {
            file_last_modified_usec: Some(30),
            msg_first_realtime_usec: Some(10),
            msg_last_realtime_usec: Some(20),
            ..NetdataJournalFileMetadata::default()
        };
        let info = journal_file_order_info(missing, ReaderOptions::snapshot(), Some(&metadata));
        assert_eq!(
            (info.msg_first_realtime_usec, info.msg_last_realtime_usec),
            (10, 20)
        );
    }

    #[test]
    fn request_members_may_be_text_but_not_of_a_wrong_type() {
        let config = NetdataFunctionConfig::systemd_journal();
        let parse = |request: Value| NetdataRequest::parse(&request, &config);
        let request = parse(json!({
            "after": "-600", "before": null, "last": "7", "slice": "no", "sampling": 5.0,
            "query": 12, "selections": {"query": "ignored", "PRIORITY": ["3"]},
        }))
        .unwrap();
        assert_eq!(request.limit, 7);
        assert!(!request.slice);
        assert_eq!(request.echo["sampling"], 5);
        assert_eq!(request.echo["query"], "12");
        assert_eq!(request.filters.len(), 1);

        for (request, message) in [
            (json!([]), "the request payload is not a JSON object"),
            (json!({"last": -1}), "invalid value -1 for 'last'"),
            (json!({"after": "x"}), "invalid value \"x\" for 'after'"),
            (
                json!({"tail": "maybe"}),
                "invalid value \"maybe\" for 'tail'",
            ),
            (json!({"info": {}}), "invalid value {} for 'info'"),
            (json!({"facets": "a"}), "member 'facets' is not an array"),
            (
                json!({"facets": ["a", 1]}),
                "facets array item 1 is not a string",
            ),
            (
                json!({"selections": []}),
                "member 'selections' is not an object",
            ),
            (
                json!({"selections": {"A": "b"}}),
                "selection 'A' is not an array",
            ),
            (
                json!({"selections": {"A": [1]}}),
                "selection 'A' array item 0 is not a string",
            ),
        ] {
            assert_eq!(parse(request).unwrap_err(), message);
        }
        let response = run_files(&[], json!({"last": -1}), None);
        assert_eq!(response["status"], 400);
    }

    #[test]
    fn source_names_are_short_and_have_no_special_characters() {
        let source = |path: &str| journal_file_source(Path::new(path)).1;
        assert_eq!(
            source("/var/log/journal/remote/remote-a b,c@1-2-3.journal").as_deref(),
            Some("remote-a_b_c")
        );
        assert_eq!(source("/var/log/journal/remote/other.journal"), None);
        assert_eq!(
            source("/var/log/journal/0123.my|space/system.journal").as_deref(),
            Some("namespace-my_space")
        );
        let long = format!("/var/log/journal/remote/remote-{}.journal", "é".repeat(80));
        assert_eq!(source(&long).unwrap().len(), 63);
    }

    #[test]
    fn values_are_cut_at_the_length_of_the_plugin() {
        let directory = TempDir::new().unwrap();
        let fits = "a".repeat(NETDATA_FACET_MAX_VALUE_LENGTH);
        let inside_a_character = format!("{}é", "b".repeat(NETDATA_FACET_MAX_VALUE_LENGTH - 1));
        let payloads: Vec<[String; 2]> = [&fits, &format!("{fits}needle"), &inside_a_character]
            .iter()
            .map(|value| [format!("MESSAGE={value}"), format!("UNIT={value}")])
            .collect();
        let payloads: Vec<Vec<&str>> = payloads
            .iter()
            .map(|fields| fields.iter().map(String::as_str).collect())
            .collect();
        let entries: Vec<(u64, &[&str])> = payloads
            .iter()
            .zip(PAGING_START_USEC..)
            .map(|(fields, realtime)| (realtime, fields.as_slice()))
            .collect();
        write_payload_test_journal(directory.path(), "a.journal", &entries);
        let run = |query: &str| {
            run_netdata_contract_request(
                directory.path(),
                json!({
                    "after": 1_699_999_000, "before": 1_700_001_000, "query": query,
                    "facets": ["UNIT"], "histogram": "UNIT",
                }),
            )
        };

        let response = run("");
        let cut_character = format!("{}\u{fffd}", &inside_a_character[..fits.len() - 1]);
        let column = response_column_strings(&response, "MESSAGE");
        assert!(column == [cut_character.as_str(), &fits, &fits]);
        let expected = counts(&[(&fits, 2), (&cut_character, 1)]);
        assert!(facet_counts(&response, "UNIT") == expected);
        assert_eq!(response_histogram_total(&response, "histogram", &fits), 2);

        // The text that was cut off cannot be found.
        assert_eq!(run("needle")["items"]["matched"], 0);
        assert_eq!(run("!needle|aaa")["items"]["matched"], 2);
    }

    #[test]
    fn a_deadline_that_moves_is_followed() {
        let directory = TempDir::new().unwrap();
        write_named_netdata_test_journal(directory.path(), "a.journal", 2, PAGING_START_USEC);
        let request = json!({"after": 1_700_000_000, "before": 1_900_000_000});
        let run = |deadline: &dyn Fn() -> Instant| {
            NetdataJournalFunction::systemd_journal_plugin_compatible()
                .run_directory_request_json_with_options(
                    directory.path(),
                    &request,
                    NetdataFunctionRunOptions {
                        timeout: Some(Duration::ZERO),
                        deadline_callback: Some(deadline),
                        ..NetdataFunctionRunOptions::default()
                    },
                )
                .map(parsed)
                .unwrap()
        };
        let response = run(&|| Instant::now() + Duration::from_secs(5));
        assert_eq!(response["partial"], false);
        let past = Instant::now();
        let response = run(&|| past);
        assert_eq!(response["partial"], true);
        assert_eq!(response["message"]["status"], "warning");
    }
}
