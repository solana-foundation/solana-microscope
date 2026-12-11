use std::{
    collections::{BTreeMap, BTreeSet},
    env, fmt,
    path::{Path, PathBuf},
    str::FromStr,
};

use anyhow::{bail, Context};
use heck::ToSnakeCase;
use serde::{
    de::{
        value::{MapAccessDeserializer, SeqAccessDeserializer},
        MapAccess, SeqAccess, Visitor,
    },
    Deserialize, Deserializer, Serialize,
};
use solana_pubkey::Pubkey;

use crate::{alerting::RPC_POLL_FAILURE_WINDOW_SECONDS, loader, multisig::action_names};

const GRAFANA_SCHEDULER_INTERVAL_SECONDS: u64 = 10;
const MIN_RPC_POLL_INTERVAL_SECONDS: u64 = 1;
const MAX_RPC_POLL_INTERVAL_SECONDS: u64 = 300;
const MIN_RPC_REPLAY_WINDOW_SLOTS: u64 = 1;
const MAX_RPC_REPLAY_WINDOW_SLOTS: u64 = 100_000;
const MAX_EXACT_LOKI_INTEGER: u64 = 1 << 53;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlertKind {
    #[default]
    Event,
    Instruction,
    Multisig,
    #[serde(rename = "program_upgrade")]
    ProgramUpgrade,
}

impl AlertKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Event => "event",
            Self::Instruction => "instruction",
            Self::Multisig => "multisig",
            Self::ProgramUpgrade => "program_upgrade",
        }
    }

    /// A failed multisig step or loader instruction changes nothing on chain,
    /// so these alerts never fire on one.
    pub const fn matches_successful_only(self) -> bool {
        matches!(self, Self::Multisig | Self::ProgramUpgrade)
    }
}

impl fmt::Display for AlertKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlertSeverity {
    Critical,
    Error,
    Warning,
    Info,
}

impl AlertSeverity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info",
        }
    }
}

impl fmt::Display for AlertSeverity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlertChannel {
    Slack,
    Telegram,
    Pagerduty,
}

impl AlertChannel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Slack => "slack",
            Self::Telegram => "telegram",
            Self::Pagerduty => "pagerduty",
        }
    }
}

impl fmt::Display for AlertChannel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Who a Slack notification tags: one member by user ID, or everyone in the
/// channel the webhook posts to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(try_from = "String")]
pub enum SlackMention {
    Here,
    Channel,
    User(String),
}

impl SlackMention {
    /// Unique per mention and short enough that a contact point named after
    /// it stays within Grafana's 40-character UID limit. Lowercase like every
    /// other generated UID, so the exporter's sorted file lists compare.
    pub fn name(&self) -> String {
        match self {
            Self::Here => "here".to_string(),
            Self::Channel => "channel".to_string(),
            Self::User(id) => id.to_ascii_lowercase(),
        }
    }
}

impl TryFrom<String> for SlackMention {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "@here" => Ok(Self::Here),
            "@channel" => Ok(Self::Channel),
            id if is_slack_user_id(id) => Ok(Self::User(value)),
            _ => Err(format!(
                "invalid slack mention {value:?}: expected a Slack user ID such as \
                 U0123ABCDEF, \"@here\" or \"@channel\""
            )),
        }
    }
}

