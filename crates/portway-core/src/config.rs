//! Explicit configuration for embedded forwarders.
use crate::telemetry::Telemetry;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::{collections::BTreeMap, time::Duration};

/// Optional time-to-headers budgets, keyed by the router's route names.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct TimeoutConfig {
    pub routes: BTreeMap<String, RouteTimeouts>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct RouteTimeouts {
    pub response_headers_seconds: Option<u64>,
}

impl TimeoutConfig {
    pub fn validate(&self) -> Result<(), String> {
        for (name, route) in &self.routes {
            if let Some(seconds) = route.response_headers_seconds
                && (seconds == 0
                    || std::time::Instant::now()
                        .checked_add(Duration::from_secs(seconds))
                        .is_none())
            {
                return Err(format!(
                    "timeouts.routes.{name}.response_headers_seconds must be positive and representable"
                ));
            }
        }
        Ok(())
    }

    pub fn validate_routes<'a>(
        &self,
        names: impl IntoIterator<Item = &'a str>,
    ) -> Result<(), String> {
        let names: Vec<_> = names.into_iter().collect();
        for name in self.routes.keys() {
            if !names.contains(&name.as_str()) {
                return Err(format!("timeouts names unknown route {name:?}"));
            }
        }
        Ok(())
    }

    pub(crate) fn response_headers(&self, name: &str) -> Option<Duration> {
        self.routes
            .get(name)?
            .response_headers_seconds
            .map(Duration::from_secs)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CodingPreference {
    #[default]
    Auto,
    Zstd,
    Gzip,
    Off,
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DictionaryPreference {
    #[default]
    Auto,
    Off,
}
impl std::str::FromStr for CodingPreference {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "auto" => Ok(Self::Auto),
            "zstd" => Ok(Self::Zstd),
            "gzip" => Ok(Self::Gzip),
            "off" => Ok(Self::Off),
            _ => Err("expected auto, zstd, gzip or off".into()),
        }
    }
}
impl std::str::FromStr for DictionaryPreference {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "auto" => Ok(Self::Auto),
            "off" => Ok(Self::Off),
            _ => Err("expected auto or off".into()),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ForwarderConfig {
    /// Standalone configuration supplies this from the top-level `[timeouts]`.
    #[serde(skip)]
    pub timeouts: TimeoutConfig,
    pub coding: CodingPreference,
    /// Origin policy is selected by receiver configuration, not sender TOML.
    #[serde(skip)]
    pub origin_compression: crate::origin::OriginCompressionConfig,
    /// Measure upstream TCP counter deltas for nonempty uploads on Linux.
    /// The standalone CLI enables this on receiver routes.
    #[serde(skip)]
    pub record_tcp_stats: bool,
    pub dict: DictionaryPreference,
    pub level: i32,
    pub min_bytes: usize,
    pub max_body_bytes: usize,
    /// Standalone configuration supplies this from the top-level `[pool]`.
    #[serde(skip)]
    pub pool: crate::pool::PoolConfig,
    /// Confirmed bodies the sender keeps per route, across every credential
    /// context (`None` keeps the ring's default of eight).
    pub ring_max_entries: Option<usize>,
    /// Confirmed bodies the sender keeps per credential context (`None` for
    /// no separate cap). A receiver keeps `dictionaries_per_scope` of them.
    pub ring_max_entries_per_scope: Option<usize>,
    /// Bytes of confirmed bodies the sender keeps per route (`None` keeps the
    /// ring's default of 64MiB; `0` keeps none).
    pub ring_max_bytes: Option<usize>,
    /// Seconds before a confirmed body expires (`None` for no expiry), counted
    /// from its confirmation.
    pub ring_ttl_seconds: Option<u64>,
    /// Ask for a body of 2MiB or more to be stored the first time it is seen,
    /// rather than once similar content has recurred.
    pub seed_large_first_turn: bool,
    /// Absolute fallback path. Probing always tries Portway capabilities first.
    pub probe_path: Option<String>,
    #[serde(skip)]
    pub telemetry: Arc<Telemetry>,
}
impl Default for ForwarderConfig {
    fn default() -> Self {
        Self {
            timeouts: TimeoutConfig::default(),
            coding: CodingPreference::Auto,
            origin_compression: Default::default(),
            record_tcp_stats: false,
            dict: DictionaryPreference::Auto,
            level: 11,
            min_bytes: 1024,
            max_body_bytes: 256 << 20,
            pool: Default::default(),
            ring_max_entries: None,
            ring_max_entries_per_scope: None,
            ring_max_bytes: None,
            ring_ttl_seconds: None,
            seed_large_first_turn: false,
            probe_path: None,
            telemetry: Arc::default(),
        }
    }
}
impl ForwarderConfig {
    pub fn validate(&self) -> Result<(), String> {
        self.timeouts.validate()?;
        if !(1..=19).contains(&self.level) {
            return Err("compression level must be 1..19".into());
        }
        if self.max_body_bytes == 0 {
            return Err("max_body_bytes must be positive".into());
        }
        for (name, limit) in [
            ("ring_max_entries", self.ring_max_entries),
            (
                "ring_max_entries_per_scope",
                self.ring_max_entries_per_scope,
            ),
        ] {
            if limit == Some(0) {
                return Err(format!("{name} must be positive"));
            }
        }
        if self.ring_ttl_seconds == Some(0) {
            return Err("ring_ttl_seconds must be positive".into());
        }
        self.pool.validate()?;
        if let Some(path) = &self.probe_path {
            let uri: http::Uri = path.parse().map_err(|_| "invalid probe_path")?;
            if !path.starts_with('/')
                || path.starts_with("//")
                || uri.authority().is_some()
                || uri.query().is_some()
            {
                return Err("probe_path must be an absolute origin path without a query".into());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_timeouts_reject_unrepresentable_durations() {
        let config = TimeoutConfig {
            routes: BTreeMap::from([(
                "upstream".into(),
                RouteTimeouts {
                    response_headers_seconds: Some(u64::MAX),
                },
            )]),
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn ring_and_pool_limits_default_to_unset_and_reject_zero() {
        let defaults = ForwarderConfig::default();
        defaults.validate().unwrap();
        assert_eq!(defaults.ring_max_entries, None);
        assert_eq!(defaults.ring_max_entries_per_scope, None);
        assert_eq!(defaults.ring_max_bytes, None);
        assert_eq!(defaults.ring_ttl_seconds, None);
        assert!(!defaults.seed_large_first_turn);
        assert_eq!(defaults.pool, crate::pool::PoolConfig::default());

        ForwarderConfig {
            ring_max_entries: Some(4096),
            ring_max_entries_per_scope: Some(16),
            // A zero budget keeps no bodies, which is a setting, not an error.
            ring_max_bytes: Some(0),
            ring_ttl_seconds: Some(3600),
            seed_large_first_turn: true,
            pool: crate::pool::PoolConfig {
                max_idle: 64,
                idle_timeout_seconds: 900,
            },
            ..ForwarderConfig::default()
        }
        .validate()
        .unwrap();

        // Each refusal names the one setting that is wrong.
        for (config, setting) in [
            (
                ForwarderConfig {
                    ring_max_entries: Some(0),
                    ..ForwarderConfig::default()
                },
                "ring_max_entries",
            ),
            (
                ForwarderConfig {
                    ring_max_entries_per_scope: Some(0),
                    ..ForwarderConfig::default()
                },
                "ring_max_entries_per_scope",
            ),
            (
                ForwarderConfig {
                    ring_ttl_seconds: Some(0),
                    ..ForwarderConfig::default()
                },
                "ring_ttl_seconds",
            ),
            (
                ForwarderConfig {
                    max_body_bytes: 0,
                    ..ForwarderConfig::default()
                },
                "max_body_bytes",
            ),
        ] {
            assert_eq!(
                config.validate().unwrap_err(),
                format!("{setting} must be positive")
            );
        }
    }
}
