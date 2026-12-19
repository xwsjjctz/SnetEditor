//! Configuration for one read-only multicast receiver.
//!
//! These values only describe how datagrams are received; the protocol parser
//! itself lives in [`snet_protocol`] and the credential-free defaults match the
//! field-verified UWin layout (data group `225.10.10.1:46286`).
//!
//! There is no configuration file: every receiver is described on the command
//! line with a `key=value;...` spec (see [`SnetConnectorConfig::parse_spec`]).

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::net::{Ipv4Addr, SocketAddr};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SnetConnectorConfig {
    pub id: String,
    pub name: String,
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    #[serde(default = "default_bind_address")]
    pub bind_address: String,
    #[serde(default = "default_multicast_groups")]
    pub multicast_groups: Vec<String>,
    #[serde(default = "default_interface_address")]
    pub interface_address: String,
    /// Decimal or `0x`-prefixed 64-bit project ID. Omit to accept any regular
    /// project ID while retaining all frame integrity checks.
    #[serde(default)]
    pub expected_project_id: Option<String>,
    /// UWin encodes a literal `UWin`/`Tech` marker to bypass project-ID matching.
    #[serde(default = "default_true")]
    pub allow_special_project_marker: bool,
    /// 只接受这些来源 IP 的报文（空 = 全部接受）。
    ///
    /// 现场多个机柜共用同一组播组时，用它可以分开采集：I/O 扫描帧带的是
    /// "UWin/Tech" 标记而不是工程 ID，光靠 `expected_project_id` 分不开。
    #[serde(default)]
    pub allowed_senders: Vec<String>,
    /// A current value older than this interval is reported as stale.
    #[serde(default = "default_stale_after_seconds")]
    pub stale_after_seconds: u32,
    /// Mapped current values are sampled into analytical history at most once
    /// per interval. Latest snapshots still update on every datagram.
    #[serde(default = "default_history_interval_seconds")]
    pub history_interval_seconds: u32,
}

fn enabled_by_default() -> bool {
    true
}
fn default_true() -> bool {
    true
}
fn default_bind_address() -> String {
    "0.0.0.0:46286".into()
}
fn default_multicast_groups() -> Vec<String> {
    vec![
        "225.10.10.0".into(),
        "225.10.10.1".into(),
        "225.10.11.0".into(),
        "225.10.11.1".into(),
    ]
}
fn default_interface_address() -> String {
    "0.0.0.0".into()
}
fn default_stale_after_seconds() -> u32 {
    15
}
fn default_history_interval_seconds() -> u32 {
    60
}

impl SnetConnectorConfig {
    /// Parse one command-line receiver spec: semicolon-separated `key=value` pairs.
    ///
    /// Keys (aliases in parentheses): `id`, `name`, `bind` (`bind_address`),
    /// `groups` (`multicast_groups`, comma-separated), `interface`
    /// (`interface_address`), `senders` (`allowed_senders`, comma-separated),
    /// `project-id` (`expected_project_id`), `special-marker`
    /// (`allow_special_project_marker`), `stale` (`stale_after_seconds`),
    /// `history` (`history_interval_seconds`), `enabled`. Omitted fields keep
    /// the defaults from [`SnetConnectorConfig::new`]; `id` may stay empty and
    /// be filled by [`parse_connector_specs`].
    pub fn parse_spec(spec: &str) -> Result<Self> {
        let mut connector = Self::new("", "");
        for pair in spec.split(';') {
            let pair = pair.trim();
            if pair.is_empty() {
                continue;
            }
            let (key, value) = pair
                .split_once('=')
                .with_context(|| format!("connector 项需要 key=value：`{pair}`"))?;
            let key = key.trim();
            let value = value.trim();
            match key {
                "id" => connector.id = value.to_owned(),
                "name" => connector.name = value.to_owned(),
                "bind" | "bind_address" | "bind-address" => {
                    connector.bind_address = value.to_owned()
                }
                "groups" | "multicast_groups" | "multicast-groups" => {
                    connector.multicast_groups = split_list(value)
                }
                "interface" | "interface_address" | "interface-address" => {
                    connector.interface_address = value.to_owned()
                }
                "senders" | "allowed_senders" | "allowed-senders" => {
                    connector.allowed_senders = split_list(value)
                }
                "project-id" | "project_id" | "expected_project_id" | "expected-project-id" => {
                    connector.expected_project_id = Some(value.to_owned())
                }
                "special-marker"
                | "allow_special_project_marker"
                | "allow-special-project-marker" => {
                    connector.allow_special_project_marker = parse_bool(key, value)?
                }
                "stale" | "stale_after_seconds" | "stale-after-seconds" => {
                    connector.stale_after_seconds = parse_u32(key, value)?
                }
                "history" | "history_interval_seconds" | "history-interval-seconds" => {
                    connector.history_interval_seconds = parse_u32(key, value)?
                }
                "enabled" => connector.enabled = parse_bool(key, value)?,
                other => bail!(
                    "未知的 connector 字段 `{other}`（可用：id, name, bind, groups, interface, senders, project-id, special-marker, stale, history, enabled）"
                ),
            }
        }
        Ok(connector)
    }

