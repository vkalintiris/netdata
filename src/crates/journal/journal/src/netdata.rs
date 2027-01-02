use crate::directory::is_journal_file_name;
use crate::explorer::{
    ExplorerSamplingState, empty_histogram_for_query, histogram_bucket_count_for_query,
};
use crate::{
    ExplorerControl, ExplorerFieldMode, ExplorerProgress, ExplorerQuery, ExplorerResult,
    ExplorerRow, ExplorerSampling, ExplorerStats, ExplorerStopReason, ExplorerStrategy, FileHeader,
    FileReader, ReaderOptions, Result, SdkError,
};
use chrono::{DateTime, Utc};
use logs_query::{
    ALL_SOURCES, Answer, AnswerDetails, ColumnStyle, Columns, Direction, FULL_PAGE_CHECK_ROWS,
    Facets, Fields, Found, HISTOGRAM_SLOTS, Histogram, Items, LogsFunction, MAX_VALUE_LENGTH,
    Message, NoteStatus, OptionOrder, PageCounter, PageCounts, Presentation, Request, SearchTerm,
    SourceChoices, SourceFacts, TableRow, UNSET_VALUE, add_facet_count, cut_value, info_answer,
    last_value,
};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
#[cfg(unix)]
use std::ffi::CStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};

pub use logs_query::{Answer as NetdataFunctionResponse, Scope as DisplayScope};

const DEFAULT_FUNCTION_HELP: &str = "View, search and analyze systemd journal entries.";
const DEFAULT_FUNCTION_NAME: &str = "systemd-journal";
const DEFAULT_SOURCE_SELECTOR_NAME: &str = "Journal Sources";
const DEFAULT_SOURCE_SELECTOR_HELP: &str = "Select the logs source to query";
const EFFECTIVELY_DISABLED_TIMEOUT_SECONDS: u64 = 100 * 365 * 24 * 60 * 60;
const NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC: u64 = 5_000_000;
const NETDATA_JOURNAL_VS_REALTIME_DELTA_MAX_USEC: u64 = 2 * 60 * 1_000_000;
const NETDATA_MAX_DIRECTORY_SCAN_DEPTH: usize = 64;
const NETDATA_MAX_DIRECTORY_SCAN_COUNT: usize = 8192;
const SOURCE_TYPE_ALL: u64 = ALL_SOURCES;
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

