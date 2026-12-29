// Written by tests/generated.rs. Do not edit.
use crate::wire::{Field, Kind, Message};

pub(crate) static TIMESTAMP: Message = Message {
    fields: &[
        Field { number: 1, json: "seconds", repeated: false, map: false, presence: false, kind: Kind::Int64 },
        Field { number: 2, json: "nanos", repeated: false, map: false, presence: false, kind: Kind::Int32 },
    ],
};

pub(crate) static ACLK_LIB_V1_ACLKMESSAGE_POSITION: Message = Message {
    fields: &[
        Field { number: 1, json: "sequenceId", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 2, json: "seqIdCreatedAt", repeated: false, map: false, presence: false, kind: Kind::Timestamp(&TIMESTAMP) },
        Field { number: 3, json: "previousSequenceId", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
    ],
};

pub(crate) static ACLK_LIB_V1_CAPABILITY: Message = Message {
    fields: &[
        Field { number: 1, json: "name", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "version", repeated: false, map: false, presence: false, kind: Kind::Uint32 },
        Field { number: 3, json: "enabled", repeated: false, map: false, presence: false, kind: Kind::Bool },
    ],
};

pub(crate) static AGENT_V1_AGENT_COMMAND: Message = Message {
    fields: &[
        Field { number: 1, json: "callbackTopic", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "ackTopic", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "messageId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 4, json: "timeout", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 5, json: "ackTimeout", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 6, json: "resource", repeated: false, map: false, presence: false, kind: Kind::String },
    ],
};

pub(crate) static AGENT_V1_AGENT_COMMAND_ACK: Message = Message {
    fields: &[
        Field { number: 1, json: "messageId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "createdAt", repeated: false, map: false, presence: false, kind: Kind::Timestamp(&TIMESTAMP) },
        Field { number: 3, json: "progressPercent", repeated: false, map: false, presence: false, kind: Kind::Uint32 },
    ],
};

pub(crate) static AGENT_V1_AGENT_COMMAND_RESPONSE: Message = Message {
    fields: &[
        Field { number: 1, json: "messageId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "statusCode", repeated: false, map: false, presence: false, kind: Kind::Uint32 },
        Field { number: 3, json: "response", repeated: false, map: false, presence: false, kind: Kind::Bytes },
        Field { number: 4, json: "timestamp", repeated: false, map: false, presence: false, kind: Kind::Timestamp(&TIMESTAMP) },
        Field { number: 5, json: "receivedAt", repeated: false, map: false, presence: false, kind: Kind::Timestamp(&TIMESTAMP) },
        Field { number: 6, json: "execTime", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
    ],
};

pub(crate) static AGENT_V1_AGENT_CONFIG: Message = Message {
    fields: &[
        Field { number: 1, json: "dashboards", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "alertNotifications", repeated: false, map: false, presence: false, kind: Kind::String },
    ],
};

pub(crate) static AGENT_V1_CANCEL_PENDING_REQUEST: Message = Message {
    fields: &[
        Field { number: 1, json: "requestId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "timestamp", repeated: false, map: false, presence: false, kind: Kind::Timestamp(&TIMESTAMP) },
        Field { number: 3, json: "traceId", repeated: false, map: false, presence: false, kind: Kind::String },
    ],
};

pub(crate) static AGENT_V1_CLOUD_CONFIG: Message = Message {
    fields: &[
        Field { number: 1, json: "dashboards", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "alertNotifications", repeated: false, map: false, presence: false, kind: Kind::String },
    ],
};

pub(crate) static AGENT_V1_CONFIG: Message = Message {
    fields: &[
        Field { number: 4, json: "agentConfig", repeated: false, map: false, presence: false, kind: Kind::Message(&AGENT_V1_AGENT_CONFIG) },
        Field { number: 5, json: "cloudConfig", repeated: false, map: false, presence: false, kind: Kind::Message(&AGENT_V1_CLOUD_CONFIG) },
    ],
};

pub(crate) static AGENT_V1_DISCONNECT_REQ: Message = Message {
    fields: &[
        Field { number: 1, json: "reconnectAfterSeconds", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 2, json: "permaban", repeated: false, map: false, presence: false, kind: Kind::Bool },
        Field { number: 3, json: "createdAt", repeated: false, map: false, presence: false, kind: Kind::Timestamp(&TIMESTAMP) },
        Field { number: 4, json: "errorCode", repeated: false, map: false, presence: false, kind: Kind::Uint32 },
        Field { number: 5, json: "errorDescription", repeated: false, map: false, presence: false, kind: Kind::String },
    ],
};

pub(crate) static AGENT_V1_SEND_NODE_INSTANCES: Message = Message {
    fields: &[
        Field { number: 1, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "config", repeated: false, map: false, presence: false, kind: Kind::Message(&AGENT_V1_CONFIG) },
        Field { number: 3, json: "spaceId", repeated: false, map: false, presence: false, kind: Kind::String },
    ],
};

pub(crate) static AGENT_V1_UPDATE_AGENT_CONNECTION: Message = Message {
    fields: &[
        Field { number: 1, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "reachable", repeated: false, map: false, presence: false, kind: Kind::Bool },
        Field { number: 3, json: "sessionId", repeated: false, map: false, presence: false, kind: Kind::Int64 },
        Field { number: 4, json: "updateSource", repeated: false, map: false, presence: false, kind: Kind::Enum(&[(0, "CONNECTION_UPDATE_SOURCE_UNSPECIFIED"), (1, "CONNECTION_UPDATE_SOURCE_AGENT"), (2, "CONNECTION_UPDATE_SOURCE_LWT"), (3, "CONNECTION_UPDATE_SOURCE_HEURISTIC")]) },
        Field { number: 5, json: "mqttBrokerAddr", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 6, json: "updatedAt", repeated: false, map: false, presence: false, kind: Kind::Timestamp(&TIMESTAMP) },
        Field { number: 7, json: "vmqInstanceId", repeated: false, map: false, presence: false, kind: Kind::Int32 },
        Field { number: 15, json: "systemUptime", repeated: false, map: false, presence: false, kind: Kind::Duration(&TIMESTAMP) },
        Field { number: 16, json: "agentUptime", repeated: false, map: false, presence: false, kind: Kind::Duration(&TIMESTAMP) },
        Field { number: 17, json: "capabilities", repeated: true, map: false, presence: false, kind: Kind::Message(&ACLK_LIB_V1_CAPABILITY) },
    ],
};

pub(crate) static ALARMS_V1_ALARM_CHECKPOINT: Message = Message {
    fields: &[
        Field { number: 1, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "checksum", repeated: false, map: false, presence: false, kind: Kind::Bytes },
    ],
};

pub(crate) static ALARMS_V1_ALARM_CONFIGURATION: Message = Message {
    fields: &[
        Field { number: 1, json: "alarm", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "template", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "onChart", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 4, json: "classification", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 5, json: "type", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 6, json: "component", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 7, json: "os", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 8, json: "hosts", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 9, json: "plugin", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 10, json: "module", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 11, json: "charts", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 12, json: "families", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 13, json: "lookup", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 14, json: "every", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 15, json: "units", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 16, json: "green", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 17, json: "red", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 18, json: "calculationExpr", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 19, json: "warningExpr", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 20, json: "criticalExpr", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 21, json: "recipient", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 22, json: "exec", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 23, json: "delay", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 24, json: "repeat", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 25, json: "info", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 26, json: "options", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 27, json: "hostLabels", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 28, json: "pDbLookupAfter", repeated: false, map: false, presence: false, kind: Kind::Int32 },
        Field { number: 29, json: "pDbLookupBefore", repeated: false, map: false, presence: false, kind: Kind::Int32 },
        Field { number: 30, json: "pDbLookupDimensions", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 31, json: "pDbLookupMethod", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 32, json: "pDbLookupOptions", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 33, json: "pUpdateEvery", repeated: false, map: false, presence: false, kind: Kind::Int32 },
        Field { number: 34, json: "chartLabels", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 35, json: "summary", repeated: false, map: false, presence: false, kind: Kind::String },
    ],
};

pub(crate) static ALARMS_V1_ALARM_LOG_ENTRY: Message = Message {
    fields: &[
        Field { number: 1, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "chart", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 4, json: "name", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 5, json: "family", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 6, json: "batchId", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 7, json: "sequenceId", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 8, json: "when", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 9, json: "configHash", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 10, json: "utcOffset", repeated: false, map: false, presence: false, kind: Kind::Int32 },
        Field { number: 11, json: "timezone", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 12, json: "execPath", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 13, json: "confSource", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 14, json: "command", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 15, json: "duration", repeated: false, map: false, presence: false, kind: Kind::Uint32 },
        Field { number: 16, json: "nonClearDuration", repeated: false, map: false, presence: false, kind: Kind::Uint32 },
        Field { number: 17, json: "status", repeated: false, map: false, presence: false, kind: Kind::Enum(&[(0, "ALARM_STATUS_NULL"), (1, "ALARM_STATUS_UNKNOWN"), (2, "ALARM_STATUS_REMOVED"), (3, "ALARM_STATUS_NOT_A_NUMBER"), (4, "ALARM_STATUS_CLEAR"), (5, "ALARM_STATUS_WARNING"), (6, "ALARM_STATUS_CRITICAL")]) },
        Field { number: 18, json: "oldStatus", repeated: false, map: false, presence: false, kind: Kind::Enum(&[(0, "ALARM_STATUS_NULL"), (1, "ALARM_STATUS_UNKNOWN"), (2, "ALARM_STATUS_REMOVED"), (3, "ALARM_STATUS_NOT_A_NUMBER"), (4, "ALARM_STATUS_CLEAR"), (5, "ALARM_STATUS_WARNING"), (6, "ALARM_STATUS_CRITICAL")]) },
        Field { number: 19, json: "delay", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 20, json: "delayUpToTimestamp", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 21, json: "lastRepeat", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 22, json: "silenced", repeated: false, map: false, presence: false, kind: Kind::Bool },
        Field { number: 23, json: "valueString", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 24, json: "oldValueString", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 25, json: "value", repeated: false, map: false, presence: false, kind: Kind::Double },
        Field { number: 26, json: "oldValue", repeated: false, map: false, presence: false, kind: Kind::Double },
        Field { number: 27, json: "updated", repeated: false, map: false, presence: false, kind: Kind::Bool },
        Field { number: 28, json: "renderedInfo", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 29, json: "chartContext", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 30, json: "eventId", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 31, json: "transitionId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 32, json: "chartName", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 33, json: "summary", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 34, json: "alertVersion", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
    ],
};

pub(crate) static ALARMS_V1_ALARM_SNAPSHOT: Message = Message {
    fields: &[
        Field { number: 1, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "snapshotId", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 4, json: "chunks", repeated: false, map: false, presence: false, kind: Kind::Uint32 },
        Field { number: 5, json: "chunkSize", repeated: false, map: false, presence: false, kind: Kind::Uint32 },
        Field { number: 6, json: "chunk", repeated: false, map: false, presence: false, kind: Kind::Uint32 },
        Field { number: 7, json: "alarms", repeated: true, map: false, presence: false, kind: Kind::Message(&ALARMS_V1_ALARM_LOG_ENTRY) },
        Field { number: 8, json: "snapshotUuid", repeated: false, map: false, presence: false, kind: Kind::String },
    ],
};

pub(crate) static ALARMS_V1_PROVIDE_ALARM_CONFIGURATION: Message = Message {
    fields: &[
        Field { number: 1, json: "configHash", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "config", repeated: false, map: false, presence: false, kind: Kind::Message(&ALARMS_V1_ALARM_CONFIGURATION) },
    ],
};

pub(crate) static ALARMS_V1_SEND_ALARM_CHECKPOINT: Message = Message {
    fields: &[
        Field { number: 1, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "version", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
    ],
};

pub(crate) static ALARMS_V1_SEND_ALARM_CONFIGURATION: Message = Message {
    fields: &[
        Field { number: 1, json: "configHash", repeated: false, map: false, presence: false, kind: Kind::String },
    ],
};

pub(crate) static ALARMS_V1_SEND_ALARM_SNAPSHOT: Message = Message {
    fields: &[
        Field { number: 1, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "snapshotId", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 4, json: "sequenceId", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 5, json: "snapshotUuid", repeated: false, map: false, presence: false, kind: Kind::String },
    ],
};

pub(crate) static ALARMS_V1_START_ALARM_STREAMING: Message = Message {
    fields: &[
        Field { number: 1, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "batchId", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 3, json: "startSequnceId", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 4, json: "resets", repeated: false, map: false, presence: false, kind: Kind::Bool },
        Field { number: 5, json: "version", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
    ],
};

pub(crate) static CHART_V1_CHART_CONFIG_UPDATED: Message = Message {
    fields: &[
        Field { number: 1, json: "type", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "family", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "context", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 4, json: "title", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 5, json: "priority", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 6, json: "plugin", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 7, json: "module", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 8, json: "chartType", repeated: false, map: false, presence: false, kind: Kind::Enum(&[(0, "LINE"), (1, "AREA"), (2, "STACKED")]) },
        Field { number: 9, json: "units", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 10, json: "configHash", repeated: false, map: false, presence: false, kind: Kind::String },
    ],
};

pub(crate) static CHART_V1_CHART_CONFIGS_UPDATED: Message = Message {
    fields: &[
        Field { number: 1, json: "configs", repeated: true, map: false, presence: false, kind: Kind::Message(&CHART_V1_CHART_CONFIG_UPDATED) },
    ],
};

pub(crate) static CHART_V1_CHART_DIMENSION_UPDATED: Message = Message {
    fields: &[
        Field { number: 1, json: "id", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "chartId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 4, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 5, json: "name", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 6, json: "createdAt", repeated: false, map: false, presence: false, kind: Kind::Timestamp(&TIMESTAMP) },
        Field { number: 7, json: "lastTimestamp", repeated: false, map: false, presence: false, kind: Kind::Timestamp(&TIMESTAMP) },
        Field { number: 8, json: "position", repeated: false, map: false, presence: false, kind: Kind::Message(&ACLK_LIB_V1_ACLKMESSAGE_POSITION) },
    ],
};

pub(crate) static CHART_V1_CHART_INSTANCE_UPDATED: Message = Message {
    fields: &[
        Field { number: 1, json: "id", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 4, json: "name", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 5, json: "chartLabels", repeated: true, map: true, presence: false, kind: Kind::Message(&CHART_V1_CHART_INSTANCE_UPDATED_CHART_LABELS_ENTRY) },
        Field { number: 6, json: "memoryMode", repeated: false, map: false, presence: false, kind: Kind::Enum(&[(0, "NONE"), (1, "RAM"), (2, "MAP"), (3, "SAVE"), (4, "ALLOC"), (5, "DB_ENGINE")]) },
        Field { number: 7, json: "updateEveryInterval", repeated: false, map: false, presence: false, kind: Kind::Uint32 },
        Field { number: 8, json: "configHash", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 9, json: "position", repeated: false, map: false, presence: false, kind: Kind::Message(&ACLK_LIB_V1_ACLKMESSAGE_POSITION) },
    ],
};

pub(crate) static CHART_V1_CHART_INSTANCE_UPDATED_CHART_LABELS_ENTRY: Message = Message {
    fields: &[
        Field { number: 1, json: "key", repeated: false, map: false, presence: true, kind: Kind::String },
        Field { number: 2, json: "value", repeated: false, map: false, presence: true, kind: Kind::String },
    ],
};

pub(crate) static CHART_V1_CHARTS_AND_DIMENSIONS_ACK: Message = Message {
    fields: &[
        Field { number: 1, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "lastSequenceId", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
    ],
};

pub(crate) static CHART_V1_CHARTS_AND_DIMENSIONS_UPDATED: Message = Message {
    fields: &[
        Field { number: 1, json: "charts", repeated: true, map: false, presence: false, kind: Kind::Message(&CHART_V1_CHART_INSTANCE_UPDATED) },
        Field { number: 2, json: "dimensions", repeated: true, map: false, presence: false, kind: Kind::Message(&CHART_V1_CHART_DIMENSION_UPDATED) },
        Field { number: 3, json: "batchId", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
    ],
};

pub(crate) static CHART_V1_RESET_CHART_MESSAGES: Message = Message {
    fields: &[
        Field { number: 1, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "reason", repeated: false, map: false, presence: false, kind: Kind::Enum(&[(0, "DB_EMPTY"), (1, "SEQ_ID_NOT_EXISTS"), (2, "TIMESTAMP_MISMATCH")]) },
    ],
};

pub(crate) static CHART_V1_RETENTION_UPDATED: Message = Message {
    fields: &[
        Field { number: 1, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "memoryMode", repeated: false, map: false, presence: false, kind: Kind::Enum(&[(0, "NONE"), (1, "RAM"), (2, "MAP"), (3, "SAVE"), (4, "ALLOC"), (5, "DB_ENGINE")]) },
        Field { number: 4, json: "intervalDurations", repeated: true, map: true, presence: false, kind: Kind::Message(&CHART_V1_RETENTION_UPDATED_INTERVAL_DURATIONS_ENTRY) },
        Field { number: 5, json: "rotationTimestamp", repeated: false, map: false, presence: false, kind: Kind::Timestamp(&TIMESTAMP) },
    ],
};

pub(crate) static CHART_V1_RETENTION_UPDATED_INTERVAL_DURATIONS_ENTRY: Message = Message {
    fields: &[
        Field { number: 1, json: "key", repeated: false, map: false, presence: true, kind: Kind::Uint32 },
        Field { number: 2, json: "value", repeated: false, map: false, presence: true, kind: Kind::Uint32 },
    ],
};

pub(crate) static CHART_V1_STREAM_CHARTS_AND_DIMENSIONS: Message = Message {
    fields: &[
        Field { number: 1, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "sequenceId", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 4, json: "batchId", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 5, json: "seqIdCreatedAt", repeated: false, map: false, presence: false, kind: Kind::Timestamp(&TIMESTAMP) },
    ],
};

pub(crate) static CHART_V1_UPDATE_CHART_CONFIGS: Message = Message {
    fields: &[
        Field { number: 1, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "configHashes", repeated: true, map: false, presence: false, kind: Kind::String },
    ],
};

pub(crate) static CONTEXT_V1_CONTEXT_UPDATED: Message = Message {
    fields: &[
        Field { number: 1, json: "id", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "version", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 3, json: "firstEntry", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 4, json: "lastEntry", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 5, json: "deleted", repeated: false, map: false, presence: false, kind: Kind::Bool },
        Field { number: 6, json: "title", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 7, json: "priority", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 8, json: "chartType", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 9, json: "units", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 10, json: "family", repeated: false, map: false, presence: false, kind: Kind::String },
    ],
};

pub(crate) static CONTEXT_V1_CONTEXTS_CHECKPOINT: Message = Message {
    fields: &[
        Field { number: 1, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "versionHash", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
    ],
};

pub(crate) static CONTEXT_V1_CONTEXTS_SNAPSHOT: Message = Message {
    fields: &[
        Field { number: 1, json: "contexts", repeated: true, map: false, presence: false, kind: Kind::Message(&CONTEXT_V1_CONTEXT_UPDATED) },
        Field { number: 2, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 4, json: "version", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
    ],
};

pub(crate) static CONTEXT_V1_CONTEXTS_UPDATED: Message = Message {
    fields: &[
        Field { number: 1, json: "contextUpdates", repeated: true, map: false, presence: false, kind: Kind::Message(&CONTEXT_V1_CONTEXT_UPDATED) },
        Field { number: 2, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 4, json: "versionHash", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
        Field { number: 5, json: "createdAt", repeated: false, map: false, presence: false, kind: Kind::Uint64 },
    ],
};

pub(crate) static CONTEXT_V1_STOP_STREAMING_CONTEXTS: Message = Message {
    fields: &[
        Field { number: 1, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "reason", repeated: false, map: false, presence: false, kind: Kind::Enum(&[(0, "RATE_LIMIT_EXCEEDED")]) },
    ],
};

pub(crate) static NODEINSTANCE_CREATE_V1_CREATE_NODE_INSTANCE: Message = Message {
    fields: &[
        Field { number: 1, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "machineGuid", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "hostname", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 4, json: "vmqInstanceId", repeated: false, map: false, presence: false, kind: Kind::Int32 },
        Field { number: 5, json: "mqttBrokerAddr", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 6, json: "hops", repeated: false, map: false, presence: false, kind: Kind::Int32 },
    ],
};

pub(crate) static NODEINSTANCE_CREATE_V1_CREATE_NODE_INSTANCE_RESULT: Message = Message {
    fields: &[
        Field { number: 1, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "machineGuid", repeated: false, map: false, presence: false, kind: Kind::String },
    ],
};

pub(crate) static NODEINSTANCE_INFO_V1_COLLECTOR_INFO: Message = Message {
    fields: &[
        Field { number: 1, json: "module", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "plugin", repeated: false, map: false, presence: false, kind: Kind::String },
    ],
};

pub(crate) static NODEINSTANCE_INFO_V1_MACHINE_LEARNING_INFO: Message = Message {
    fields: &[
        Field { number: 1, json: "mlCapable", repeated: false, map: false, presence: false, kind: Kind::Bool },
        Field { number: 2, json: "mlEnabled", repeated: false, map: false, presence: false, kind: Kind::Bool },
    ],
};

pub(crate) static NODEINSTANCE_INFO_V1_NODE_INFO: Message = Message {
    fields: &[
        Field { number: 1, json: "name", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "os", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "osName", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 4, json: "osVersion", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 5, json: "kernelName", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 6, json: "kernelVersion", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 7, json: "architecture", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 8, json: "cpus", repeated: false, map: false, presence: false, kind: Kind::Uint32 },
        Field { number: 9, json: "cpuFrequency", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 10, json: "memory", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 11, json: "diskSpace", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 12, json: "version", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 13, json: "releaseChannel", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 14, json: "timezone", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 15, json: "virtualizationType", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 16, json: "containerType", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 17, json: "customInfo", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 19, json: "machineGuid", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 21, json: "hostLabels", repeated: true, map: true, presence: false, kind: Kind::Message(&NODEINSTANCE_INFO_V1_NODE_INFO_HOST_LABELS_ENTRY) },
        Field { number: 22, json: "mlInfo", repeated: false, map: false, presence: false, kind: Kind::Message(&NODEINSTANCE_INFO_V1_MACHINE_LEARNING_INFO) },
    ],
};

pub(crate) static NODEINSTANCE_INFO_V1_NODE_INFO_HOST_LABELS_ENTRY: Message = Message {
    fields: &[
        Field { number: 1, json: "key", repeated: false, map: false, presence: true, kind: Kind::String },
        Field { number: 2, json: "value", repeated: false, map: false, presence: true, kind: Kind::String },
    ],
};

pub(crate) static NODEINSTANCE_INFO_V1_NODE_INFO2: Message = Message {
    fields: &[
        Field { number: 1, json: "capabilities", repeated: true, map: false, presence: false, kind: Kind::Message(&ACLK_LIB_V1_CAPABILITY) },
    ],
};

pub(crate) static NODEINSTANCE_INFO_V1_NODE_INSTANCE_INFO: Message = Message {
    fields: &[
        Field { number: 1, json: "capabilities", repeated: true, map: false, presence: false, kind: Kind::Message(&ACLK_LIB_V1_CAPABILITY) },
    ],
};

pub(crate) static NODEINSTANCE_INFO_V1_UPDATE_NODE_COLLECTORS: Message = Message {
    fields: &[
        Field { number: 1, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "collectors", repeated: true, map: false, presence: false, kind: Kind::Message(&NODEINSTANCE_INFO_V1_COLLECTOR_INFO) },
    ],
};

pub(crate) static NODEINSTANCE_INFO_V1_UPDATE_NODE_INFO: Message = Message {
    fields: &[
        Field { number: 1, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "data", repeated: false, map: false, presence: false, kind: Kind::Message(&NODEINSTANCE_INFO_V1_NODE_INFO) },
        Field { number: 3, json: "updatedAt", repeated: false, map: false, presence: false, kind: Kind::Timestamp(&TIMESTAMP) },
        Field { number: 4, json: "sessionId", repeated: false, map: false, presence: false, kind: Kind::Int64 },
        Field { number: 5, json: "machineGuid", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 6, json: "child", repeated: false, map: false, presence: false, kind: Kind::Bool },
        Field { number: 7, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 8, json: "mlInfo", repeated: false, map: false, presence: false, kind: Kind::Message(&NODEINSTANCE_INFO_V1_MACHINE_LEARNING_INFO) },
        Field { number: 9, json: "nodeInfo", repeated: false, map: false, presence: false, kind: Kind::Message(&NODEINSTANCE_INFO_V1_NODE_INFO2) },
        Field { number: 10, json: "nodeInstanceInfo", repeated: false, map: false, presence: false, kind: Kind::Message(&NODEINSTANCE_INFO_V1_NODE_INSTANCE_INFO) },
    ],
};

pub(crate) static NODEINSTANCE_MANIFEST_V1_FUNCTION: Message = Message {
    fields: &[
        Field { number: 1, json: "name", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "help", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "tags", repeated: true, map: false, presence: false, kind: Kind::String },
        Field { number: 4, json: "priority", repeated: false, map: false, presence: false, kind: Kind::Uint32 },
        Field { number: 5, json: "version", repeated: false, map: false, presence: false, kind: Kind::Uint32 },
        Field { number: 6, json: "access", repeated: true, map: false, presence: false, kind: Kind::Enum(&[(0, "HTTP_ACCESS_UNSPECIFIED"), (1, "HTTP_ACCESS_SIGNED_IN"), (2, "HTTP_ACCESS_SAME_SPACE"), (3, "HTTP_ACCESS_COMMERCIAL"), (4, "HTTP_ACCESS_ANONYMOUS_DATA"), (5, "HTTP_ACCESS_SENSITIVE_DATA"), (6, "HTTP_ACCESS_VIEW_CONFIG"), (7, "HTTP_ACCESS_EDIT_CONFIG"), (8, "HTTP_ACCESS_VIEW_NOTIFICATIONS_CONFIG"), (9, "HTTP_ACCESS_EDIT_NOTIFICATIONS_CONFIG"), (10, "HTTP_ACCESS_VIEW_ALERTS_SILENCING"), (11, "HTTP_ACCESS_EDIT_ALERTS_SILENCING")]) },
    ],
};

pub(crate) static NODEINSTANCE_MANIFEST_V1_FUNCTIONS: Message = Message {
    fields: &[
        Field { number: 1, json: "items", repeated: true, map: false, presence: false, kind: Kind::Message(&NODEINSTANCE_MANIFEST_V1_FUNCTION) },
    ],
};

pub(crate) static NODEINSTANCE_MANIFEST_V1_UPDATE_NODE_INSTANCE_MANIFEST: Message = Message {
    fields: &[
        Field { number: 1, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "updatedAt", repeated: false, map: false, presence: false, kind: Kind::Timestamp(&TIMESTAMP) },
        Field { number: 10, json: "functions", repeated: false, map: false, presence: true, kind: Kind::Message(&NODEINSTANCE_MANIFEST_V1_FUNCTIONS) },
    ],
};

pub(crate) static NODEINSTANCE_V1_UPDATE_NODE_INSTANCE_CONNECTION: Message = Message {
    fields: &[
        Field { number: 1, json: "claimId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 2, json: "nodeId", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 3, json: "liveness", repeated: false, map: false, presence: false, kind: Kind::Bool },
        Field { number: 4, json: "queryable", repeated: false, map: false, presence: false, kind: Kind::Bool },
        Field { number: 5, json: "sessionId", repeated: false, map: false, presence: false, kind: Kind::Int64 },
        Field { number: 6, json: "updatedAt", repeated: false, map: false, presence: false, kind: Kind::Timestamp(&TIMESTAMP) },
        Field { number: 7, json: "mqttBrokerAddr", repeated: false, map: false, presence: false, kind: Kind::String },
        Field { number: 8, json: "vmqInstanceId", repeated: false, map: false, presence: false, kind: Kind::Int32 },
        Field { number: 9, json: "hops", repeated: false, map: false, presence: false, kind: Kind::Int32 },
        Field { number: 10, json: "capabilities", repeated: true, map: false, presence: false, kind: Kind::Message(&ACLK_LIB_V1_CAPABILITY) },
    ],
};