    /// A receiver with every field at its command-line default (`0.0.0.0:46286`, the four UWin groups,
    /// interface `0.0.0.0`, any project ID, no sender filter).
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            enabled: enabled_by_default(),
            bind_address: default_bind_address(),
            multicast_groups: default_multicast_groups(),
            interface_address: default_interface_address(),
            expected_project_id: None,
            allow_special_project_marker: default_true(),
            allowed_senders: Vec::new(),
            stale_after_seconds: default_stale_after_seconds(),
            history_interval_seconds: default_history_interval_seconds(),
        }
    }

    pub fn bind_address(&self) -> Result<SocketAddr> {
        self.bind_address
            .parse()
            .with_context(|| format!("invalid SNet bind address: {}", self.bind_address))
    }

    pub fn multicast_groups(&self) -> Result<Vec<Ipv4Addr>> {
        if self.multicast_groups.is_empty() {
            bail!(
                "SNet connector {} must configure a multicast group",
                self.id
            );
        }
        self.multicast_groups
            .iter()
            .map(|value| {
                let address: Ipv4Addr = value
                    .parse()
                    .with_context(|| format!("invalid SNet multicast group: {value}"))?;
                if !address.is_multicast() {
                    bail!("SNet address is not multicast: {address}");
                }
                Ok(address)
            })
            .collect()
    }

    pub fn interface_address(&self) -> Result<Ipv4Addr> {
        self.interface_address.parse().with_context(|| {
            format!(
                "invalid SNet interface IPv4 address: {}",
                self.interface_address
            )
        })
    }

    /// 解析 `allowed_senders`；空列表表示不限制。
    pub fn allowed_senders(&self) -> Result<Vec<Ipv4Addr>> {
        self.allowed_senders
            .iter()
            .map(|text| {
                text.parse::<Ipv4Addr>()
                    .with_context(|| format!("allowed_senders 里的地址无效：{text}"))
            })
            .collect()
    }

    pub fn expected_project_id(&self) -> Result<Option<u64>> {
        self.expected_project_id
            .as_deref()
            .map(|value| {
                let value = value.trim();
                if let Some(hex) = value
                    .strip_prefix("0x")
                    .or_else(|| value.strip_prefix("0X"))
                {
                    u64::from_str_radix(hex, 16)
                        .with_context(|| format!("invalid SNet project ID: {value}"))
                } else {
                    value
                        .parse()
                        .with_context(|| format!("invalid SNet project ID: {value}"))
                }
            })
            .transpose()
    }

    pub fn validate(&self) -> Result<()> {
        if self.id.trim().is_empty() {
            bail!("SNet connector id must not be empty");
        }
        if self.name.trim().is_empty() {
            bail!("SNet connector name must not be empty: {}", self.id);
        }
        if !self.bind_address()?.is_ipv4() {
            bail!("SNet bind address must be IPv4: {}", self.bind_address);
        }
        self.multicast_groups()?;
        self.interface_address()?;
        self.expected_project_id()?;
        self.allowed_senders()?;
        if self.stale_after_seconds == 0 {
            bail!("SNet stale-after interval must be greater than zero");
        }
        if self.history_interval_seconds == 0 {
            bail!("SNet history interval must be greater than zero");
        }
        Ok(())
    }
}

fn split_list(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

fn parse_bool(key: &str, value: &str) -> Result<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        other => bail!("connector 字段 `{key}` 需要 true/false，收到 `{other}`"),
    }
}

fn parse_u32(key: &str, value: &str) -> Result<u32> {
    value
        .trim()
        .parse::<u32>()
        .with_context(|| format!("connector 字段 `{key}` 需要非负整数，收到 `{value}`"))
}