/// The groups that sources are selected by, in the order in which they are listed.
const SOURCE_GROUPS: &[(&str, u64)] = &[
    ("all", SOURCE_TYPE_ALL),
    ("all-local-logs", SOURCE_TYPE_LOCAL_ALL),
    ("all-local-namespaces", SOURCE_TYPE_LOCAL_NAMESPACE),
    ("all-local-system-logs", SOURCE_TYPE_LOCAL_SYSTEM),
    ("all-local-user-logs", SOURCE_TYPE_LOCAL_USER),
    ("all-remote-systems", SOURCE_TYPE_REMOTE_ALL),
    ("all-uncategorized", SOURCE_TYPE_LOCAL_OTHER),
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

impl NetdataFunctionConfig {
    fn logs_function(&self) -> LogsFunction {
        LogsFunction {
            help: self.function_help.clone(),
            source_selector_name: self.source_selector_name.clone(),
            source_selector_help: self.source_selector_help.clone(),
            source_noun: ("files", "files"),
            source_groups: SOURCE_GROUPS,
            default_facets: self.default_facets.clone(),
            default_columns: self.default_view_keys.clone(),
            default_histogram: self.default_histogram.clone(),
            has_slice: true,
            filter_value: normalize_filter_value,
            check_field: check_field_name,
            unreadable: "Failed to open systemd journal file.",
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

    fn row_options(&self, fields: &Fields) -> Value {
        if let Some(priority) = last_value(fields, "PRIORITY") {
            return json!({ "severity": priority_to_row_severity(priority) });
        }
        json!({ "severity": "normal" })
    }
}

/// How a profile shows journal entries, with what it has to know about the host.
struct JournalPresentation<'a, P> {
    profile: &'a P,
    context: DisplayContext,
}

impl<P: NetdataFunctionProfile> Presentation for JournalPresentation<'_, P> {
    fn column(&self, field: &str) -> ColumnStyle {
        ColumnStyle {
            visible: matches!(field, "_HOSTNAME" | "ND_JOURNAL_PROCESS" | "MESSAGE"),
            is_facet: systemd_column_is_facet(field),
            full_width: field == "MESSAGE",
            expanded_filter: matches!(field, "PRIORITY" | "SYSLOG_FACILITY" | "MESSAGE_ID"),
            is_xml: false,
        }
    }

    fn value(&self, scope: DisplayScope, field: &str, value: &[u8]) -> Value {
        self.profile
            .field_display_value(&self.context, scope, field, value)
    }

    fn option_name(&self, field: &str, value: &[u8]) -> String {
        self.profile.facet_option_name(&self.context, field, value)
    }

    fn option_order(&self, field: &str) -> OptionOrder {
        match field {
            "MESSAGE_ID" | "_BOOT_ID" | "SYSLOG_FACILITY" => OptionOrder::Name,
            _ => OptionOrder::Value,
        }
    }

    fn row_options(&self, fields: &Fields) -> Value {
        self.profile.row_options(fields)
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
        let function = self.config.logs_function();
        let request = match Request::parse(request, &function) {
            Ok(request) => request,
            Err(message) => return Ok(Answer::error(400, &message)),
        };
        let paths = collection.files;
        if request.info {
            return Ok(self.info_response(&function, request.echo, &paths, options));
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
        if let Some(response) = unusable_result_response(&function, &request, &combined) {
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
        Ok(self.query_response(&function, &request, &annotation_paths, combined, options))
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
        request: &Request,
        deadline: Option<&dyn Fn() -> Instant>,
        options: &mut NetdataFunctionRunOptions<'_>,
    ) -> Result<CombinedResult> {
        let query = explorer_query(
            request,
            files.len() as u64,
            None,
            NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC,
        );
        let mut combined = CombinedResult::default();
        let page_window = RefCell::new(PageCounter::for_request(request));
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
            let query = file_query(request, files.len(), reader.header(), &file.order);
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
        combined.page_counters = page_window.into_inner().counters();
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
                combined.record_file_error(path, &err);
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
        request: &Request,
        query: &ExplorerQuery,
        deadline: Option<&dyn Fn() -> Instant>,
        options: &mut NetdataFunctionRunOptions<'_>,
        combined: &CombinedResult,
        page_window: &RefCell<PageCounter>,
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
        function: &LogsFunction,
        echo: Value,
        paths: &[PathBuf],
        options: &NetdataFunctionRunOptions<'_>,
    ) -> NetdataFunctionResponse {
        let mut choices = SourceChoices::new(function.source_groups);
        for path in paths {
            let metadata = file_metadata(options, path);
            let Some(facts) = source_facts(path, self.config.reader_options, metadata.as_ref())
            else {
                continue;
            };
            let source_type = metadata
                .as_ref()
                .and_then(|metadata| metadata.source_type)
                .unwrap_or_else(|| journal_file_source_type(path));
            let source_name = metadata
                .as_ref()
                .and_then(|metadata| metadata.source_name.clone())
                .or_else(|| journal_file_exact_source_name(path));
            choices.add(source_type, source_name.as_deref(), &facts);
        }
        let sources = choices.options(function.source_noun);
        info_answer(function, echo, sources_version(options), sources)
    }

    fn query_response(
        &self,
        function: &LogsFunction,
        request: &Request,
        annotation_paths: &[PathBuf],
        mut combined: CombinedResult,
        options: &NetdataFunctionRunOptions<'_>,
    ) -> NetdataFunctionResponse {
        let histogram = query_histogram(request, &mut combined);
        let found = Found {
            request,
            function,
            rows: &combined.rows,
            facets: &combined.facets,
            fields: &combined.column_fields,
        };
        let mut presentation = JournalPresentation {
            profile: &self.profile,
            context: DisplayContext::default(),
        };
        let columns = found.columns(&presentation);
        let boot_ids = response_boot_ids(
            &columns,
            &combined.rows,
            &combined.facets,
            histogram.as_ref(),
        );
        let state = options.state.as_deref();
        presentation.context = DisplayContext {
            boot_first_realtime: boots_first_realtime(
                annotation_paths,
                self.config.reader_options,
                boot_ids,
                state,
            ),
            user_names: state.map(|state| state.user_names()).unwrap_or_default(),
            group_names: state.map(|state| state.group_names()).unwrap_or_default(),
            ..DisplayContext::default()
        };
        let stats = &combined.stats;
        let details = AnswerDetails {
            sources_version: sources_version(options),
            source_reports: ("_journal_files", std::mem::take(&mut combined.file_reports)),
            stats: json!({
                "files_read": combined.matched_files,
                "files_skipped": combined.skipped_files,
                "file_errors": &combined.file_errors,
                "sdk_explorer": stats,
            }),
            is_partial: combined.partial,
            message: query_message(
                combined.timed_out,
                combined.partial && !combined.timed_out,
                state.is_none_or(|state| state.is_scan_complete()),
                stats,
            ),
            last_modified_usec: stats.last_realtime_usec,
            sampling: combined.sampling_enabled.then(|| {
                json!({
                    "sampled": stats.sampling_sampled,
                    "unsampled": stats.sampling_unsampled,
                    "estimated": stats.sampling_estimated,
                })
            }),
            items: Items {
                examined: stats.rows_examined,
                page: combined.page_counters,
                unsampled: stats.rows_unsampled,
                estimated: stats.rows_estimated,
            },
            histogram,
        };
        found.answer(columns, details, &presentation)
    }
}

/// Takes the histogram out of the result.
fn query_histogram(request: &Request, combined: &mut CombinedResult) -> Option<Histogram> {
    combined.histogram.take().or_else(|| {
        let field = request.histogram.as_ref()?;
        if !request.wants_counts() {
            return None;
        }
        let query = explorer_query(
            request,
            combined.matched_files,
            None,
            NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC,
        );
        Some(empty_histogram_for_query(field.as_bytes(), &query))
    })
}

#[derive(Debug, Clone)]
struct LocatedRow {
    file_path: PathBuf,
    row: ExplorerRow,
}

impl TableRow for LocatedRow {
    fn time_usec(&self) -> u64 {
        self.row.realtime_usec
    }

    fn fields(&self) -> Fields {
        row_fields(self)
    }
}

/// What is known about a file that is still there. What the caller does not know comes from its
/// header.
fn source_facts(
    path: &Path,
    reader_options: ReaderOptions,
    metadata: Option<&NetdataJournalFileMetadata>,
) -> Option<SourceFacts> {
    let mut facts = SourceFacts {
        size: std::fs::metadata(path).ok()?.len(),
        entries: 0,
        first_usec: metadata.and_then(|metadata| metadata.msg_first_realtime_usec),
        last_usec: metadata.and_then(|metadata| metadata.msg_last_realtime_usec),
    };
    if facts.first_usec.is_some() && facts.last_usec.is_some() {
        return Some(facts);
    }
    if let Ok(reader) = FileReader::open_with_options(path, reader_options) {
        let header = reader.header();
        let known = |usec: u64| Some(usec).filter(|usec| *usec != 0);
        let first = facts
            .first_usec
            .into_iter()
            .chain(known(header.head_entry_realtime));
        facts.first_usec = first.min();
        facts.last_usec = facts.last_usec.max(known(header.tail_entry_realtime));
    }
    Some(facts)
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
            let length = field.len() + 1 + cut_value(value, MAX_VALUE_LENGTH).len();
            payloads.push(payload[..length].to_vec());
        }
        Ok(())
    })
}

