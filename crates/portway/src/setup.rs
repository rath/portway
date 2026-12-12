//! Client onboarding: preview before applying, preserve unrelated settings, and
//! probe only Portway's management endpoints (never a paid inference request).
use clap::{Args, Subcommand, ValueEnum};
use http_body_util::{BodyExt, Limited};
use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use toml_edit::{DocumentMut, Item, Table, TableLike, value};

#[derive(Debug, Clone, Subcommand)]
pub enum Command {
    /// Preview or apply client settings for an existing or new local Portway.
    Setup(SetupArgs),
    /// Check client settings and Portway's listener without changing files.
    Doctor(DoctorArgs),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Client {
    Codex,
    Claude,
    Agy,
    /// Codex and Claude Code.
    Both,
    /// Codex, Claude Code and Antigravity CLI (agy).
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Codex,
    Claude,
    Agy,
}

impl Client {
    fn targets(self) -> &'static [Target] {
        match self {
            Self::Codex => &[Target::Codex],
            Self::Claude => &[Target::Claude],
            Self::Agy => &[Target::Agy],
            Self::Both => &[Target::Codex, Target::Claude],
            Self::All => &[Target::Codex, Target::Claude, Target::Agy],
        }
    }

    fn cli_name(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Agy => "agy",
            Self::Both => "both",
            Self::All => "all",
        }
    }
}

impl Target {
    const ALL: [Self; 3] = [Self::Agy, Self::Claude, Self::Codex];

    fn mount(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "anthropic",
            Self::Agy => "agy",
        }
    }

    fn default_upstream(self) -> &'static str {
        match self {
            Self::Codex => "https://chatgpt.com/backend-api/codex",
            Self::Claude => "https://api.anthropic.com",
            Self::Agy => "https://daily-cloudcode-pa.googleapis.com",
        }
    }

    fn plan_edit(self, url: &str) -> Result<Option<Edit>, String> {
        match self {
            Self::Codex => {
                let path = codex_path()?;
                let old = read(&path)?;
                let new = codex_settings(old.as_deref(), &path, url)?;
                Ok(Some(Edit {
                    path,
                    old,
                    new,
                    description: format!(
                        "Codex profile: {url}/codex, existing ChatGPT login, HTTP Responses"
                    ),
                }))
            }
            Self::Claude => {
                let path = claude_path()?;
                let old = read(&path)?;
                let new = claude_settings(old.as_deref(), &path, url)?;
                Ok(Some(Edit {
                    path,
                    old,
                    new,
                    description: format!(
                        "Claude env.ANTHROPIC_BASE_URL: {url}/anthropic (existing login/key kept)"
                    ),
                }))
            }
            // Antigravity CLI reads CLOUD_CODE_URL from the shell environment rather
            // than a client-owned settings file; Portway does not edit shell rc files.
            Self::Agy => Ok(None),
        }
    }

    fn print_next_steps(self, url: &str) {
        match self {
            Self::Codex => {
                println!(
                    "\nCodex: from your project directory, run codex -p portway. Keep your existing ChatGPT login; use codex login if you have not signed in."
                );
            }
            Self::Claude => {
                println!(
                    "\nClaude Code: start a new claude session. User settings.env applies to every project; project or managed settings may override it."
                );
            }
            Self::Agy => {
                let mount = format!("{url}/agy");
                let quoted = shell_quote(&mount);
                println!(
                    "\nAntigravity CLI (agy): keep your existing Google login and run:\n  env CLOUD_CODE_URL={quoted} agy models\n  env CLOUD_CODE_URL={quoted} agy"
                );
                println!(
                    "For subsequent sessions, add to your shell startup file:\n  export CLOUD_CODE_URL={quoted}  # bash / zsh\n  set -gx CLOUD_CODE_URL {quoted}  # fish"
                );
            }
        }
    }

    fn check_client(self, url: &str) -> Result<Option<String>, String> {
        match self {
            Self::Codex => {
                let path = codex_path()?;
                let doc = document(read(&path)?.as_deref(), &path)?;
                let p = doc.get("model_providers").and_then(|p| p.get("portway"));
                let valid = doc.get("model_provider").and_then(Item::as_str) == Some("portway")
                    && p.and_then(|p| p.get("base_url")).and_then(Item::as_str)
                        == Some(format!("{url}/codex").as_str())
                    && p.and_then(|p| p.get("requires_openai_auth"))
                        .and_then(Item::as_bool)
                        == Some(true)
                    && p.and_then(|p| p.get("wire_api"))
                        .is_none_or(|v| v.as_str() == Some("responses"))
                    && p.and_then(|p| p.get("supports_websockets"))
                        .is_none_or(|v| v.as_bool() == Some(false))
                    && ["env_key", "experimental_bearer_token", "auth"]
                        .iter()
                        .all(|key| p.and_then(|p| p.get(key)).is_none());
                println!(
                    "{} Codex profile: {}",
                    if valid { "OK" } else { "FAIL" },
                    path.display()
                );
                Ok((!valid).then(|| {
                    "Codex profile is missing or differs from the requested ChatGPT connection"
                        .into()
                }))
            }
            Self::Claude => {
                let path = claude_path()?;
                let doc: Value = serde_json::from_str(read(&path)?.as_deref().unwrap_or("{}"))
                    .map_err(|_| format!("{}: invalid JSON", path.display()))?;
                let valid = doc
                    .pointer("/env/ANTHROPIC_BASE_URL")
                    .and_then(Value::as_str)
                    == Some(format!("{url}/anthropic").as_str());
                println!(
                    "{} Claude user settings: {}",
                    if valid { "OK" } else { "FAIL" },
                    path.display()
                );
                Ok((!valid).then(|| {
                    "Claude user settings are missing or point at a different listener".into()
                }))
            }
            Self::Agy => {
                let expected = format!("{url}/agy");
                let actual = std::env::var("CLOUD_CODE_URL").ok();
                let valid = actual.as_deref() == Some(expected.as_str());
                if valid {
                    println!("OK Antigravity env: CLOUD_CODE_URL={expected}");
                } else if actual.as_deref().is_none_or(str::is_empty) {
                    println!("FAIL Antigravity env: CLOUD_CODE_URL is not set");
                } else {
                    println!("FAIL Antigravity env: CLOUD_CODE_URL points elsewhere");
                }
                Ok((!valid)
                    .then(|| format!("CLOUD_CODE_URL is unset or does not match {expected}")))
            }
        }
    }
}

