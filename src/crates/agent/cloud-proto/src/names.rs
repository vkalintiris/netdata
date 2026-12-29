//! The names Cloud knows: of the topics (`aclk_util.c`) and of the messages (`aclk_rx_msgs.c`, the callers of
//! `aclk_send_bin_msg` and `proto_2_json.cc`).

macro_rules! named {
    ($(#[$doc:meta])* $type:ident { $($variant:ident = $name:literal,)* }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $type {
            $($variant,)*
        }

        impl $type {
            pub const ALL: &'static [Self] = &[$(Self::$variant,)*];

            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)*
                }
            }

            /// The one with exactly this name.
            pub fn from_name(name: &str) -> Option<Self> {
                match name {
                    $($name => Some(Self::$variant),)*
                    _ => None,
                }
            }
        }
    };
}

named! {
    /// A topic, by the name under which the reply of `/password` gives its path.
    Topic {
        Chart = "chart",
        Alarms = "alarms",
        Metadata = "meta",
        Command = "inbox-cmd",
        AgentConnection = "agent-connection",
        CommandV1 = "inbox-cmd-v1",
        CreateNodeInstance = "create-node-instance",
        NodeInstanceConnection = "node-instance-connection",
        ChartAndDimsUpdated = "chart-and-dims-updated",
        ChartConfigsUpdated = "chart-configs-updated",
        ResetCharts = "reset-charts",
        ChartRetentionUpdated = "chart-retention-updated",
        NodeInstanceInfo = "node-instance-info",
        AlarmLog = "alarm-log-v2",
        AlarmCheckpoint = "alarm-checkpoint",
        AlarmConfig = "alarm-config",
        AlarmSnapshot = "alarm-snapshot-v2",
        NodeInstanceCollectors = "node-instance-collectors",
        ContextsSnapshot = "contexts-snapshot",
        ContextsUpdated = "contexts-updated",
        NodeInstanceManifest = "node-instance-manifest",
    }
}

impl Topic {
    /// Whether a `/password` reply without this topic is refused. Older Clouds have no manifest topic.
    pub const fn is_compulsory(self) -> bool {
        !matches!(self, Self::NodeInstanceManifest)
    }
}

named! {
    /// A message of Cloud, by the name in its topic.
    RxMessage {
        Cmd = "cmd",
        CreateNodeInstanceResult = "CreateNodeInstanceResult",
        SendNodeInstances = "SendNodeInstances",
        StreamChartsAndDimensions = "StreamChartsAndDimensions",
        ChartsAndDimensionsAck = "ChartsAndDimensionsAck",
        UpdateChartConfigs = "UpdateChartConfigs",
        StartAlarmStreaming = "StartAlarmStreaming",
        SendAlarmCheckpoint = "SendAlarmCheckpoint",
        SendAlarmConfiguration = "SendAlarmConfiguration",
        SendAlarmSnapshot = "SendAlarmSnapshot",
        DisconnectReq = "DisconnectReq",
        ContextsCheckpoint = "ContextsCheckpoint",
        StopStreamingContexts = "StopStreamingContexts",
        CancelPendingRequest = "CancelPendingRequest",
    }
}

impl RxMessage {
    /// Cloud no longer sends it; one that arrives is logged and ignored.
    pub const fn is_obsolete(self) -> bool {
        matches!(
            self,
            Self::StreamChartsAndDimensions
                | Self::ChartsAndDimensionsAck
                | Self::UpdateChartConfigs
        )
    }
}

named! {
    /// A protobuf message of the Agent.
    TxMessage {
        UpdateAgentConnection = "UpdateAgentConnection",
        UpdateNodeInstanceConnection = "UpdateNodeInstanceConnection",
        CreateNodeInstance = "CreateNodeInstance",
        UpdateNodeInfo = "UpdateNodeInfo",
        UpdateNodeInstanceManifest = "UpdateNodeInstanceManifest",
        ProvideAlarmConfiguration = "ProvideAlarmConfiguration",
        AlarmSnapshot = "AlarmSnapshot",
        AlarmLogEntry = "AlarmLogEntry",
        UpdateNodeCollectors = "UpdateNodeCollectors",
        ContextsUpdated = "ContextsUpdated",
        ContextsSnapshot = "ContextsSnapshot",
    }
}

impl TxMessage {
    /// Where it is published.
    pub const fn topic(self) -> Topic {
        match self {
            Self::UpdateAgentConnection => Topic::AgentConnection,
            Self::UpdateNodeInstanceConnection => Topic::NodeInstanceConnection,
            Self::CreateNodeInstance => Topic::CreateNodeInstance,
            Self::UpdateNodeInfo => Topic::NodeInstanceInfo,
            Self::UpdateNodeInstanceManifest => Topic::NodeInstanceManifest,
            Self::ProvideAlarmConfiguration => Topic::AlarmConfig,
            Self::AlarmSnapshot => Topic::AlarmSnapshot,
            Self::AlarmLogEntry => Topic::AlarmLog,
            Self::UpdateNodeCollectors => Topic::NodeInstanceCollectors,
            Self::ContextsUpdated => Topic::ContextsUpdated,
            Self::ContextsSnapshot => Topic::ContextsSnapshot,
        }
    }
}
