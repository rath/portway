//! Portway's application arguments.
#[cfg(feature = "tui")]
use crate::tui::state::{COLUMNS, Column};
#[cfg(feature = "tui")]
use crate::tui::theme::{self, THEMES, Theme};
use clap::{Parser, ValueEnum};
pub use portway_core::config::{CodingPreference as CodingArg, DictionaryPreference as DictArg};
use std::{path::PathBuf, time::Duration};
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum Mode {
    #[default]
    Forward,
    Receive,
}
#[derive(Debug, Clone, Parser)]
#[command(
    name = "portway",
    version = crate::VERSION,
    about = "A compression-first HTTP forwarder",
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true
)]
pub struct Args {
    #[command(subcommand)]
    pub command: Option<crate::setup::Command>,
    /// Forward requests, or receive compressed requests in front of an HTTP service.
    #[arg(value_enum, default_value = "forward")]
    pub mode: Mode,
    #[arg(long, value_name = "PATH")]
    pub config: Option<PathBuf>,
    #[arg(long, value_name = "URL")]
    pub upstream: Option<String>,
    #[arg(long)]
    pub host: Option<String>,
    #[arg(long)]
    pub port: Option<u16>,
    #[arg(long)]
    pub coding: Option<CodingArg>,
    #[arg(long,value_parser=level_in_range)]
    pub level: Option<i32>,
    #[arg(long)]
    pub dict: Option<DictArg>,
    #[arg(long)]
    pub min_bytes: Option<usize>,
    #[arg(long)]
    pub max_body_bytes: Option<usize>,
    #[arg(long)]
    pub probe_path: Option<String>,
    #[cfg_attr(feature = "tui", arg(long, group = "operation"))]
    #[cfg_attr(not(feature = "tui"), arg(skip))]
    pub tui: bool,
    /// Attach this terminal to a remote web console, including its URL prefix.
    #[cfg(feature = "tui")]
    #[arg(long, value_name = "URL", requires = "tui", conflicts_with_all = [
        "config", "upstream", "host", "port", "coding", "level", "dict",
        "min_bytes", "max_body_bytes", "probe_path", "retention_days"
    ])]
    pub attach: Option<String>,
    /// PEM file with the client certificate and its unencrypted private key,
    /// for a console behind a proxy that requires mutual TLS;
    /// `PORTWAY_CLIENT_CERT` names it when the flag is absent.
    #[cfg(feature = "tui")]
    #[arg(long, value_name = "PATH", requires = "attach")]
    pub client_cert: Option<PathBuf>,
    #[cfg(feature = "tui")]
    #[arg(long,value_name="LIST",value_delimiter=',',value_parser=column,requires="tui")]
    pub event_columns: Option<Vec<Column>>,
    /// Draw the dashboard in this theme for one run, such as catppuccin-mocha,
    /// leaving the one `T` saved alone.
    #[cfg(feature = "tui")]
    #[arg(long, value_name = "ID", value_parser = theme_id, requires = "tui")]
    pub theme: Option<&'static Theme>,
    /// Serve the dashboard in a browser, and open it in the default one.
    /// Attaches to a forwarder already on the port, like --tui, and combines
    /// with --daemon, which only prints the link.
    #[cfg_attr(
        feature = "web",
        arg(long, conflicts_with_all = ["stop", "reload", "status", "report"])
    )]
    #[cfg_attr(all(feature = "web", feature = "tui"), arg(conflicts_with = "tui"))]
    #[cfg_attr(not(feature = "web"), arg(skip))]
    pub web: bool,
    #[cfg(feature = "web")]
    #[arg(
        long,
        value_name = "HOST",
        default_value = "127.0.0.1",
        requires = "web"
    )]
    pub web_host: String,
    #[cfg(feature = "web")]
    #[arg(long, value_name = "PORT", default_value_t = crate::web::DEFAULT_PORT, requires = "web")]
    pub web_port: u16,
    /// A name the console answers to besides localhost and IP addresses, such
    /// as the machine's host name; repeat or separate with commas.
    #[cfg(feature = "web")]
    #[arg(
        long,
        value_name = "NAME",
        value_delimiter = ',',
        value_parser = crate::web::address::host_name,
        requires = "web"
    )]
    pub web_allow_host: Vec<String>,
    /// Serve the console under this URL prefix instead of the root, for a
    /// reverse proxy that publishes it at a subpath, such as
    /// `--web-base-path /portway`. The proxy forwards the path unchanged: the
    /// console takes the prefix off each request itself, emits its own assets
    /// and API calls under it, and answers 404 outside it.
    #[cfg(feature = "web")]
    #[arg(
        long,
        value_name = "PATH",
        value_parser = crate::web::address::base_path,
        requires = "web"
    )]
    pub web_base_path: Option<String>,
    /// Print the console's link without opening a browser.
    #[cfg(feature = "web")]
    #[arg(long, requires = "web")]
    pub no_open: bool,
    #[arg(long, value_name = "PATH")]
    pub data_dir: Option<PathBuf>,
    #[arg(long, group = "operation")]
    pub daemon: bool,
    #[arg(long, group = "operation")]
    pub stop: bool,
    #[arg(long, group = "operation")]
    pub reload: bool,
    #[arg(long, group = "operation")]
    pub status: bool,
    #[arg(long, group = "operation")]
    pub report: bool,
    #[arg(long,value_name="SPAN",default_value="24h",requires="report",value_parser=parse_span)]
    pub since: Duration,
    #[arg(long, value_name = "NAME", requires = "report")]
    pub model: Option<String>,
    #[arg(long, value_name = "DAYS", default_value_t = 0)]
    pub retention_days: u32,
}
impl Default for Args {
    fn default() -> Self {
        Self::parse_from(["portway"])
    }
}
impl Args {
    pub fn forwarder_config(&self) -> portway_core::ForwarderConfig {
        let mut config = portway_core::ForwarderConfig::default();
        self.apply_compression(&mut config);
        config
    }
    pub fn apply_compression(&self, config: &mut portway_core::ForwarderConfig) {
        if let Some(v) = self.coding {
            config.coding = v;
        }
        if let Some(v) = self.level {
            config.level = v;
        }
        if let Some(v) = self.dict {
            config.dict = v;
        }
        if let Some(v) = self.min_bytes {
            config.min_bytes = v;
        }
        if let Some(v) = self.max_body_bytes {
            config.max_body_bytes = v;
        }
        if let Some(v) = &self.probe_path {
            config.probe_path = Some(v.clone());
        }
        config.telemetry = crate::telemetry::core();
    }
}
#[cfg(feature = "tui")]
fn column(raw: &str) -> Result<Column, String> {
    Column::from_name(raw).ok_or_else(|| {
        format!(
            "unknown column {raw:?}: {}",
            COLUMNS
                .into_iter()
                .map(Column::name)
                .collect::<Vec<_>>()
                .join(", ")
        )
    })
}
#[cfg(feature = "tui")]
fn theme_id(raw: &str) -> Result<&'static Theme, String> {
    theme::find(raw).ok_or_else(|| {
        format!(
            "unknown theme {raw:?}: {}",
            THEMES
                .iter()
                .map(|theme| theme.id)
                .collect::<Vec<_>>()
                .join(", ")
        )
    })
}
pub fn parse_span(raw: &str) -> Result<Duration, String> {
    const BAD: &str = "--since must look like 90s, 30m, 24h or 7d";
    let (count, scale) = match raw.as_bytes().last() {
        Some(b's') => (&raw[..raw.len() - 1], 1),
        Some(b'm') => (&raw[..raw.len() - 1], 60),
        Some(b'h') => (&raw[..raw.len() - 1], 3600),
        Some(b'd') => (&raw[..raw.len() - 1], 86400),
        _ => return Err(BAD.into()),
    };
    let count: u64 = count.parse().map_err(|_| BAD)?;
    count
        .checked_mul(scale)
        .filter(|n| *n > 0)
        .map(Duration::from_secs)
        .ok_or_else(|| BAD.into())
}
fn level_in_range(raw: &str) -> Result<i32, String> {
    raw.parse::<i32>()
        .ok()
        .filter(|v| (1..=19).contains(v))
        .ok_or_else(|| "--level must be 1..19".into())
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn modes_and_operations_are_exclusive() {
        assert!(Args::try_parse_from(["portway", "--stop", "--daemon"]).is_err());
        #[cfg(feature = "tui")]
        assert!(Args::try_parse_from(["portway", "--daemon", "--tui"]).is_err());
        #[cfg(not(feature = "tui"))]
        assert!(Args::try_parse_from(["portway", "--tui"]).is_err());
        assert_eq!(
            Args::parse_from(["portway", "receive", "--upstream", "http://localhost:8000"]).mode,
            Mode::Receive
        );
    }
    #[test]
    fn the_console_is_a_way_to_run_not_a_one_shot_command() {
        #[cfg(feature = "web")]
        {
            let args = Args::parse_from(["portway", "--web", "--daemon", "--web-port", "0"]);
            assert!(args.web && args.daemon);
            assert_eq!((args.web_host.as_str(), args.web_port), ("127.0.0.1", 0));
            assert_eq!(Args::parse_from(["portway", "--web"]).web_port, 8790);
            for other in ["--stop", "--reload", "--status", "--report"] {
                assert!(
                    Args::try_parse_from(["portway", "--web", other]).is_err(),
                    "{other}"
                );
            }
            assert!(Args::try_parse_from(["portway", "--web-port", "1"]).is_err());
            assert!(Args::parse_from(["portway", "--web", "--no-open"]).no_open);
            assert!(!Args::parse_from(["portway", "--web"]).no_open);
            let args = Args::parse_from([
                "portway",
                "--web",
                "--web-allow-host",
                "Sender-Host,box.lan",
                "--web-allow-host",
                "other",
            ]);
            assert_eq!(args.web_allow_host, ["sender-host", "box.lan", "other"]);
            assert!(
                Args::try_parse_from(["portway", "--web", "--web-allow-host", "sender-host:8790"])
                    .is_err()
            );
            assert!(Args::try_parse_from(["portway", "--web-allow-host", "sender-host"]).is_err());
            assert!(Args::try_parse_from(["portway", "--no-open"]).is_err());
            #[cfg(feature = "tui")]
            assert!(Args::try_parse_from(["portway", "--web", "--tui"]).is_err());
        }
        #[cfg(not(feature = "web"))]
        assert!(Args::try_parse_from(["portway", "--web"]).is_err());
    }
    #[cfg(feature = "tui")]
    #[test]
    fn remote_attach_requires_a_viewer_and_rejects_server_options() {
        let url = "https://console.example/portway/";
        assert_eq!(
            Args::try_parse_from(["portway", "--tui", "--attach", url])
                .unwrap()
                .attach
                .as_deref(),
            Some(url)
        );
        assert!(Args::try_parse_from(["portway", "--attach", url]).is_err());
        for (key, value) in [
            ("--host", "127.0.0.1"),
            ("--port", "1"),
            ("--config", "config.toml"),
            ("--upstream", "http://localhost"),
            ("--retention-days", "2"),
        ] {
            assert!(
                Args::try_parse_from(["portway", "--tui", "--attach", url, key, value]).is_err()
            );
        }
        assert!(
            Args::try_parse_from([
                "portway",
                "--tui",
                "--attach",
                url,
                "--data-dir",
                "/tmp/viewer",
                "--event-columns",
                "time,model,decode"
            ])
            .is_ok()
        );
        let cert = "/tmp/client.pem";
        assert_eq!(
            Args::try_parse_from(["portway", "--tui", "--attach", url, "--client-cert", cert])
                .unwrap()
                .client_cert,
            Some(PathBuf::from(cert))
        );
        assert!(Args::try_parse_from(["portway", "--tui", "--client-cert", cert]).is_err());
    }

    #[cfg(feature = "tui")]
    #[test]
    fn a_theme_is_named_by_its_id_and_only_for_a_dashboard() {
        let args = Args::try_parse_from(["portway", "--tui", "--theme", "nord"]).unwrap();
        assert_eq!(args.theme.map(|theme| theme.id), Some("nord"));
        let url = "https://console.example/portway/";
        assert!(
            Args::try_parse_from(["portway", "--tui", "--attach", url, "--theme", "dracula"])
                .is_ok()
        );
        let err = Args::try_parse_from(["portway", "--tui", "--theme", "Nord"])
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("terminal, portway-dark, catppuccin-mocha"),
            "{err}"
        );
        assert!(Args::try_parse_from(["portway", "--theme", "nord"]).is_err());
        assert_eq!(Args::default().theme, None);
    }

    #[test]
    fn report_window_is_bounded_and_positive() {
        assert_eq!(
            Args::parse_from(["portway", "--report", "--since", "7d"]).since,
            Duration::from_secs(604800)
        );
        for bad in [
            "0s",
            "24",
            "h",
            "-1h",
            "1.5h",
            "10x",
            "18446744073709551615d",
        ] {
            assert!(Args::try_parse_from(["portway", "--report", "--since", bad]).is_err());
        }
    }
    #[test]
    fn retention_keeps_everything_by_default() {
        assert_eq!(Args::default().retention_days, 0);
    }
}