#[derive(Debug, Clone, Args)]
pub struct SetupArgs {
    /// Client whose connection settings to configure; existing logins are kept.
    #[arg(long, value_enum)]
    pub client: Client,
    /// Existing Portway API listener, e.g. http://localhost:8787 (no mount path).
    #[arg(long, required_unless_present = "local", conflicts_with = "local")]
    pub url: Option<String>,
    /// Prepare a local forwarder with direct Anthropic, ChatGPT and Google Cloud Code upstreams.
    #[arg(long)]
    pub local: bool,
    /// Local listener port (default: 8787).
    #[arg(long, requires = "local", value_parser = clap::value_parser!(u16).range(1..))]
    pub port: Option<u16>,
    /// Local Portway data directory; defaults to the normal user data directory.
    #[arg(long, requires = "local")]
    pub data_dir: Option<PathBuf>,
    /// Apply the previewed changes, backing up each existing file first.
    #[arg(long)]
    pub apply: bool,
}

#[derive(Debug, Clone, Args)]
pub struct DoctorArgs {
    #[arg(long, value_enum)]
    pub client: Client,
    /// Expected Portway API listener, without /codex, /anthropic or /agy.
    #[arg(long)]
    pub url: String,
}

pub fn run(command: &Command) -> Result<(), String> {
    match command {
        Command::Setup(args) => setup(args),
        Command::Doctor(args) => doctor(args),
    }
}

fn endpoint(raw: &str) -> Result<String, String> {
    let uri: http::Uri = raw.parse().map_err(|_| "invalid Portway URL")?;
    let upstream = crate::pool::Upstream::new(raw, None)?;
    if uri.path() != "/" && !uri.path().is_empty() {
        return Err("use the Portway API listener URL without a path (not /codex, /anthropic, /agy, /v1, or the web console)".into());
    }
    Ok(upstream.base)
}

