//! Messages about alerts: `alarm_stream.cc` and `alarm_config.cc`.

use prost::Message;

use crate::pb::alarms::v1 as pb;

/// `enum aclk_alarm_status`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AlarmStatus {
    #[default]
    Null = 0,
    Unknown = 1,
    Removed = 2,
    NotANumber = 3,
    Clear = 4,
    Warning = 5,
    Critical = 6,
}

/// C++ writes a double unless all its bits are zero.
fn double(value: f64) -> Option<f64> {
    (value.to_bits() != 0).then_some(value)
}

/// An event of an alert, `struct alarm_log_entry` without what only the Agent uses.
#[derive(Clone, Copy, Debug, Default)]
pub struct AlarmLogEntry<'a> {
    pub node_id: &'a [u8],
    pub claim_id: &'a [u8],
    pub chart: &'a [u8],
    pub name: &'a [u8],
    pub when: u64,
    pub config_hash: &'a [u8],
    pub utc_offset: i32,
    pub timezone: &'a [u8],
    pub exec_path: &'a [u8],
    pub conf_source: &'a [u8],
    pub command: &'a [u8],
    pub duration: u32,
    pub non_clear_duration: u32,
    pub status: AlarmStatus,
    pub old_status: AlarmStatus,
    pub delay: u64,
    pub delay_up_to_timestamp: u64,
    pub last_repeat: u64,
    pub silenced: bool,
    pub value_string: &'a [u8],
    pub old_value_string: &'a [u8],
    pub value: f64,
    pub old_value: f64,
    pub updated: bool,
    pub rendered_info: &'a [u8],
    pub chart_context: &'a [u8],
    pub chart_name: &'a [u8],
    pub event_id: u64,
    /// `alert_version` of the message.
    pub version: u64,
    pub transition_id: &'a [u8],
    pub summary: &'a [u8],
}

impl AlarmLogEntry<'_> {
    fn message(&self) -> pb::AlarmLogEntry {
        pb::AlarmLogEntry {
            node_id: self.node_id.into(),
            claim_id: self.claim_id.into(),
            chart: self.chart.into(),
            name: self.name.into(),
            when: self.when,
            config_hash: self.config_hash.into(),
            utc_offset: self.utc_offset,
            timezone: self.timezone.into(),
            exec_path: self.exec_path.into(),
            conf_source: self.conf_source.into(),
            command: self.command.into(),
            duration: self.duration,
            non_clear_duration: self.non_clear_duration,
            status: self.status as i32,
            old_status: self.old_status as i32,
            delay: self.delay,
            delay_up_to_timestamp: self.delay_up_to_timestamp,
            last_repeat: self.last_repeat,
            silenced: self.silenced,
            value_string: self.value_string.into(),
            old_value_string: self.old_value_string.into(),
            value: double(self.value),
            old_value: double(self.old_value),
            updated: self.updated,
            rendered_info: self.rendered_info.into(),
            chart_context: self.chart_context.into(),
            event_id: self.event_id,
            transition_id: self.transition_id.into(),
            chart_name: self.chart_name.into(),
            summary: self.summary.into(),
            alert_version: self.version,
            ..Default::default()
        }
    }

    /// The `AlarmLogEntry` message (`generate_alarm_log_entry`).
    pub fn encode(&self) -> Vec<u8> {
        self.message().encode_to_vec()
    }
}

/// `AlarmSnapshot`, one chunk of the alerts of a node. It counts its `chunk_size` itself.
#[derive(Clone, Debug)]
pub struct AlarmSnapshot(pb::AlarmSnapshot);

impl AlarmSnapshot {
    /// `generate_alarm_snapshot_proto`. `chunk` counts from 1.
    pub fn new(
        node_id: &[u8],
        claim_id: &[u8],
        snapshot_uuid: &[u8],
        chunks: u32,
        chunk: u32,
    ) -> Self {
        Self(pb::AlarmSnapshot {
            node_id: node_id.into(),
            claim_id: claim_id.into(),
            snapshot_uuid: snapshot_uuid.into(),
            chunks,
            chunk,
            ..Default::default()
        })
    }