/// Parse a batch of `--connector` specs, fill in missing `id`/`name` and check
/// that the result is unique and valid.
///
/// A single spec without `id` becomes `snet` / `snet`; several spec without
/// `id` become `snet-1`, `snet-2`, ….
pub fn parse_connector_specs(specs: &[String]) -> Result<Vec<SnetConnectorConfig>> {
    let mut connectors = Vec::with_capacity(specs.len());
    for (index, spec) in specs.iter().enumerate() {
        let mut connector = SnetConnectorConfig::parse_spec(spec)?;
        if connector.id.trim().is_empty() {
            connector.id = if specs.len() == 1 {
                "snet".into()
            } else {
                format!("snet-{}", index + 1)
            };
        }
        if connector.name.trim().is_empty() {
            connector.name = connector.id.clone();
        }
        connector.validate()?;
        connectors.push(connector);
    }
    let mut ids = std::collections::HashSet::new();
    for connector in &connectors {
        if !ids.insert(connector.id.clone()) {
            bail!("SNet connector id must be unique: {}", connector.id);
        }
    }
    Ok(connectors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_field_verified_network_layout() {
        let config = SnetConnectorConfig::new("snet", "SNet");
        assert!(config.enabled);
        assert_eq!(config.bind_address, "0.0.0.0:46286");
        assert_eq!(
            config.multicast_groups,
            ["225.10.10.0", "225.10.10.1", "225.10.11.0", "225.10.11.1"]
        );
        assert_eq!(config.stale_after_seconds, 15);
        assert_eq!(config.history_interval_seconds, 60);
        assert!(config.validate().is_ok());
    }

    #[test]
    fn rejects_non_multicast_groups_and_zero_intervals() {
        let mut config = SnetConnectorConfig::new("a", "A");
        config.multicast_groups = vec!["10.0.0.1".into()];
        assert!(config.multicast_groups().is_err());

        config.multicast_groups = vec!["225.10.10.0".into()];
        config.history_interval_seconds = 0;
        assert!(config.validate().is_err());

        config.history_interval_seconds = 60;
        config.stale_after_seconds = 0;
        assert!(config.validate().is_err());

        config.stale_after_seconds = 15;
        config.name = "  ".into();
        assert!(config.validate().is_err());
    }

    #[test]
    fn accepts_decimal_and_hex_project_ids() {
        let mut config = SnetConnectorConfig::new("a", "A");
        assert_eq!(config.expected_project_id().unwrap(), None);

        config.expected_project_id = Some("1234".into());
        assert_eq!(config.expected_project_id().unwrap(), Some(1234));

        config.expected_project_id = Some("0x4D2".into());
        assert_eq!(config.expected_project_id().unwrap(), Some(1234));

        config.expected_project_id = Some("nope".into());
        assert!(config.expected_project_id().is_err());
    }

    #[test]
    fn parses_a_full_cli_spec_and_rejects_unknown_keys() {
        let config = SnetConnectorConfig::parse_spec(
            "id=cs2;name=CS2 UWin SNet;bind=127.0.0.1:46287;\
             groups=225.10.11.0,225.10.11.1;interface=192.0.2.10;\
             senders=198.51.100.4,198.51.100.5;project-id=0x4D2;\
             special-marker=false;stale=20;history=30;enabled=true",
        )
        .unwrap();
        assert_eq!(config.id, "cs2");
        assert_eq!(config.name, "CS2 UWin SNet");
        assert_eq!(config.bind_address, "127.0.0.1:46287");
        assert_eq!(config.multicast_groups, ["225.10.11.0", "225.10.11.1"]);
        assert_eq!(config.interface_address, "192.0.2.10");
        assert_eq!(config.allowed_senders, ["198.51.100.4", "198.51.100.5"]);
        assert_eq!(config.expected_project_id.as_deref(), Some("0x4D2"));
        assert!(!config.allow_special_project_marker);
        assert_eq!(
            (config.stale_after_seconds, config.history_interval_seconds),
            (20, 30)
        );
        assert!(config.validate().is_ok());

        assert!(SnetConnectorConfig::parse_spec("id=a;multicast_group=225.10.10.0").is_err());
        assert!(SnetConnectorConfig::parse_spec("id=a;stale=oops").is_err());
        assert!(SnetConnectorConfig::parse_spec("id=a;special-marker=maybe").is_err());
    }

    #[test]
    fn spec_batch_fills_default_ids_and_rejects_duplicates() {
        let one = parse_connector_specs(&["interface=192.0.2.10".to_string()]).unwrap();
        assert_eq!((one[0].id.as_str(), one[0].name.as_str()), ("snet", "snet"));

        let two = parse_connector_specs(&[
            "interface=192.0.2.10".to_string(),
            "interface=192.0.2.10".to_string(),
        ])
        .unwrap();
        assert_eq!(two[0].id, "snet-1");
        assert_eq!(two[1].id, "snet-2");

        assert!(parse_connector_specs(&[
            "id=a;interface=192.0.2.10".to_string(),
            "id=a;interface=192.0.2.10".to_string(),
        ])
        .is_err());
    }
}