#[derive(Debug, Default)]
struct CombinedResult {
    rows: Vec<LocatedRow>,
    facets: Facets,
    histogram: Option<Histogram>,
    column_fields: BTreeSet<String>,
    stats: ExplorerStats,
    page_counters: PageCounts,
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

#[derive(Clone, Copy)]
struct ProgressContext {
    current_file: usize,
    total_files: usize,
    started: Instant,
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
            Histogram::merge(&mut self.histogram, histogram).map_err(|_| {
                SdkError::Unsupported("inconsistent Netdata histogram bucket shape")
            })?;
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
                add_facet_count(target, &value, count);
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
                    values.push(cut_value(value, MAX_VALUE_LENGTH).to_vec());
                    Ok(())
                });
                if visited.is_err() || values.is_empty() {
                    continue;
                }
                let target = self.facets.entry(field.clone()).or_default();
                for value in values {
                    add_facet_count(target, &value, 0);
                }
            }
        }
    }

    fn add_zero_count_selected_filter_values(&mut self, request: &Request) {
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
                add_facet_count(target, value, 0);
            }
        }
    }
}

fn query_message(
    timed_out: bool,
    unreadable_files: bool,
    scan_complete: bool,
    stats: &ExplorerStats,
) -> Message {
    let total = stats
        .sampling_sampled
        .saturating_add(stats.rows_unsampled)
        .saturating_add(stats.rows_estimated)
        .max(1);
    let real_percent = stats.sampling_sampled as f64 * 100.0 / total as f64;
    let unsampled_percent = stats.rows_unsampled as f64 * 100.0 / total as f64;
    let estimated_percent = stats.rows_estimated as f64 * 100.0 / total as f64;

    let mut message = Message::default();
    if !scan_complete {
        message.note(
            NoteStatus::Warning,
            "Journals are still being scanned. ",
            "LIBRARY SCAN: The journal files are still being scanned, you are probably viewing incomplete data. ",
        );
    }
    if timed_out {
        message.timed_out();
    }
    if unreadable_files {
        message.note(
            NoteStatus::Warning,
            "Some journal files could not be read, incomplete data. ",
            "UNREADABLE FILES: Some journal files are damaged or could not be opened, so their data may be missing. ",
        );
    }
    if stats.rows_unsampled != 0 || stats.rows_estimated != 0 {
        message.note(
            NoteStatus::Notice,
            &format!("{real_percent:.2}% real data"),
            &format!("ACTUAL DATA: The filters counters reflect {real_percent:.2}% of the data. "),
        );
    }
    if stats.rows_unsampled != 0 {
        message.note(
            NoteStatus::Notice,
            &format!(", {unsampled_percent:.2}% unsampled"),
            &format!(
            "UNSAMPLED DATA: {unsampled_percent:.2}% of the events exist and have been counted, but their values have not been evaluated, so they are not included in the filters counters. "
        ),
        );
    }
    if stats.rows_estimated != 0 {
        message.note(
            NoteStatus::Notice,
            &format!(", {estimated_percent:.2}% estimated"),
            &format!(
            "ESTIMATED DATA: The query selected a large amount of data, so to avoid delaying too much, the presented data are estimated by {estimated_percent:.2}%. "
        ),
        );
    }

    message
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

fn not_modified_before_scan_response(
    request: &Request,
    selected: &SelectedJournalFiles,
) -> Option<NetdataFunctionResponse> {
    if request.if_modified_since_usec != 0 && !selected.files_are_newer {
        Some(Answer::no_new_data())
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
    function: &LogsFunction,
    request: &Request,
    combined: &CombinedResult,
) -> Option<NetdataFunctionResponse> {
    if combined.cancelled {
        return Some(Answer::cancelled());
    }
    if combined.matched_files == 0 && combined.partial && !combined.timed_out {
        return Some(Answer::error(500, function.unreadable));
    }
    if request.if_modified_since_usec != 0
        && !combined.partial
        && combined.matched_files != 0
        && combined.stats.rows_matched == 0
    {
        return Some(Answer::no_useful_data());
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
    request: &Request,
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
    request: &Request,
    page_window: &RefCell<PageCounter>,
    realtime_usec: u64,
    rows_matched: u64,
    realtime_delta_usec: u64,
) -> bool {
    let mut page_window = page_window.borrow_mut();
    page_window.observe(realtime_usec);
    request.delta
        && request.may_stop_at_full_page()
        && rows_matched.is_multiple_of(FULL_PAGE_CHECK_ROWS)
        && page_window.is_past_page(realtime_usec, realtime_delta_usec)
}

#[allow(clippy::too_many_arguments)]
fn finish_explored_file(
    options: &mut NetdataFunctionRunOptions<'_>,
    request: &Request,
    file: &SelectedJournalFile,
    result: ExplorerResult,
    stop_reason: Option<ExplorerStopReason>,
    combined: &mut CombinedResult,
    files: &[SelectedJournalFile],
    file_index: usize,
    progress: ProgressContext,
) -> Result<bool> {
    update_learned_realtime_delta(options, &file.path, &file.order, &result.stats);
    combined.merge(&file.path, result, request.direction, request.limit)?;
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
fn file_may_overlap_request(header: crate::FileHeader, request: &Request) -> bool {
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
    request: &Request,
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
        if !request
            .sources
            .includes(source_type, source_name.as_deref())
        {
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
    request: &Request,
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

fn journal_file_order_may_overlap_request(info: &JournalFileOrderInfo, request: &Request) -> bool {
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
    columns: &Columns,
    rows: &[LocatedRow],
    facets: &Facets,
    histogram: Option<&Histogram>,
) -> BTreeSet<Vec<u8>> {
    let mut boot_ids = BTreeSet::new();
    let row_needs_boot_id = columns.names().iter().any(|field| field == "_BOOT_ID");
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

fn row_fields(row: &LocatedRow) -> Fields {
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

fn dynamic_process_name(fields: &Fields) -> String {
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

fn systemd_column_is_facet(key: &str) -> bool {
    if key == "MESSAGE_ID" {
        return true;
    }
    // These two are made for the table, so the journal cannot be searched by them.
    if matches!(key, "ND_JOURNAL_PROCESS" | "ND_JOURNAL_FILE") {
        return false;
    }
    if key.contains("MESSAGE") || key.contains("TIMESTAMP") || key.starts_with("__") {
        return false;
    }
    true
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

fn explorer_query(
    request: &Request,
    matched_files: u64,
    file_header: Option<FileHeader>,
    realtime_slack_usec: u64,
) -> ExplorerQuery {
    let analysis_enabled = request.wants_counts();
    let after_realtime_usec = request.after_realtime_usec;
    let before_realtime_usec = request.before_realtime_usec;
    let sampling = (!request.data_only
        && request.sampling != 0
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
            budget: request.sampling,
            matched_files,
            file_head_realtime_usec: header.head_entry_realtime,
            file_tail_realtime_usec: header.tail_entry_realtime,
            file_head_seqnum: header.head_entry_seqnum,
            file_tail_seqnum: header.tail_entry_seqnum,
            file_entries: messages_in_file,
        }
    });
    let search_texts = |negative: bool| {
        let terms = request.search.iter();
        let terms = terms.filter(|term| term.negative == negative);
        terms.map(|term| term.text.clone()).collect()
    };
    ExplorerQuery {
        after_realtime_usec,
        before_realtime_usec,
        page: request.page(),
        direction: file_direction(request.direction),
        limit: request.limit,
        filters: request.filters.clone(),
        facets: if analysis_enabled {
            request.facets.clone()
        } else {
            Default::default()
        },
        histogram: analysis_enabled
            .then(|| {
                request
                    .histogram
                    .as_ref()
                    .map(|field| field.as_bytes().to_vec())
            })
            .flatten(),
        histogram_after_realtime_usec: request.after_realtime_usec,
        histogram_before_realtime_usec: request.before_realtime_usec,
        histogram_target_buckets: HISTOGRAM_SLOTS,
        fts_terms: request.search.iter().map(SearchTerm::pattern).collect(),
        fts_patterns: search_texts(false),
        fts_negative_patterns: search_texts(true),
        field_mode: ExplorerFieldMode::LastValue,
        exclude_facet_field_filters: !request.slice,
        use_source_realtime: true,
        max_value_length: MAX_VALUE_LENGTH,
        realtime_slack_usec: normalize_journal_vs_realtime_delta_usec(realtime_slack_usec),
        stop_when_rows_full: request.may_stop_at_full_page(),
        stop_when_rows_full_check_every: FULL_PAGE_CHECK_ROWS,
        sampling,
        debug_collect_column_fields_by_row_traversal: false,
    }
}

fn file_query(
    request: &Request,
    matched_files: usize,
    file_header: FileHeader,
    order: &JournalFileOrderInfo,
) -> ExplorerQuery {
    let mut query = explorer_query(
        request,
        matched_files as u64,
        Some(file_header),
        order.journal_vs_realtime_delta_usec,
    );
    if request.data_only && request.delta {
        query.stop_when_rows_full = false;
    }
    query
}

/// The direction for the crate that reads the files.
fn file_direction(direction: Direction) -> crate::Direction {
    match direction {
        Direction::Forward => crate::Direction::Forward,
        Direction::Backward => crate::Direction::Backward,
    }
}

fn check_field_name(name: &[u8]) -> std::result::Result<(), String> {
    if name.is_empty() || name.contains(&b'=') {
        let name = String::from_utf8_lossy(name);
        return Err(format!("'{name}' is not a journal field name"));
    }
    Ok(())
}

fn normalize_filter_value(field: &str, value: &str) -> Vec<u8> {
    if field == "PRIORITY" {
        if let Some(priority) = priority_name_to_number(value) {
            return priority.as_bytes().to_vec();
        }
    }
    value.as_bytes().to_vec()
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
        .unwrap_or({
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

    fn matches_path(request: &Request, path: impl AsRef<Path>) -> bool {
        let path = path.as_ref();
        request.sources.includes(
            journal_file_source_type(path),
            journal_file_exact_source_name(path).as_deref(),
        )
    }

    fn parse_request(
        request: &Value,
        config: &NetdataFunctionConfig,
    ) -> std::result::Result<Request, String> {
        Request::parse(request, &config.logs_function())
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

        let parsed = parse_request(&request, &NetdataFunctionConfig::systemd_journal())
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

        let parsed = parse_request(&request, &NetdataFunctionConfig::systemd_journal())
            .expect("parse request");
        let query = explorer_query(
            &parsed,
            1,
            None,
            NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC,
        );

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

        let parsed = parse_request(&request, &NetdataFunctionConfig::systemd_journal())
            .expect("parse request");
        let query = explorer_query(
            &parsed,
            1,
            None,
            NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC,
        );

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
            let parsed = parse_request(&request, &NetdataFunctionConfig::systemd_journal())
                .expect("parse request");
            let query = explorer_query(
                &parsed,
                1,
                None,
                NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC,
            );
            assert_eq!(query.exclude_facet_field_filters, !slice);
            assert_eq!(query.sampling.is_some(), slice);
        }
    }

    #[test]
    fn a_search_is_given_to_the_explorer() {
        let request = json!({
            "query": r"alpha|!debug|needle\|pipe",
            "facets": ["PRIORITY"],
        });
        let parsed = parse_request(&request, &NetdataFunctionConfig::systemd_journal())
            .expect("parse request");
        let query = explorer_query(
            &parsed,
            1,
            None,
            NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC,
        );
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

        let parsed = parse_request(&request, &NetdataFunctionConfig::systemd_journal())
            .expect("parse request");
        let query = explorer_query(
            &parsed,
            1,
            None,
            NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC,
        );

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
        let parsed = parse_request(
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
        let query = explorer_query(
            &parsed,
            1,
            None,
            NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC,
        );

        assert_eq!(query.page.older_than_usec, Some(1_700_000_005_000_000));
        assert_eq!(query.page.ignore_rows_outside, parsed.data_only);
    }

    #[test]
    fn backward_realtime_anchor_remains_exclusive_for_data_only_requests() {
        let config = NetdataFunctionConfig::systemd_journal();
        let parsed = parse_request(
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
        let query = explorer_query(
            &parsed,
            1,
            None,
            NETDATA_JOURNAL_VS_REALTIME_DELTA_DEFAULT_USEC,
        );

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
    const GROUP_0: &str = if cfg!(any(target_os = "macos", target_os = "freebsd")) {
        "wheel"
    } else {
        "root"
    };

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
            json!(GROUP_0)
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
            json!(GROUP_0)
        );
        assert_eq!(
            profile.field_display_value(&context, DisplayScope::Data, "_GID", b"0"),
            json!(GROUP_0)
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

        let inside_slack = parse_request(
            &json!({
                "after": file_last_seconds + slack_seconds - 1,
                "before": file_last_seconds + slack_seconds + 500
            }),
            &config,
        )
        .expect("parse request");
        assert!(file_may_overlap_request(header, &inside_slack));

        let outside_slack = parse_request(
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
    fn source_facts_fill_missing_caller_metadata_from_header() {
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

        let metadata = file_metadata(&options, &path);
        let facts = source_facts(&path, ReaderOptions::default(), metadata.as_ref()).unwrap();

        assert_eq!(facts.first_usec, Some(1_699_999_999_000_000));
        assert_eq!(facts.last_usec, Some(1_700_000_000_000_001));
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
        let request = parse_request(
            &json!({
                "selections": {
                    "__logs_sources": ["all-local-system-logs"]
                }
            }),
            &config,
        )
        .expect("parse source-filtered request");

        assert_eq!(request.sources.groups, SOURCE_TYPE_LOCAL_SYSTEM);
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
        let request = parse_request(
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
    /// classified too. APFS refuses to create them.
    #[cfg(all(unix, not(target_os = "macos")))]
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
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_remote_journal_names_are_sources() {
        use std::os::unix::ffi::OsStrExt;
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

    /// With a filter, the newest row of a live view can be in the middle of many with one timestamp.
    #[test]
    fn tail_does_not_repeat_rows_that_share_a_timestamp() {
        let directory = TempDir::new().unwrap();
        let mut entries: Vec<_> = ["wanted 0", "wanted 1", "other 2", "other 3"]
            .map(|message| (PAGING_START_USEC, PAGING_START_USEC, message.to_string()))
            .into();
        write_timed_test_journal(directory.path(), "first.journal", &entries);
        let window = json!({
            "after": 1_700_000_000, "before": 1_800_000_000, "query": "wanted",
        });
        let first = run_netdata_contract_request(directory.path(), window.clone());
        assert_eq!(
            response_column_strings(&first, "MESSAGE"),
            ["wanted 1", "wanted 0"]
        );
        let mut tail = window;
        tail["data_only"] = json!(true);
        tail["tail"] = json!(true);
        tail["if_modified_since"] = first["last_modified"].clone();
        tail["anchor"] = first["data"][0][0].clone();
        let nothing = run_netdata_contract_request(directory.path(), tail.clone());
        assert_eq!(nothing["status"], 304);

        let new = PAGING_START_USEC + 1000;
        entries = vec![(new, new, "wanted 4".to_string())];
        write_timed_test_journal(directory.path(), "second.journal", &entries);
        let news = run_netdata_contract_request(directory.path(), tail);
        assert_eq!(response_column_strings(&news, "MESSAGE"), ["wanted 4"]);
    }

    #[test]
    fn columns_made_for_the_table_are_no_facets() {
        let directory = TempDir::new().unwrap();
        write_netdata_test_journal(directory.path(), 1);
        let response = run_netdata_contract_request(
            directory.path(),
            json!({"after": 1_700_000_000, "before": 1_700_000_100}),
        );
        let filter = |field: &str| response["columns"][field]["filter"].clone();
        assert_eq!(filter("ND_JOURNAL_PROCESS"), "none");
        assert_eq!(filter("ND_JOURNAL_FILE"), "none");
        assert_eq!(filter("_HOSTNAME"), "facet");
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
        let parse =
            |request: Value| parse_request(&request, &NetdataFunctionConfig::systemd_journal());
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
        let parse = |request: Value| parse_request(&request, &config);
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
        let fits = "a".repeat(MAX_VALUE_LENGTH);
        let inside_a_character = format!("{}é", "b".repeat(MAX_VALUE_LENGTH - 1));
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