fn client_dir(variable: &str, fallback: &str) -> Result<PathBuf, String> {
    if let Some(path) = std::env::var_os(variable).filter(|s| !s.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .map(|home| PathBuf::from(home).join(fallback))
        .ok_or_else(|| format!("set HOME or {variable} to locate client settings"))
}

fn codex_path() -> Result<PathBuf, String> {
    Ok(client_dir("CODEX_HOME", ".codex")?.join("portway.config.toml"))
}
fn claude_path() -> Result<PathBuf, String> {
    Ok(client_dir("CLAUDE_CONFIG_DIR", ".claude")?.join("settings.json"))
}

const MAX_CONFIG: u64 = 1024 * 1024;
fn read(path: &Path) -> Result<Option<String>, String> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return Err(format!(
                "{} is not a regular file; edit it manually",
                path.display()
            ));
        }
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let meta = file
        .metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!(
            "{} is not a regular file; edit it manually",
            path.display()
        ));
    }
    let mut text = String::new();
    file.take(MAX_CONFIG + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if text.len() as u64 > MAX_CONFIG {
        return Err(format!("{} exceeds 1 MiB", path.display()));
    }
    Ok(Some(text))
}
fn document(text: Option<&str>, path: &Path) -> Result<DocumentMut, String> {
    text.unwrap_or("")
        .parse()
        .map_err(|_| format!("{}: invalid TOML; fix it before setup", path.display()))
}
fn table<'a>(parent: &'a mut dyn TableLike, key: &str) -> Result<&'a mut dyn TableLike, String> {
    if !parent.contains_key(key) {
        parent.insert(key, Item::Table(Table::new()));
    }
    parent
        .get_mut(key)
        .and_then(Item::as_table_like_mut)
        .ok_or_else(|| format!("{key} must be a table"))
}
fn codex_settings(old: Option<&str>, path: &Path, url: &str) -> Result<String, String> {
    let mut doc = document(old, path)?;
    doc["model_provider"] = value("portway");
    let providers = table(doc.as_table_mut(), "model_providers")?;
    let provider = table(providers, "portway")?;
    for key in ["env_key", "experimental_bearer_token", "auth"] {
        if provider.contains_key(key) {
            return Err(format!(
                "{}: portway provider already defines {key}; this setup uses ChatGPT login, so resolve that authentication setting first",
                path.display()
            ));
        }
    }
    for (key, val) in [
        ("name", value("portway")),
        ("base_url", value(format!("{url}/codex"))),
        ("requires_openai_auth", value(true)),
        ("wire_api", value("responses")),
        ("supports_websockets", value(false)),
    ] {
        provider.insert(key, val);
    }
    Ok(doc.to_string())
}
fn claude_settings(old: Option<&str>, path: &Path, url: &str) -> Result<String, String> {
    let mut doc: Value = serde_json::from_str(old.unwrap_or("{}"))
        .map_err(|_| format!("{}: invalid JSON; fix it before setup", path.display()))?;
    let root = doc
        .as_object_mut()
        .ok_or("Claude settings must be a JSON object")?;
    let env = root
        .entry("env")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("Claude settings.env must be a JSON object")?;
    let desired = Value::String(format!("{url}/anthropic"));
    if env.get("ANTHROPIC_BASE_URL") == Some(&desired) {
        return Ok(old.unwrap().to_string());
    }
    env.insert("ANTHROPIC_BASE_URL".into(), desired);
    Ok(format!(
        "{}\n",
        serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?
    ))
}

struct Edit {
    path: PathBuf,
    old: Option<String>,
    new: String,
    description: String,
}
impl Edit {
    fn changed(&self) -> bool {
        self.old.as_deref() != Some(self.new.as_str())
    }
}