/// The upper bound keeps `microscope-slack-<id>` within Grafana's UID limit.
fn is_slack_user_id(id: &str) -> bool {
    (9..=23).contains(&id.len())
        && id.starts_with(['U', 'W'])
        && id
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlertMatch {
    #[default]
    All,
    Any,
}

impl AlertMatch {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Any => "any",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlertConditionOperator {
    Exists,
    Contains,
    Eq,
    Ne,
    Gt,
    Gte,
    Lt,
    Lte,
}

impl AlertConditionOperator {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exists => "exists",
            Self::Contains => "contains",
            Self::Eq => "eq",
            Self::Ne => "ne",
            Self::Gt => "gt",
            Self::Gte => "gte",
            Self::Lt => "lt",
            Self::Lte => "lte",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AlertConditionValue {
    Integer(i64),
    Float(f64),
    Boolean(bool),
    String(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlertCondition {
    pub field: String,
    pub operator: AlertConditionOperator,
    #[serde(default)]
    pub value: Option<AlertConditionValue>,
}

pub(crate) fn validate_field_path(field: &str) -> anyhow::Result<()> {
    if field.is_empty()
        || field.split('.').any(|segment| {
            let mut characters = segment.chars();
            !matches!(characters.next(), Some(first) if first == '_' || first.is_ascii_alphabetic())
                || characters
                    .any(|character| character != '_' && !character.is_ascii_alphanumeric())
        })
    {
        bail!(
            "field {field:?} must be a dot-separated JSON path containing letters, numbers, and underscores"
        );
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AlertRule {
    #[serde(default)]
    pub kind: AlertKind,
    pub name: String,
    #[serde(default, rename = "match")]
    pub match_mode: AlertMatch,
    #[serde(default)]
    pub conditions: Vec<AlertCondition>,
    pub severity: AlertSeverity,
    #[serde(default)]
    pub channels: Vec<AlertChannel>,
    #[serde(default)]
    pub lookback_window_seconds: Option<u64>,
    #[serde(default)]
    pub evaluation_interval_seconds: Option<u64>,
    #[serde(default)]
    pub program_id: Option<String>,
    #[serde(default)]
    pub slack_mention: Option<SlackMention>,
    #[serde(default)]
    pub label_fields: Vec<String>,
}

pub const MAX_LABEL_FIELDS: usize = 5;

/// The words of the keyword table in Loki 3.7.3's lexer, matched in any case. A
/// label named one breaks the query, except `ip` and `label_replace`, which lex
/// as names unless a `(` follows them.
const LOGQL_KEYWORDS: &[&str] = &[
    "and",
    "bool",
    "by",
    "decolorize",
    "drop",
    "group_left",
    "group_right",
    "ignoring",
    "ip",
    "json",
    "keep",
    "label_format",
    "label_replace",
    "line_format",
    "logfmt",
    "of",
    "offset",
    "on",
    "or",
    "pattern",
    "regexp",
    "unless",
    "unpack",
    "unwrap",
    "variants",
    "without",
];

pub fn label_name(field: &str) -> String {
    field.replace('.', "_")
}

fn why_label_is_reserved(name: &str) -> Option<&'static str> {
    if name.starts_with("__") {
        return Some("Grafana and Loki reserve");
    }
    if name
        .strip_prefix("condition_")
        .is_some_and(|index| !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return Some("the alert query uses for a condition");
    }
    if LOGQL_KEYWORDS.contains(&name.to_ascii_lowercase().as_str()) {
        return Some("LogQL reads as a keyword");
    }
    match name {
        "kind" | "signal" | "scope" | "signature" | "failed" => {
            Some("the alert query already extracts")
        }
        "channel" | "program_id" | "severity" | "signal_kind" | "signal_name" => {
            Some("is already a label of the rule")
        }
        "alertname" | "grafana_folder" => Some("Grafana sets"),
        // Loki renames a parsed label that shares a stream label's name, so
        // the query would group by the stream's value instead of the record's.
        "service_name" | "service" | "deployment" | "env" | "detected_level" | "backfill_run" => {
            Some("is a log stream label")
        }
        _ => None,
    }
}

fn validate_label_fields(fields: &[String]) -> anyhow::Result<()> {
    if fields.len() > MAX_LABEL_FIELDS {
        bail!(
            "label_fields holds {} fields; at most {MAX_LABEL_FIELDS} are allowed",
            fields.len()
        );
    }
    let mut fields_by_label = BTreeMap::new();
    for field in fields {
        validate_field_path(field).context("invalid label_fields entry")?;
        let label = label_name(field);
        if let Some(reason) = why_label_is_reserved(&label) {
            bail!("label_fields entry {field:?} becomes label {label}, which {reason}");
        }
        if let Some(previous) = fields_by_label.insert(label.clone(), field) {
            bail!("label_fields entries {previous:?} and {field:?} both become label {label}");
        }
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct AlertingConfig {
    pub lookback_window_seconds: u64,
    pub evaluation_interval_seconds: u64,
    /// `{signature}` is replaced with the matched transaction's signature.
    pub explorer_transaction_url: String,
    /// A poller failing a share of its polls indefinitely leaves every
    /// freshness and lag rule green, so the failure count itself has to be
    /// alertable. How long a provider stays broken before that count pages
    /// depends on the provider, so the duration is the knob rather than the
    /// count: the rule divides it by the poll interval.
    pub rpc_poll_sustained_failure_seconds: u64,
    /// Grafana honours the pending period for the Error state too, so a
    /// datasource that stays unreachable pages while a single failed
    /// evaluation does not. A rule pends only while its condition holds, so
    /// log-backed rules cap this at half their window.
    pub health_pending_period_seconds: u64,
    pub health_slack_mention: Option<SlackMention>,
    /// Opt-in, because Grafana Cloud's notification-policy tree belongs to the whole org.
    pub own_policy_tree: bool,
}

impl Default for AlertingConfig {
    fn default() -> Self {
        Self {
            lookback_window_seconds: 60,
            evaluation_interval_seconds: 10,
            explorer_transaction_url: "https://explorer.solana.com/tx/{signature}".to_string(),
            rpc_poll_sustained_failure_seconds: 45,
            health_pending_period_seconds: 300,
            health_slack_mention: None,
            own_policy_tree: false,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct DashboardConfig {
    pub event_fields: Vec<String>,
    pub multisig_fields: Vec<String>,
}

impl Default for DashboardConfig {
    fn default() -> Self {
        Self {
            event_fields: ["name", "source", "signature", "slot", "failed"]
                .into_iter()
                .map(str::to_string)
                .collect(),
            multisig_fields: [
                "action",
                "squads_version",
                "instruction",
                "signature",
                "slot",
                "failed",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MultisigVersion {
    V3,
    V4,
    V5,
}

impl MultisigVersion {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::V3 => "v3",
            Self::V4 => "v4",
            Self::V5 => "v5",
        }
    }
}

impl fmt::Display for MultisigVersion {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MultisigConfig {
    pub vault_address: String,
    pub state_address: String,
    pub version: MultisigVersion,
}

impl MultisigConfig {
    pub fn vault_pubkey(&self) -> Pubkey {
        Pubkey::from_str(&self.vault_address)
            .expect("multisig.vault_address is validated while loading config")
    }

    pub fn state_pubkey(&self) -> Pubkey {
        Pubkey::from_str(&self.state_address)
            .expect("multisig.state_address is validated while loading config")
    }
}

fn one_or_many_multisigs<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<MultisigConfig>, D::Error> {
    struct OneOrMany;

    impl<'de> Visitor<'de> for OneOrMany {
        type Value = Vec<MultisigConfig>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a [multisig] table or [[multisig]] array of tables")
        }

        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            MultisigConfig::deserialize(MapAccessDeserializer::new(map)).map(|one| vec![one])
        }

        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
            Vec::deserialize(SeqAccessDeserializer::new(seq))
        }
    }

    deserializer.deserialize_any(OneOrMany)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DatasourceMode {
    #[default]
    Yellowstone,
    Rpc,
}

impl DatasourceMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Yellowstone => "yellowstone",
            Self::Rpc => "rpc",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DatasourceConfig {
    pub mode: DatasourceMode,
    pub poll_interval_seconds: u64,
    pub replay_window_slots: u64,
}

impl Default for DatasourceConfig {
    fn default() -> Self {
        Self {
            mode: DatasourceMode::Yellowstone,
            poll_interval_seconds: 5,
            replay_window_slots: 600,
        }
    }
}

impl DatasourceConfig {
    pub fn polls_rpc(&self) -> bool {
        self.polls_rpc_with(env::var("RPC_URL").ok().as_deref())
    }

    pub fn polls_rpc_with(&self, rpc_url: Option<&str>) -> bool {
        self.mode == DatasourceMode::Rpc || rpc_url.is_some_and(|url| !url.trim().is_empty())
    }

    pub const fn rpc_poll_stale_after_seconds(&self) -> u64 {
        let threshold = self.poll_interval_seconds.saturating_mul(6);
        if threshold < 60 {
            60
        } else {
            threshold
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProgramConfig {
    pub program_id: String,
    pub idl_path: String,
}

impl ProgramConfig {
    pub fn pubkey(&self) -> Pubkey {
        Pubkey::from_str(&self.program_id).expect("program_id is validated while loading config")
    }

    pub fn resolved_idl_path(&self, config_path: &Path) -> PathBuf {
        config_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(&self.idl_path)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    program_id: Option<String>,
    #[serde(default)]
    idl_path: Option<String>,
    #[serde(default)]
    pub programs: Vec<ProgramConfig>,
    #[serde(
        default,
        rename = "multisig",
        deserialize_with = "one_or_many_multisigs"
    )]
    pub multisigs: Vec<MultisigConfig>,
    #[serde(default)]
    pub datasource: DatasourceConfig,
    #[serde(default)]
    pub alerting: AlertingConfig,
    #[serde(default)]
    pub dashboard: DashboardConfig,
    #[serde(default, rename = "alerts")]
    pub alert_rules: Vec<AlertRule>,
}

impl Config {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("reading config file {}", path.display()))?;
        let config =
            Self::parse(&raw).with_context(|| format!("parsing config file {}", path.display()))?;
        config.validate(path)?;
        Ok(config)
    }

    pub(crate) fn parse(raw: &str) -> anyhow::Result<Self> {
        let mut config: Self = toml::from_str(raw)?;
        match (config.program_id.take(), config.idl_path.take()) {
            (None, None) => {}
            (Some(program_id), Some(idl_path)) if config.programs.is_empty() => {
                config.programs.push(ProgramConfig {
                    program_id,
                    idl_path,
                });
            }
            (Some(_), Some(_)) => {
                bail!("set either the top-level program_id and idl_path or [[programs]], not both")
            }
            _ => bail!("program_id and idl_path must be set together"),
        }
        Ok(config)
    }

    pub fn program_ids(&self) -> Vec<Pubkey> {
        self.programs.iter().map(ProgramConfig::pubkey).collect()
    }

    /// The programs an event or instruction alert watches: the one it names,
    /// or every configured program.
    pub fn alert_program_ids<'a>(&'a self, alert: &'a AlertRule) -> Vec<&'a str> {
        match &alert.program_id {
            Some(program_id) => vec![program_id.as_str()],
            None => self
                .programs
                .iter()
                .map(|program| program.program_id.as_str())
                .collect(),
        }
    }

    fn validate(&self, config_path: &Path) -> anyhow::Result<()> {
        if self.programs.is_empty() {
            bail!("no program is configured: set program_id and idl_path, or add [[programs]]");
        }
        let mut program_ids = BTreeSet::new();
        for program in &self.programs {
            Pubkey::from_str(&program.program_id)
                .with_context(|| format!("invalid program_id {}", program.program_id))?;
            if !program_ids.insert(program.program_id.as_str()) {
                bail!("duplicate program_id {}", program.program_id);
            }
            let idl_path = program.resolved_idl_path(config_path);
            if !idl_path.is_file() {
                bail!("IDL file {} does not exist", idl_path.display());
            }
        }
        let mut vault_addresses = BTreeSet::new();
        let mut state_addresses = BTreeSet::new();
        for multisig in &self.multisigs {
            let vault_address = Pubkey::from_str(&multisig.vault_address).with_context(|| {
                format!("invalid multisig.vault_address {}", multisig.vault_address)
            })?;
            let state_address = Pubkey::from_str(&multisig.state_address).with_context(|| {
                format!("invalid multisig.state_address {}", multisig.state_address)
            })?;
            if !vault_addresses.insert(vault_address) {
                bail!("duplicate multisig.vault_address {vault_address}");
            }
            if !state_addresses.insert(state_address) {
                bail!("duplicate multisig.state_address {state_address}");
            }
        }

        if !(MIN_RPC_POLL_INTERVAL_SECONDS..=MAX_RPC_POLL_INTERVAL_SECONDS)
            .contains(&self.datasource.poll_interval_seconds)
        {
            bail!(
                "datasource.poll_interval_seconds must be between {MIN_RPC_POLL_INTERVAL_SECONDS} and {MAX_RPC_POLL_INTERVAL_SECONDS}"
            );
        }
        if !(MIN_RPC_REPLAY_WINDOW_SLOTS..=MAX_RPC_REPLAY_WINDOW_SLOTS)
            .contains(&self.datasource.replay_window_slots)
        {
            bail!(
                "datasource.replay_window_slots must be between {MIN_RPC_REPLAY_WINDOW_SLOTS} and {MAX_RPC_REPLAY_WINDOW_SLOTS}"
            );
        }

        validate_timing(
            self.alerting.lookback_window_seconds,
            self.alerting.evaluation_interval_seconds,
        )
        .context("invalid alerting defaults")?;

        if !(1..=RPC_POLL_FAILURE_WINDOW_SECONDS)
            .contains(&self.alerting.rpc_poll_sustained_failure_seconds)
        {
            bail!(
                "alerting.rpc_poll_sustained_failure_seconds must be between 1 and {RPC_POLL_FAILURE_WINDOW_SECONDS}, the window the rule counts failures over"
            );
        }
        if self.alerting.health_pending_period_seconds == 0 {
            bail!("alerting.health_pending_period_seconds must be greater than zero");
        }
        if self.alerting.health_slack_mention.is_some()
            && !self
                .alert_rules
                .iter()
                .any(|alert| alert.channels.contains(&AlertChannel::Slack))
        {
            bail!(
                "alerting.health_slack_mention is set but no alert uses the slack channel, \
                 so no health alert notifies Slack"
            );
        }

        validate_dashboard_fields("event_fields", &self.dashboard.event_fields)?;
        validate_dashboard_fields("multisig_fields", &self.dashboard.multisig_fields)?;

        let mut idl_signals = None;
        for (index, alert) in self.alert_rules.iter().enumerate() {
            if matches!(alert.kind, AlertKind::Multisig) && self.multisigs.is_empty() {
                bail!(
                    "alerts entry at index {index} has kind multisig \
                     but no [multisig] section is configured"
                );
            }
            alert
                .validate(&self.alerting)
                .with_context(|| format!("invalid alerts entry at index {index}"))?;

            if let Some(program_id) = &alert.program_id {
                if alert.kind == AlertKind::Multisig {
                    bail!(
                        "alerts entry at index {index} sets program_id, \
                         which multisig alerts do not take"
                    );
                }
                if !program_ids.contains(program_id.as_str()) {
                    bail!(
                        "alerts entry at index {index} names program_id {program_id},                          which is not a configured program"
                    );
                }
            }

            let known_names: Vec<&str> = match alert.kind {
                AlertKind::Event | AlertKind::Instruction => {
                    let signals = match idl_signals.as_ref() {
                        Some(signals) => signals,
                        None => idl_signals.insert(
                            self.programs
                                .iter()
                                .map(|program| {
                                    IdlSignalNames::read(&program.resolved_idl_path(config_path))
                                })
                                .collect::<anyhow::Result<Vec<_>>>()?,
                        ),
                    };
                    self.programs
                        .iter()
                        .zip(signals)
                        .filter(|(program, _)| {
                            alert
                                .program_id
                                .as_ref()
                                .is_none_or(|program_id| *program_id == program.program_id)
                        })
                        .flat_map(|(_, signals)| match alert.kind {
                            AlertKind::Event => &signals.events,
                            _ => &signals.instructions,
                        })
                        .map(String::as_str)
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect()
                }
                AlertKind::ProgramUpgrade => loader::Action::ALL
                    .iter()
                    .map(|action| action.as_str())
                    .collect(),
                AlertKind::Multisig => self
                    .multisigs
                    .iter()
                    .flat_map(|multisig| action_names(multisig.version))
                    .copied()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
            };
            if !known_names.contains(&alert.name.as_str()) {
                bail!(
                    "alerts entry at index {index} names an unknown {} signal {:?}; \
                     this deployment emits {}",
                    alert.kind,
                    alert.name,
                    known_names.join(", ")
                );
            }
        }

        Ok(())
    }
}

struct IdlSignalNames {
    instructions: BTreeSet<String>,
    events: BTreeSet<String>,
}

impl IdlSignalNames {
    fn read(idl_path: &Path) -> anyhow::Result<Self> {
        let raw = std::fs::read(idl_path)
            .with_context(|| format!("reading IDL file {}", idl_path.display()))?;
        let idl: serde_json::Value = serde_json::from_slice(&raw)
            .with_context(|| format!("parsing IDL file {}", idl_path.display()))?;
        let program = idl.get("program").unwrap_or(&idl);
        Ok(Self {
            instructions: declared_names(program, "instructions"),
            events: declared_names(program, "events"),
        })
    }
}

fn declared_names(program: &serde_json::Value, section: &str) -> BTreeSet<String> {
    program[section]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry["name"].as_str())
        .map(str::to_snake_case)
        .collect()
}

fn validate_dashboard_fields(name: &str, fields: &[String]) -> anyhow::Result<()> {
    if fields.is_empty() {
        bail!("dashboard.{name} must contain at least one field");
    }
    let mut unique_fields = BTreeSet::new();
    for field in fields {
        validate_field_path(field).with_context(|| format!("invalid dashboard {name} field"))?;
        if !unique_fields.insert(field) {
            bail!("duplicate dashboard {name} field {field}");
        }
    }
    Ok(())
}

impl AlertRule {
    fn validate(&self, defaults: &AlertingConfig) -> anyhow::Result<()> {
        if self.name.trim().is_empty() {
            bail!("name must not be empty");
        }
        let mut unique_channels = BTreeSet::new();
        for channel in &self.channels {
            if !unique_channels.insert(channel) {
                bail!("duplicate channel {channel}");
            }
        }
        if self.slack_mention.is_some() && !unique_channels.contains(&AlertChannel::Slack) {
            bail!("slack_mention is set but channels does not include slack");
        }
        for (index, condition) in self.conditions.iter().enumerate() {
            condition
                .validate()
                .with_context(|| format!("invalid condition at index {index}"))?;
            if self.kind.matches_successful_only() && condition.field == "failed" {
                bail!(
                    "condition at index {index} is redundant or unsatisfiable: {} alerts \
                     already match successful activity only",
                    self.kind
                );
            }
        }
        validate_label_fields(&self.label_fields)?;
        validate_timing(
            self.lookback_window_seconds(defaults),
            self.evaluation_interval_seconds(defaults),
        )?;

        Ok(())
    }

    pub fn lookback_window_seconds(&self, defaults: &AlertingConfig) -> u64 {
        self.lookback_window_seconds
            .unwrap_or(defaults.lookback_window_seconds)
    }

    pub fn evaluation_interval_seconds(&self, defaults: &AlertingConfig) -> u64 {
        self.evaluation_interval_seconds
            .unwrap_or(defaults.evaluation_interval_seconds)
    }
}

impl AlertCondition {
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        validate_field_path(&self.field)?;

        if let Some(AlertConditionValue::Integer(value)) = self.value {
            if value.unsigned_abs() > MAX_EXACT_LOKI_INTEGER {
                bail!(
                    "integer condition value {value} exceeds {MAX_EXACT_LOKI_INTEGER}; Loki \
                     compares numbers as float64, so larger values match neighbouring integers. \
                     Quote the value to compare it as an exact string instead"
                );
            }
        }

        match (self.operator, &self.value) {
            (AlertConditionOperator::Exists, None) => {}
            (AlertConditionOperator::Exists, Some(_)) => {
                bail!("operator exists does not accept a value");
            }
            (_, None) => bail!("operator {} requires a value", self.operator.as_str()),
            (AlertConditionOperator::Contains, Some(AlertConditionValue::String(value))) => {
                if value.is_empty() {
                    bail!("operator contains requires a non-empty string value");
                }
            }
            (AlertConditionOperator::Contains, Some(_)) => {
                bail!("operator contains requires a string value");
            }
            (
                AlertConditionOperator::Gt
                | AlertConditionOperator::Gte
                | AlertConditionOperator::Lt
                | AlertConditionOperator::Lte,
                Some(AlertConditionValue::Integer(_)),
            ) => {}
            (
                AlertConditionOperator::Gt
                | AlertConditionOperator::Gte
                | AlertConditionOperator::Lt
                | AlertConditionOperator::Lte,
                Some(AlertConditionValue::Float(value)),
            ) if value.is_finite() => {}
            (
                AlertConditionOperator::Gt
                | AlertConditionOperator::Gte
                | AlertConditionOperator::Lt
                | AlertConditionOperator::Lte,
                Some(_),
            ) => bail!(
                "operator {} requires a finite numeric value",
                self.operator.as_str()
            ),
            (
                AlertConditionOperator::Eq | AlertConditionOperator::Ne,
                Some(AlertConditionValue::Float(value)),
            ) if !value.is_finite() => bail!(
                "operator {} requires a finite numeric value",
                self.operator.as_str()
            ),
            (AlertConditionOperator::Eq | AlertConditionOperator::Ne, Some(_)) => {}
        }

        Ok(())
    }
}

fn validate_timing(
    lookback_window_seconds: u64,
    evaluation_interval_seconds: u64,
) -> anyhow::Result<()> {
    if lookback_window_seconds == 0 {
        bail!("lookback_window_seconds must be greater than zero");
    }
    if evaluation_interval_seconds == 0 {
        bail!("evaluation_interval_seconds must be greater than zero");
    }
    if !evaluation_interval_seconds.is_multiple_of(GRAFANA_SCHEDULER_INTERVAL_SECONDS) {
        bail!(
            "evaluation_interval_seconds must be a multiple of the Grafana scheduler interval \
             ({GRAFANA_SCHEDULER_INTERVAL_SECONDS} seconds)"
        );
    }
    if lookback_window_seconds < evaluation_interval_seconds {
        bail!(
            "lookback_window_seconds must be greater than or equal to evaluation_interval_seconds"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;