    /// `add_alarm_log_entry2snapshot`.
    pub fn add(&mut self, entry: &AlarmLogEntry) {
        self.0.alarms.push(entry.message());
        self.0.chunk_size = self.0.chunk_size.wrapping_add(1);
    }

    /// `generate_alarm_snapshot_bin`.
    pub fn encode(self) -> Vec<u8> {
        self.0.encode_to_vec()
    }
}

/// The definition of an alert, `struct aclk_alarm_configuration`.
#[derive(Clone, Copy, Debug, Default)]
pub struct AlarmConfiguration<'a> {
    pub alarm: &'a [u8],
    /// `template` of the message.
    pub tmpl: &'a [u8],
    pub on_chart: &'a [u8],
    pub classification: &'a [u8],
    pub r#type: &'a [u8],
    pub component: &'a [u8],
    pub os: &'a [u8],
    pub hosts: &'a [u8],
    pub plugin: &'a [u8],
    pub module: &'a [u8],
    pub charts: &'a [u8],
    pub lookup: &'a [u8],
    pub every: &'a [u8],
    pub units: &'a [u8],
    pub green: &'a [u8],
    pub red: &'a [u8],
    pub calculation_expr: &'a [u8],
    pub warning_expr: &'a [u8],
    pub critical_expr: &'a [u8],
    pub recipient: &'a [u8],
    pub exec: &'a [u8],
    pub delay: &'a [u8],
    pub repeat: &'a [u8],
    pub info: &'a [u8],
    pub options: &'a [u8],
    pub host_labels: &'a [u8],
    pub p_db_lookup_after: i32,
    pub p_db_lookup_before: i32,
    pub p_db_lookup_dimensions: &'a [u8],
    pub p_db_lookup_method: &'a [u8],
    pub p_db_lookup_options: &'a [u8],
    pub p_update_every: i32,
    pub chart_labels: &'a [u8],
    pub summary: &'a [u8],
}

/// `ProvideAlarmConfiguration` (`generate_provide_alarm_configuration`).
#[derive(Clone, Copy, Debug, Default)]
pub struct ProvideAlarmConfiguration<'a> {
    pub config_hash: &'a [u8],
    pub config: AlarmConfiguration<'a>,
}

impl ProvideAlarmConfiguration<'_> {
    pub fn encode(&self) -> Vec<u8> {
        let c = &self.config;
        pb::ProvideAlarmConfiguration {
            config_hash: self.config_hash.into(),
            config: Some(pb::AlarmConfiguration {
                alarm: c.alarm.into(),
                template: c.tmpl.into(),
                on_chart: c.on_chart.into(),
                classification: c.classification.into(),
                r#type: c.r#type.into(),
                component: c.component.into(),
                os: c.os.into(),
                hosts: c.hosts.into(),
                plugin: c.plugin.into(),
                module: c.module.into(),
                charts: c.charts.into(),
                lookup: c.lookup.into(),
                every: c.every.into(),
                units: c.units.into(),
                green: c.green.into(),
                red: c.red.into(),
                calculation_expr: c.calculation_expr.into(),
                warning_expr: c.warning_expr.into(),
                critical_expr: c.critical_expr.into(),
                recipient: c.recipient.into(),
                exec: c.exec.into(),
                delay: c.delay.into(),
                repeat: c.repeat.into(),
                info: c.info.into(),
                options: c.options.into(),
                host_labels: c.host_labels.into(),
                p_db_lookup_after: c.p_db_lookup_after,
                p_db_lookup_before: c.p_db_lookup_before,
                p_db_lookup_dimensions: c.p_db_lookup_dimensions.into(),
                p_db_lookup_method: c.p_db_lookup_method.into(),
                p_db_lookup_options: c.p_db_lookup_options.into(),
                p_update_every: c.p_update_every,
                chart_labels: c.chart_labels.into(),
                summary: c.summary.into(),
                ..Default::default()
            }),
        }
        .encode_to_vec()
    }
}