fn local_config(args: &SetupArgs) -> Result<Edit, String> {
    let dir = crate::store::data_dir(args.data_dir.as_deref())?;
    let path = std::path::absolute(dir.join("portway.toml")).map_err(|e| e.to_string())?;
    let old = read(&path)?;
    let mut new = format!(
        "host = \"127.0.0.1\"\nport = {}\n\n[upstreams]\n",
        args.port.unwrap_or(8787)
    );
    for target in Target::ALL {
        new.push_str(&format!(
            "{} = {:?}\n",
            target.mount(),
            target.default_upstream()
        ));
    }
    if let Some(text) = &old {
        let config: crate::config::Config = toml::from_str(text)
            .map_err(|_| format!("{}: invalid Portway configuration", path.display()))?;
        config.validate(crate::cli::Mode::Forward)?;
        // Router construction checks every mount, model and destination
        // without probing the network. One invalid route prevents startup,
        // even when all the requested client mounts are correct.
        config
            .router(crate::cli::Mode::Forward)
            .map_err(|err| format!("{}: {err}", path.display()))?;
        let required_ok = args.client.targets().iter().all(|target| {
            config.upstreams.get(target.mount()).map(String::as_str)
                == Some(target.default_upstream())
        });
        if config.host != "127.0.0.1"
            || config.port != args.port.unwrap_or(8787)
            || config.upstream.is_some()
            || !required_ok
        {
            return Err(format!(
                "{} already has a different listener or routes; use --url to connect to that instance, or --local --data-dir with a separate directory",
                path.display()
            ));
        }
    }
    Ok(Edit {
        path,
        new: old.clone().unwrap_or(new),
        old,
        description:
            "Local forwarder with direct vendor upstreams (no delta compression without a receiver)"
                .into(),
    })
}

fn setup(args: &SetupArgs) -> Result<(), String> {
    if !args.local && args.url.is_none() {
        return Err("choose --local or --url <Portway API listener>".into());
    }
    if !args.local && (args.port.is_some() || args.data_dir.is_some()) {
        return Err("--port and --data-dir require --local".into());
    }
    let url = endpoint(
        &args
            .url
            .clone()
            .unwrap_or_else(|| format!("http://127.0.0.1:{}", args.port.unwrap_or(8787))),
    )?;
    // Plan every file before writing any of them. Malformed settings in any
    // client must not leave half of an otherwise predictable setup applied.
    let mut edits = Vec::new();
    if args.local {
        edits.push(local_config(args)?);
    }
    for target in args.client.targets() {
        if let Some(edit) = target.plan_edit(&url)? {
            // Reformatting an existing client file can push it past the
            // limit used by both setup and doctor on the next invocation.
            if edit.new.len() as u64 > MAX_CONFIG {
                return Err(format!(
                    "{} would exceed 1 MiB after setup",
                    edit.path.display()
                ));
            }
            edits.push(edit);
        }
    }
    if edits.is_empty() {
        println!(
            "No client files to edit; Antigravity CLI (agy) uses the CLOUD_CODE_URL environment variable."
        );
    } else {
        println!(
            "{}",
            if args.apply {
                "Applying Portway setup"
            } else {
                "Preview only; add --apply to write these changes"
            }
        );
        for edit in &edits {
            println!(
                "{} {}\n  {}",
                if !edit.changed() {
                    "Keep"
                } else if edit.old.is_some() {
                    "Update"
                } else {
                    "Create"
                },
                edit.path.display(),
                edit.description
            );
        }
    }
    if args.apply {
        // Refuse an intervening edit rather than overwriting it.
        for edit in &edits {
            if read(&edit.path)? != edit.old {
                return Err(format!(
                    "{} changed during setup; run again",
                    edit.path.display()
                ));
            }
        }
        for edit in edits.iter().filter(|e| e.changed()) {
            apply(edit)?;
        }
    }
    if args.local {
        let config = &edits[0].path;
        println!(
            "\nStart the local forwarder in another terminal{}:\n  portway --config {} --data-dir {}",
            if args.apply { "" } else { " after applying" },
            shell_quote(&config.to_string_lossy()),
            shell_quote(&config.parent().unwrap().to_string_lossy())
        );
        println!(
            "Add --daemon to keep it running. This command does not start or restart a process."
        );
    }
    for target in args.client.targets() {
        target.print_next_steps(&url);
    }
    println!(
        "\nCheck the listener and client settings:\n  portway doctor --client {} --url {}",
        args.client.cli_name(),
        shell_quote(&url)
    );
    println!(
        "Send a short CLI message and confirm it appears in Portway; doctor does not verify vendor login or inference."
    );
    Ok(())
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
fn unique_sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(
        ".{suffix}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    PathBuf::from(name)
}
fn private_file(path: &Path, text: &str) -> Result<(), String> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if let Err(e) = file
        .write_all(text.as_bytes())
        .and_then(|_| file.sync_all())
    {
        let _ = fs::remove_file(path);
        return Err(format!("{}: {e}", path.display()));
    }
    Ok(())
}
fn apply(edit: &Edit) -> Result<(), String> {
    let parent = edit.path.parent().ok_or("config path has no parent")?;
    crate::store::ensure_dir(parent)?;
    if read(&edit.path)? != edit.old {
        return Err(format!(
            "{} changed during setup; run again",
            edit.path.display()
        ));
    }
    if let Some(old) = &edit.old {
        let backup = unique_sibling(&edit.path, "bak");
        private_file(&backup, old)?;
        println!("Backup: {}", backup.display());
    }
    let temp = unique_sibling(&edit.path, "tmp");
    let result = private_file(&temp, &edit.new).and_then(|()| {
        fs::rename(&temp, &edit.path).map_err(|e| format!("{}: {e}", edit.path.display()))?;
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    });
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn configured(client: Client, url: &str) -> Result<Vec<String>, String> {
    let mut failures = Vec::new();
    for target in client.targets() {
        if let Some(failure) = target.check_client(url)? {
            failures.push(failure);
        }
    }
    Ok(failures)
}
fn doctor(args: &DoctorArgs) -> Result<(), String> {
    let url = endpoint(&args.url)?;
    let mut failures = configured(args.client, &url)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    runtime.block_on(async {
        match get_json(&url, "/__portway/health").await {
            Ok(v)
                if v["status"] == "ok"
                    && matches!(v["mode"].as_str(), Some("forward" | "router")) =>
            {
                println!("OK Portway forwarder: {url}")
            }
            Ok(_) => failures.push("health response is not a Portway forwarder".into()),
            Err(e) => failures.push(format!("listener health: {e}")),
        }
        match get_json(&url, "/__portway/stats").await {
            Ok(v) if v.get("receiver").is_some() => {
                failures.push("stats response is from a Portway receiver, not a forwarder".into());
            }
            Ok(v) => {
                for target in args.client.targets() {
                    let name = target.mount();
                    if v["upstreams"].get(name).is_some() {
                        println!("OK upstream listed: {name}");
                    } else {
                        failures.push(format!(
                            "no {name} upstream in stats; check the server's [upstreams] mounts"
                        ));
                    }
                }
            }
            Err(e) => failures.push(format!("upstream stats: {e}")),
        }
    });
    println!(
        "Client settings checked at user scope. Project/managed settings and CLI overrides may change the effective connection."
    );
    println!(
        "No credentials or inference requests were sent. Verify login with a real CLI turn and check Portway's log; listed upstreams alone do not prove mount routing or compression."
    );
    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "{}\nRun portway setup --help to configure clients, or check the listener's address and routes.",
            failures.join("\n")
        ))
    }
}
async fn get_json(url: &str, path: &str) -> Result<Value, String> {
    let request = async {
        let upstream = Arc::new(crate::pool::Upstream::new(url, None)?);
        let clock = Arc::new(crate::clock::PhaseClock::new());
        let request = http::Request::builder()
            .uri(path)
            .header("Host", &upstream.authority)
            .header("Connection", "close")
            .body(crate::body::TimedBody::empty(Arc::clone(&clock)))
            .map_err(|e| e.to_string())?;
        let (response, _lease) = upstream
            .send(request, clock)
            .await
            .map_err(|e| e.to_string())?;
        if response.status() != http::StatusCode::OK {
            return Err(format!("{path}: HTTP {}", response.status()));
        }
        let body = Limited::new(response.into_body(), 256 * 1024)
            .collect()
            .await
            .map_err(|e| e.to_string())?;
        serde_json::from_slice(&body.to_bytes()).map_err(|_| format!("{path}: expected JSON"))
    };
    tokio::time::timeout(Duration::from_secs(5), request)
        .await
        .map_err(|_| format!("{path}: timed out after 5 seconds"))?
}
