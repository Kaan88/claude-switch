//! Standalone Magic Context plugin RPC adapter (survey §7).
//!
//! Discovers the local Magic Context server plugin's RPC port file for a session's directory,
//! verifies `/health` against `pid` and `instance_id`, falls back to `/rpc/session-owner` if the
//! directory hash misses, and fetches `/rpc/sidebar-snapshot` and `/rpc/status-detail`.
//!
//! Security and resilience guarantees:
//! - Loopback only (`127.0.0.1` via [`LoopbackConnector`], no proxies, no redirects).
//! - Bearer tokens are only sent over the socket that answered the unauthenticated health probe.
//! - Bearer token is never logged, formatted in `Debug`, or echoed in error messages.
//! - Version-sensitive: tolerates unknown fields, drops mistyped optional fields, and returns an
//!   explicit [`UnavailableReason`] instead of fabricating zeros when a response is malformed,
//!   disabled, paused, or errored.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use claude_switch_core::running::pid_alive;
use ring::digest::{SHA256, digest};
use serde_json::{Value, json};
use ureq::Agent;
use ureq::unversioned::resolver::DefaultResolver;

use crate::opencode_chat::link::http::{CancelHandle, LoopbackConnector, SendState, sanitize_bounded};

const USER_AGENT: &str = concat!("claude-switch/", env!("CARGO_PKG_VERSION"));
const HEALTH_CONNECT_TIMEOUT: Duration = Duration::from_millis(250);
const HEALTH_REQUEST_TIMEOUT: Duration = Duration::from_millis(500);
const RPC_CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
const RPC_REQUEST_TIMEOUT: Duration = Duration::from_millis(1200);
const CANCEL_POLL: Duration = Duration::from_millis(50);
const MAX_PORT_FILE_BYTES: u64 = 16 * 1024;
const MAX_RESPONSE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_ERROR_BYTES: u64 = 16 * 1024;
const MAX_SCAN_DIRS: usize = 64;
const MAX_PORT_FILES_PER_DIR: usize = 32;
const MAX_CACHED_ENDPOINTS: usize = 64;

/// Configures where Magic Context discovery reads port files.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[allow(dead_code)]
pub enum Storage {
    /// Standard resolution: `MAGIC_CONTEXT_STORAGE_DIR`, then `$XDG_DATA_HOME/cortexkit/magic-context`,
    /// then `~/.local/share/cortexkit/magic-context`.
    #[default]
    System,
    /// Explicit storage root (used in tests so nothing touches the user's real plugin data).
    Dir(PathBuf),
    /// Discovery disabled (used in isolated live tests so nothing touches a running user instance).
    Disabled,
}

impl Storage {
    pub fn resolve(&self) -> Option<PathBuf> {
        match self {
            Storage::Disabled => None,
            Storage::Dir(path) => Some(path.clone()),
            Storage::System => default_storage_dir(),
        }
    }
}

/// Resolves the standard Magic Context storage directory from environment variables.
pub fn default_storage_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("MAGIC_CONTEXT_STORAGE_DIR").filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(xdg).join("cortexkit").join("magic-context"));
    }
    let home = std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|s| !s.is_empty()))?;
    Some(PathBuf::from(home).join(".local").join("share").join("cortexkit").join("magic-context"))
}

/// Bearer token read from a Magic Context port file. Never prints its contents.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretToken(String);

impl SecretToken {
    pub fn new(raw: String) -> Self {
        Self(raw)
    }

    fn as_str(&self) -> &str {
        &self.0
    }

    fn appears_in(&self, text: &str) -> bool {
        !self.0.is_empty() && text.contains(&self.0)
    }
}

impl fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortRecord {
    pub port: u16,
    pub pid: u64,
    pub started_at: u64,
    pub token: Option<SecretToken>,
    pub instance_id: Option<String>,
}

/// A verified live Magic Context loopback endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub port: u16,
    pub pid: u64,
    pub token: Option<SecretToken>,
    pub instance_id: Option<String>,
}

/// Caches Magic Context endpoint records per `(canonical_dir, session_scope)` so repeated
/// refreshes skip port-file scans. Every RPC still verifies the record against `/health`.
///
/// Direct directory-hash endpoints are stored under `session_scope = ""` (reused across all
/// sessions in the same folder); `/rpc/session-owner` fallback endpoints are scoped to the
/// owning `session_id`.
#[derive(Clone, Debug, Default)]
pub struct EndpointCache {
    entries: HashMap<(String, String), Endpoint>,
}

impl EndpointCache {
    pub fn lookup(&mut self, dir_key: &str, session_id: &str) -> Option<Endpoint> {
        let session_key = (dir_key.to_owned(), session_id.to_owned());
        if let Some(ep) = self.entries.get(&session_key).cloned() {
            if is_pid_alive(ep.pid) {
                return Some(ep);
            }
            self.entries.remove(&session_key);
        }
        let dir_scope_key = (dir_key.to_owned(), String::new());
        if let Some(ep) = self.entries.get(&dir_scope_key).cloned() {
            if is_pid_alive(ep.pid) {
                return Some(ep);
            }
            self.entries.remove(&dir_scope_key);
        }
        None
    }

    pub fn insert(&mut self, dir_key: String, session_scope: String, endpoint: Endpoint) {
        if self.entries.len() >= MAX_CACHED_ENDPOINTS {
            self.entries.clear();
        }
        self.entries.insert((dir_key, session_scope), endpoint);
    }

    pub fn evict(&mut self, dir_key: &str, session_id: &str) {
        self.entries.remove(&(dir_key.to_owned(), session_id.to_owned()));
        self.entries.remove(&(dir_key.to_owned(), String::new()));
    }
}

fn is_pid_alive(pid: u64) -> bool {
    u32::try_from(pid).ok().is_some_and(pid_alive)
}

// ---- canonical directory hashing (matches src/shared/project-directory-key.ts & rpc-utils.ts) ----

/// Spelling-only normalization matching Magic Context's `projectDirectoryKey`.
pub fn project_directory_key(directory: &str) -> String {
    let mut slashed = directory.replace('\\', "/");
    if slashed.len() >= 8 && slashed[..8].eq_ignore_ascii_case("//?/unc/") {
        slashed = format!("//{}", &slashed[8..]);
    } else if let Some(rest) = slashed.strip_prefix("//?/") {
        slashed = rest.to_owned();
    }
    let is_win_drive = slashed.as_bytes().get(1) == Some(&b':')
        && slashed.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && slashed.as_bytes().get(2).is_none_or(|&b| b == b'/');
    let is_unc = slashed.starts_with("//");
    if is_win_drive || is_unc {
        let normalized = normalize_slash_path(&slashed, is_unc);
        normalized.trim_end_matches('/').to_ascii_lowercase()
    } else {
        let normalized = normalize_slash_path(&slashed, false);
        if normalized.len() > 1 { normalized.trim_end_matches('/').to_owned() } else { normalized }
    }
}

fn normalize_slash_path(path: &str, unc: bool) -> String {
    let prefix = if unc {
        "//"
    } else if path.starts_with('/') {
        "/"
    } else {
        ""
    };
    let rest = &path[prefix.len()..];
    let mut parts: Vec<&str> = Vec::new();
    let has_drive =
        !unc && rest.as_bytes().get(1) == Some(&b':') && rest.as_bytes().first().is_some_and(u8::is_ascii_alphabetic);
    for seg in rest.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            if let Some(last) = parts.last() {
                let is_root_drive = has_drive && parts.len() == 1 && last.len() == 2 && last.ends_with(':');
                if !is_root_drive && *last != ".." {
                    parts.pop();
                    continue;
                }
            }
            if prefix.is_empty() && !has_drive {
                parts.push("..");
            }
        } else {
            parts.push(seg);
        }
    }
    format!("{prefix}{}", parts.join("/"))
}

/// Resolves the filesystem path via `canonicalize` when possible, then normalizes with
/// [`project_directory_key`]. Matches Magic Context's `canonicalProjectDirectory`.
pub fn canonical_project_directory(directory: &Path) -> String {
    let resolved = std::fs::canonicalize(directory).unwrap_or_else(|_| directory.to_path_buf());
    project_directory_key(&resolved.to_string_lossy())
}

/// First 16 lowercase hex chars of SHA-256 of `canonical_project_directory(directory)`.
pub fn project_hash(directory: &Path) -> String {
    sha256_prefix_16(&canonical_project_directory(directory))
}

/// Pre-0.44.4 hash: first 16 lowercase hex chars of SHA-256 of the raw path minus trailing `/`.
pub fn legacy_project_hash(directory: &Path) -> String {
    let raw = directory.to_string_lossy();
    let trimmed = raw.trim_end_matches('/');
    sha256_prefix_16(trimmed)
}

fn sha256_prefix_16(input: &str) -> String {
    let sum = digest(&SHA256, input.as_bytes());
    let mut out = String::with_capacity(16);
    for &b in &sum.as_ref()[..8] {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Returns the deduplicated `<storage>/rpc/<hash>` lookup directories (canonical first, then legacy).
pub fn rpc_port_dirs_for_lookup(storage_dir: &Path, directory: &Path) -> Vec<PathBuf> {
    let rpc = storage_dir.join("rpc");
    let canonical = rpc.join(project_hash(directory));
    let legacy = rpc.join(legacy_project_hash(directory));
    if canonical == legacy { vec![canonical] } else { vec![canonical, legacy] }
}

// ---- port file parsing & discovery ----------------------------------------------------------

/// Parses a `port-*.json` file into a [`PortRecord`]. Tolerates unknown fields.
pub fn parse_port_file(raw: &str) -> Option<PortRecord> {
    let val: Value = serde_json::from_str(raw).ok()?;
    let obj = val.as_object()?;
    let port_u64 = obj.get("port")?.as_u64()?;
    let port = u16::try_from(port_u64).ok().filter(|&p| p > 0)?;
    let pid = obj.get("pid")?.as_u64().filter(|&p| p > 0)?;
    let started_at = obj.get("started_at").and_then(Value::as_u64).unwrap_or(0);
    let token = obj
        .get("token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .map(|s| SecretToken::new(s.to_owned()));
    let instance_id =
        obj.get("instance_id").and_then(Value::as_str).filter(|s| !s.is_empty() && s.len() <= 256).map(str::to_owned);
    Some(PortRecord { port, pid, started_at, token, instance_id })
}

fn read_port_records_in_dir(dir: &Path) -> Vec<PortRecord> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut records = Vec::new();
    for entry in entries.flatten().take(MAX_PORT_FILES_PER_DIR * 2) {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let is_port_json = name.starts_with("port-") && name.ends_with(".json");
        let is_legacy_port = name == "port";
        if !is_port_json && !is_legacy_port {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() || meta.len() > MAX_PORT_FILE_BYTES {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(entry.path()) else { continue };
        if let Some(rec) = parse_port_file(&raw) {
            records.push(rec);
            if records.len() >= MAX_PORT_FILES_PER_DIR {
                break;
            }
        }
    }
    records.sort_by_key(|a| std::cmp::Reverse(a.started_at));
    records
}

// ---- validated data models (all Eq for Status diffing) --------------------------------------

/// Why Magic Context data is unavailable even though the plugin was reached (or answered).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnavailableReason {
    /// Plugin answered `{disabled: true}` (home directory or identity paused).
    NotTracked { paused: bool },
    /// Server could not be reached or answered with an error envelope / HTTP failure.
    RpcError(String),
    /// Payload lacked required fields or carried them with the wrong type.
    Malformed { fields: Vec<String> },
}

impl UnavailableReason {
    pub fn summary(&self) -> String {
        match self {
            UnavailableReason::NotTracked { paused: true } => "Paused (no project identity)".to_owned(),
            UnavailableReason::NotTracked { paused: false } => "Not tracked for this directory".to_owned(),
            UnavailableReason::RpcError(msg) if msg.is_empty() => "Magic Context RPC unavailable".to_owned(),
            UnavailableReason::RpcError(msg) => msg.clone(),
            UnavailableReason::Malformed { fields } => {
                if fields.is_empty() {
                    "Incompatible Magic Context response".to_owned()
                } else {
                    format!(
                        "Incompatible response (missing/invalid: {})",
                        fields.iter().take(4).cloned().collect::<Vec<_>>().join(", ")
                    )
                }
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TailHygiene {
    pub u_tokens: u64,
    pub t_tokens: u64,
    /// Severity in basis points (`0..=10_000`, representing `0.00%..=100.00%`).
    pub severity_bps: u32,
    pub evaluable: bool,
    pub reclaimable_tool_outputs: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecompProgress {
    pub kind: String,
    pub phase: String,
    pub processed_messages: u64,
    pub total_messages: u64,
    pub pass_count: u64,
    pub compartments_created: u64,
    pub message: Option<String>,
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DreamerProgress {
    pub task: String,
    pub processed: u64,
    pub total: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DreamerBacklogEntry {
    pub task: String,
    pub pending: u64,
    pub total: u64,
}

/// Validated sidebar snapshot from `POST /rpc/sidebar-snapshot`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SidebarSnapshot {
    /// Usage percentage in tenths of a percent (e.g. `425` = `42.5%`).
    pub usage_pct_tenths: u32,
    /// Optional native-compaction raw wire percentage in tenths.
    pub native_usage_pct_tenths: Option<u32>,
    pub input_tokens: u64,
    pub context_limit: u64,
    /// Execute threshold in tenths of a percent (e.g. `650` = `65.0%`).
    pub execute_threshold_tenths: u32,
    pub execute_threshold_clamped: bool,
    /// `Some(false)` means native compaction owns the window.
    pub compaction_enabled: Option<bool>,
    pub system_prompt_tokens: u64,
    pub docs_tokens: u64,
    pub compartment_tokens: u64,
    pub fact_tokens: u64,
    pub memory_tokens: u64,
    pub profile_tokens: u64,
    pub conversation_tokens: u64,
    pub tool_call_tokens: u64,
    pub tool_definition_tokens: u64,
    pub compartment_count: u64,
    pub archived_compartment_count: u64,
    pub memory_count: u64,
    pub memory_block_count: u64,
    pub pending_ops_count: u64,
    pub historian_running: bool,
    pub compartment_in_progress: bool,
    pub session_note_count: u64,
    pub ready_smart_note_count: u64,
    pub total_input_tokens: Option<u64>,
    pub tail_hygiene: Option<TailHygiene>,
    pub recomp_progress: Option<RecompProgress>,
    pub dreamer_progress: Option<DreamerProgress>,
    pub dreamer_backlog: Vec<DreamerBacklogEntry>,
    pub last_dreamer_run_at: Option<i64>,
    pub last_transform_error: Option<String>,
    pub project_binding_warning: Option<String>,
    pub fork_history_gap: bool,
    pub host_limitations: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowGeometry {
    pub usable_soft: u64,
    pub usable_hard: u64,
    pub geometry: String,
    pub window: u64,
    pub reserve: u64,
    pub reserve_source: String,
    pub window_source: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompactionMarker {
    pub code: Option<String>,
    pub attempts: u64,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingOp {
    pub tag_id: i64,
    pub operation: String,
}

/// Validated status detail from `POST /rpc/status-detail`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatusDetail {
    pub plugin_version: Option<String>,
    pub sidebar: SidebarSnapshot,
    pub active_tags: u64,
    pub dropped_tags: u64,
    pub total_tags: u64,
    pub tag_counts_authoritative: bool,
    pub active_bytes: u64,
    pub last_nudge_tokens: u64,
    pub protected_tag_count: u64,
    pub is_subagent: bool,
    pub pending_ops: Vec<PendingOp>,
    pub window_geometry: Option<WindowGeometry>,
    pub cache_ttl: String,
    pub cache_ttl_source: Option<String>,
    pub cache_ttl_model_key: Option<String>,
    /// `-1` = never expires; `>= 0` = ms.
    pub cache_ttl_ms: Option<i64>,
    /// `-1` = never expires; `0` = expired; `> 0` = live countdown ms.
    pub cache_remaining_ms: i64,
    pub cache_expired: bool,
    pub cache_never_expires: bool,
    pub last_response_time: i64,
    pub history_block_tokens: u64,
    pub compression_budget: Option<u64>,
    pub compression_usage: Option<String>,
    pub execute_threshold_mode: Option<String>,
    pub execute_threshold_tokens: Option<u64>,
    pub compaction_marker: Option<CompactionMarker>,
    pub active_profile: Option<String>,
    pub config_generation: Option<u64>,
    pub config_adopted_at: Option<i64>,
    pub config_reload_failure: Option<String>,
    pub dreamer_unsupported_tasks: Vec<String>,
    pub dreamer_skipped: Vec<String>,
    pub dreamer_failures: Vec<(String, String)>,
    pub dreamer_tick_failure: Option<(String, i64)>,
    pub hidden_model_skips: Vec<String>,
    pub hidden_variant_warnings: Vec<String>,
    pub checkpoint_instructions: Option<(u64, u64)>,
    pub embedding: Option<(String, u64, u64)>,
    pub memory_histogram_total: Option<u64>,
    pub memory_histogram_unclassified: Option<u64>,
    pub warnings: Vec<String>,
    pub ignored_fields: Vec<String>,
}

/// Result of querying `/rpc/sidebar-snapshot` (distinguishes absent plugin vs unavailable vs ready).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidebarOutcome {
    /// No live Magic Context plugin found for this directory/session -> hide section.
    NotPresent,
    /// Plugin is present, but snapshot could not be read or validated -> show "unavailable".
    Unavailable(UnavailableReason),
    /// Validated snapshot ready to render.
    Ready(Box<SidebarSnapshot>),
}

/// Result of querying `/rpc/status-detail` for the popup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DetailOutcome {
    NotPresent,
    Unavailable { reason: UnavailableReason, server_version: Option<String> },
    Ready(Box<StatusDetail>),
}

// ---- loopback HTTP transport & discovery ----------------------------------------------------

fn build_agent(connect_timeout: Duration, request_timeout: Duration, cancel: &CancelHandle) -> Agent {
    let config = Agent::config_builder()
        .https_only(false)
        .proxy(None)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .user_agent(USER_AGENT)
        .accept("application/json")
        .timeout_connect(Some(connect_timeout))
        .timeout_global(Some(request_timeout))
        .max_idle_connections(1)
        .max_idle_connections_per_host(1)
        .build();
    let connector = LoopbackConnector::new(
        connect_timeout,
        Some(request_timeout),
        CANCEL_POLL,
        SendState::default(),
        cancel.clone(),
    )
    .single_connection();
    Agent::with_parts(config, connector, DefaultResolver::default())
}

fn check_health(agent: &Agent, endpoint: &Endpoint, cancel: &CancelHandle) -> bool {
    if cancel.is_cancelled()
        || !is_pid_alive(endpoint.pid)
        || (endpoint.token.is_some() && endpoint.instance_id.is_none())
    {
        return false;
    }
    let url = format!("http://127.0.0.1:{}/health", endpoint.port);
    let Ok(mut resp) = agent
        .get(&url)
        .header("Connection", "keep-alive")
        .config()
        .timeout_global(Some(HEALTH_REQUEST_TIMEOUT))
        .build()
        .call()
    else {
        return false;
    };
    if resp.status().as_u16() != 200 {
        return false;
    }
    let Ok(bytes) = resp.body_mut().with_config().limit(MAX_PORT_FILE_BYTES).read_to_vec() else {
        return false;
    };
    let Ok(val) = serde_json::from_slice::<Value>(&bytes) else { return false };
    let Some(pid) = val.get("pid").and_then(Value::as_u64) else { return false };
    if pid != endpoint.pid {
        return false;
    }
    endpoint
        .instance_id
        .as_deref()
        .is_none_or(|expected| val.get("instance_id").and_then(Value::as_str) == Some(expected))
}

fn rpc_post(
    endpoint: &Endpoint,
    method: &str,
    params: &Value,
    connect_timeout: Duration,
    request_timeout: Duration,
    cancel: &CancelHandle,
) -> Result<Value, UnavailableReason> {
    if cancel.is_cancelled() {
        return Err(UnavailableReason::RpcError("Cancelled".to_owned()));
    }
    let agent = build_agent(connect_timeout, request_timeout, cancel);
    let url = format!("http://127.0.0.1:{}/rpc/{method}", endpoint.port);
    let body_bytes =
        serde_json::to_vec(params).map_err(|_| UnavailableReason::RpcError("Failed to encode RPC request".into()))?;
    // Reading the entire health body returns its socket to this agent's private pool.
    // The connector refuses to dial again if the socket was closed or cannot be reused.
    if !check_health(&agent, endpoint, cancel) || cancel.is_cancelled() {
        return Err(UnavailableReason::RpcError("Could not verify the Magic Context endpoint".to_owned()));
    }
    let mut req = agent.post(&url).header("Content-Type", "application/json").header("Connection", "close");
    if let Some(tok) = &endpoint.token {
        req = req.header("Authorization", &format!("Bearer {}", tok.as_str()));
    }
    let mut resp = req
        .send(&body_bytes[..])
        .map_err(|_| UnavailableReason::RpcError("Could not reach Magic Context RPC server".to_owned()))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        let err_bytes = resp.body_mut().with_config().limit(MAX_ERROR_BYTES).read_to_vec().unwrap_or_default();
        let clean = scrub_error_body(&err_bytes, endpoint.token.as_ref());
        let msg = if clean.is_empty() {
            format!("RPC {method} failed (HTTP {status})")
        } else {
            format!("RPC {method} failed (HTTP {status}): {clean}")
        };
        return Err(UnavailableReason::RpcError(msg));
    }
    let bytes =
        resp.body_mut().with_config().limit(MAX_RESPONSE_BYTES).read_to_vec().map_err(|_| {
            UnavailableReason::RpcError("Magic Context RPC response exceeded limit or closed".to_owned())
        })?;
    serde_json::from_slice::<Value>(&bytes)
        .map_err(|_| UnavailableReason::Malformed { fields: vec!["(invalid JSON)".to_owned()] })
}

fn scrub_error_body(bytes: &[u8], token: Option<&SecretToken>) -> String {
    let Ok(raw) = std::str::from_utf8(bytes) else { return String::new() };
    if token.is_some_and(|t| t.appears_in(raw)) {
        return String::new();
    }
    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(raw)
        && let Some(msg) = obj.get("error").or_else(|| obj.get("message")).and_then(Value::as_str)
    {
        if token.is_some_and(|t| t.appears_in(msg)) {
            return String::new();
        }
        return sanitize_bounded(msg, 200);
    }
    sanitize_bounded(raw, 200)
}

/// Discovers a verified live Magic Context RPC server for `directory` (falling back to
/// `POST /rpc/session-owner` across sibling dirs when `session_id` is provided).
/// Skips any port file whose `pid` is no longer alive before making any network call.
fn discover_endpoint_with_scope(
    storage: &Storage,
    directory: &Path,
    session_id: Option<&str>,
    cancel: &CancelHandle,
) -> Option<(Endpoint, String)> {
    let storage_dir = storage.resolve()?;
    let lookup_dirs = rpc_port_dirs_for_lookup(&storage_dir, directory);

    // 1. Direct directory-hash lookup (canonical + legacy).
    let mut visited = HashSet::new();
    for dir in &lookup_dirs {
        visited.insert(dir.clone());
        for rec in read_port_records_in_dir(dir) {
            if cancel.is_cancelled() {
                return None;
            }
            let candidate = Endpoint { port: rec.port, pid: rec.pid, token: rec.token, instance_id: rec.instance_id };
            let agent = build_agent(HEALTH_CONNECT_TIMEOUT, HEALTH_REQUEST_TIMEOUT, cancel);
            if check_health(&agent, &candidate, cancel) {
                return Some((candidate, String::new()));
            }
        }
    }

    // 2. Session-owner fallback when directory lookup misses.
    let sid = session_id.filter(|s| !s.is_empty())?;
    let rpc_root = storage_dir.join("rpc");
    let entries = std::fs::read_dir(&rpc_root).ok()?;
    for entry in entries.flatten().take(MAX_SCAN_DIRS) {
        if cancel.is_cancelled() {
            return None;
        }
        let dir = entry.path();
        if !dir.is_dir() || visited.contains(&dir) {
            continue;
        }
        for rec in read_port_records_in_dir(&dir) {
            if cancel.is_cancelled() {
                return None;
            }
            let candidate = Endpoint { port: rec.port, pid: rec.pid, token: rec.token, instance_id: rec.instance_id };
            if let Ok(reply) = rpc_post(
                &candidate,
                "session-owner",
                &json!({ "sessionId": sid }),
                HEALTH_CONNECT_TIMEOUT,
                HEALTH_REQUEST_TIMEOUT,
                cancel,
            ) && reply.get("owner").and_then(Value::as_bool) == Some(true)
            {
                return Some((candidate, sid.to_owned()));
            }
        }
    }
    None
}

enum CachedRpcResult {
    NotPresent,
    Ok(Value),
    Err(UnavailableReason),
}

fn rpc_post_cached(
    storage: &Storage,
    cache: &mut EndpointCache,
    directory: &Path,
    session_id: &str,
    method: &str,
    params: &Value,
    cancel: &CancelHandle,
) -> CachedRpcResult {
    if session_id.is_empty() || matches!(storage, Storage::Disabled) {
        return CachedRpcResult::NotPresent;
    }
    let dir_key = canonical_project_directory(directory);

    // Reuse the cached record without disk reads, with a fresh identity check before RPC.
    if let Some(ep) = cache.lookup(&dir_key, session_id) {
        if let Ok(raw) = rpc_post(&ep, method, params, RPC_CONNECT_TIMEOUT, RPC_REQUEST_TIMEOUT, cancel) {
            return CachedRpcResult::Ok(raw);
        }
        // Any transport/HTTP/decode failure invalidates the cached endpoint so we re-verify.
        cache.evict(&dir_key, session_id);
        if cancel.is_cancelled() {
            return CachedRpcResult::Err(UnavailableReason::RpcError("Cancelled".to_owned()));
        }
    }

    let Some((ep, scope)) = discover_endpoint_with_scope(storage, directory, Some(session_id), cancel) else {
        return CachedRpcResult::NotPresent;
    };
    match rpc_post(&ep, method, params, RPC_CONNECT_TIMEOUT, RPC_REQUEST_TIMEOUT, cancel) {
        Ok(raw) => {
            cache.insert(dir_key, scope, ep);
            CachedRpcResult::Ok(raw)
        }
        Err(reason) => CachedRpcResult::Err(reason),
    }
}

/// Discovers Magic Context (reusing a cached verified endpoint when available) and fetches a
/// validated sidebar snapshot.
pub fn fetch_sidebar_cached(
    storage: &Storage,
    cache: &mut EndpointCache,
    directory: &Path,
    session_id: &str,
    cancel: &CancelHandle,
) -> SidebarOutcome {
    let dir_str = directory.to_string_lossy();
    let params = json!({ "sessionId": session_id, "directory": dir_str });
    match rpc_post_cached(storage, cache, directory, session_id, "sidebar-snapshot", &params, cancel) {
        CachedRpcResult::NotPresent => SidebarOutcome::NotPresent,
        CachedRpcResult::Ok(raw) => match validate_sidebar_snapshot(&raw) {
            Ok(snap) => SidebarOutcome::Ready(Box::new(snap)),
            Err(reason) => SidebarOutcome::Unavailable(reason),
        },
        CachedRpcResult::Err(reason) => SidebarOutcome::Unavailable(reason),
    }
}

/// Discovers Magic Context and fetches a validated sidebar snapshot without retaining cache state.
#[cfg(test)]
pub fn fetch_sidebar(storage: &Storage, directory: &Path, session_id: &str, cancel: &CancelHandle) -> SidebarOutcome {
    fetch_sidebar_cached(storage, &mut EndpointCache::default(), directory, session_id, cancel)
}

/// Discovers Magic Context (reusing a cached verified endpoint when available) and fetches a
/// validated status detail payload for the popup.
pub fn fetch_status_detail_cached(
    storage: &Storage,
    cache: &mut EndpointCache,
    directory: &Path,
    session_id: &str,
    model_key: Option<&str>,
    cancel: &CancelHandle,
) -> DetailOutcome {
    let dir_str = directory.to_string_lossy();
    let mut params = serde_json::Map::new();
    params.insert("sessionId".into(), Value::String(session_id.to_owned()));
    params.insert("directory".into(), Value::String(dir_str.into_owned()));
    if let Some(mk) = model_key.filter(|s| !s.is_empty()) {
        params.insert("modelKey".into(), Value::String(mk.to_owned()));
    }
    match rpc_post_cached(storage, cache, directory, session_id, "status-detail", &Value::Object(params), cancel) {
        CachedRpcResult::NotPresent => DetailOutcome::NotPresent,
        CachedRpcResult::Ok(raw) => validate_status_detail(&raw),
        CachedRpcResult::Err(reason) => DetailOutcome::Unavailable { reason, server_version: None },
    }
}

/// Discovers Magic Context and fetches a validated status detail payload without retaining cache state.
#[cfg(test)]
pub fn fetch_status_detail(
    storage: &Storage,
    directory: &Path,
    session_id: &str,
    model_key: Option<&str>,
    cancel: &CancelHandle,
) -> DetailOutcome {
    fetch_status_detail_cached(storage, &mut EndpointCache::default(), directory, session_id, model_key, cancel)
}

// ---- response validation (mirrors src/shared/status-view-check.ts) --------------------------

fn finite_f64(val: Option<&Value>) -> Option<f64> {
    let n = val?.as_f64()?;
    n.is_finite().then_some(n)
}

fn non_neg_u64(val: Option<&Value>) -> Option<u64> {
    let n = finite_f64(val)?;
    if n < 0.0 {
        return None;
    }
    Some(n.round().min(u64::MAX as f64) as u64)
}

fn pct_tenths(val: Option<&Value>) -> Option<u32> {
    let n = finite_f64(val)?;
    if n < 0.0 {
        return None;
    }
    Some((n * 10.0).round().min(u32::MAX as f64) as u32)
}

fn bounded_opt_str(obj: &serde_json::Map<String, Value>, key: &str, max_chars: usize) -> Option<String> {
    obj.get(key).and_then(Value::as_str).map(|s| sanitize_bounded(s, max_chars)).filter(|s| !s.is_empty())
}

fn parse_tail_hygiene(val: Option<&Value>) -> Option<TailHygiene> {
    let obj = val?.as_object()?;
    let u_tokens = non_neg_u64(obj.get("u"))?;
    let t_tokens = non_neg_u64(obj.get("t"))?;
    let sev = finite_f64(obj.get("severity"))?;
    let evaluable = obj.get("evaluable")?.as_bool()?;
    let severity_bps = (sev.clamp(0.0, 1.0) * 10_000.0).round() as u32;
    let reclaimable_tool_outputs = non_neg_u64(obj.get("reclaimableToolOutputCount"));
    Some(TailHygiene { u_tokens, t_tokens, severity_bps, evaluable, reclaimable_tool_outputs })
}

fn parse_recomp_progress(val: Option<&Value>) -> Option<RecompProgress> {
    let obj = val?.as_object()?;
    let phase = obj.get("phase")?.as_str()?;
    let kind = obj.get("kind").and_then(Value::as_str).unwrap_or("recomp").to_owned();
    let processed_messages = non_neg_u64(obj.get("processedMessages"))?;
    let total_messages = non_neg_u64(obj.get("totalMessages"))?;
    let pass_count = non_neg_u64(obj.get("passCount"))?;
    let compartments_created = non_neg_u64(obj.get("compartmentsCreated"))?;
    let message = bounded_opt_str(obj, "message", 200);
    let note = bounded_opt_str(obj, "note", 200);
    Some(RecompProgress {
        kind,
        phase: sanitize_bounded(phase, 40),
        processed_messages,
        total_messages,
        pass_count,
        compartments_created,
        message,
        note,
    })
}

fn parse_dreamer_progress(val: Option<&Value>) -> Option<DreamerProgress> {
    let obj = val?.as_object()?;
    let task = obj.get("task")?.as_str()?;
    let processed = non_neg_u64(obj.get("processed"))?;
    let total = non_neg_u64(obj.get("total"))?;
    Some(DreamerProgress { task: sanitize_bounded(task, 64), processed, total })
}

fn parse_dreamer_backlog(val: Option<&Value>) -> Vec<DreamerBacklogEntry> {
    let Some(obj) = val.and_then(Value::as_object) else { return Vec::new() };
    let mut map: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    for (task, entry) in obj.iter().take(32) {
        if let Some(e) = entry.as_object()
            && let (Some(pending), Some(total)) = (non_neg_u64(e.get("pending")), non_neg_u64(e.get("total")))
        {
            map.insert(sanitize_bounded(task, 64), (pending, total));
        }
    }
    map.into_iter().map(|(task, (pending, total))| DreamerBacklogEntry { task, pending, total }).collect()
}

fn parse_string_list(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    max_items: usize,
    max_chars: usize,
) -> Vec<String> {
    let Some(arr) = obj.get(key).and_then(Value::as_array) else { return Vec::new() };
    arr.iter()
        .take(max_items)
        .filter_map(Value::as_str)
        .map(|s| sanitize_bounded(s, max_chars))
        .filter(|s| !s.is_empty())
        .collect()
}

/// Validates a raw `/rpc/sidebar-snapshot` JSON payload into [`SidebarSnapshot`].
/// Tolerates unknown fields; rejects missing/invalid required numeric fields so callers never show zeros.
pub fn validate_sidebar_snapshot(raw: &Value) -> Result<SidebarSnapshot, UnavailableReason> {
    let Some(obj) = raw.as_object() else {
        return Err(UnavailableReason::Malformed { fields: vec!["(payload is not an object)".to_owned()] });
    };
    if let Some(err) = obj.get("error").and_then(Value::as_str) {
        return Err(UnavailableReason::RpcError(sanitize_bounded(err, 200)));
    }
    if obj.get("disabled").and_then(Value::as_bool) == Some(true) {
        let paused = obj.get("paused").and_then(Value::as_bool) == Some(true);
        return Err(UnavailableReason::NotTracked { paused });
    }

    let mut missing: Vec<String> = Vec::new();
    let usage_pct_tenths = match pct_tenths(obj.get("usagePercentage")) {
        Some(v) => v,
        None => {
            missing.push("usagePercentage".to_owned());
            0
        }
    };
    let execute_threshold_tenths = match pct_tenths(obj.get("executeThreshold")) {
        Some(v) => v,
        None => {
            missing.push("executeThreshold".to_owned());
            0
        }
    };
    let mut req_u64 = |name: &str| -> u64 {
        match non_neg_u64(obj.get(name)) {
            Some(v) => v,
            None => {
                missing.push(name.to_owned());
                0
            }
        }
    };
    let input_tokens = req_u64("inputTokens");
    let context_limit = req_u64("contextLimit");
    let system_prompt_tokens = req_u64("systemPromptTokens");
    let compartment_tokens = req_u64("compartmentTokens");
    let compartment_count = req_u64("compartmentCount");
    let memory_tokens = req_u64("memoryTokens");
    let memory_count = req_u64("memoryCount");
    let memory_block_count = req_u64("memoryBlockCount");
    let profile_tokens = req_u64("profileTokens");
    let conversation_tokens = req_u64("conversationTokens");
    let tool_call_tokens = req_u64("toolCallTokens");
    let tool_definition_tokens = req_u64("toolDefinitionTokens");
    let pending_ops_count = req_u64("pendingOpsCount");

    if !missing.is_empty() {
        return Err(UnavailableReason::Malformed { fields: missing });
    }

    // Optional token categories (absent on older plugin builds -> 0).
    let docs_tokens = non_neg_u64(obj.get("docsTokens")).unwrap_or(0);
    let fact_tokens = non_neg_u64(obj.get("factTokens")).unwrap_or(0);

    let compaction_enabled =
        obj.get("compaction_enabled").or_else(|| obj.get("compactionEnabled")).and_then(Value::as_bool);

    Ok(SidebarSnapshot {
        usage_pct_tenths,
        native_usage_pct_tenths: pct_tenths(obj.get("native_context_usage_percentage")),
        input_tokens,
        context_limit,
        execute_threshold_tenths,
        execute_threshold_clamped: obj.get("executeThresholdClamped").and_then(Value::as_bool).unwrap_or(false),
        compaction_enabled,
        system_prompt_tokens,
        docs_tokens,
        compartment_tokens,
        fact_tokens,
        memory_tokens,
        profile_tokens,
        conversation_tokens,
        tool_call_tokens,
        tool_definition_tokens,
        compartment_count,
        archived_compartment_count: non_neg_u64(obj.get("archivedCompartmentCount")).unwrap_or(0),
        memory_count,
        memory_block_count,
        pending_ops_count,
        historian_running: obj.get("historianRunning").and_then(Value::as_bool).unwrap_or(false),
        compartment_in_progress: obj.get("compartmentInProgress").and_then(Value::as_bool).unwrap_or(false),
        session_note_count: non_neg_u64(obj.get("sessionNoteCount")).unwrap_or(0),
        ready_smart_note_count: non_neg_u64(obj.get("readySmartNoteCount")).unwrap_or(0),
        total_input_tokens: non_neg_u64(obj.get("totalInputTokens")),
        tail_hygiene: parse_tail_hygiene(obj.get("tailHygiene")),
        recomp_progress: parse_recomp_progress(obj.get("recompProgress")),
        dreamer_progress: parse_dreamer_progress(obj.get("dreamerProgress")),
        dreamer_backlog: parse_dreamer_backlog(obj.get("dreamerBacklog")),
        last_dreamer_run_at: obj.get("lastDreamerRunAt").and_then(Value::as_i64).filter(|&t| t > 0),
        last_transform_error: bounded_opt_str(obj, "lastTransformError", 240),
        project_binding_warning: bounded_opt_str(obj, "projectBindingWarning", 240),
        fork_history_gap: obj.get("forkHistoryGap").and_then(Value::as_bool).unwrap_or(false),
        host_limitations: parse_string_list(obj, "hostLimitations", 16, 120),
    })
}

/// Validates a raw `/rpc/status-detail` JSON payload, matching `checkStatusDetailPayload`.
pub fn validate_status_detail(raw: &Value) -> DetailOutcome {
    let Some(obj) = raw.as_object() else {
        return DetailOutcome::Unavailable {
            reason: UnavailableReason::Malformed { fields: vec!["(payload is not an object)".to_owned()] },
            server_version: None,
        };
    };
    let server_version = bounded_opt_str(obj, "pluginVersion", 64);
    if let Some(err) = obj.get("error").and_then(Value::as_str) {
        return DetailOutcome::Unavailable {
            reason: UnavailableReason::RpcError(sanitize_bounded(err, 240)),
            server_version,
        };
    }
    if obj.get("disabled").and_then(Value::as_bool) == Some(true) {
        let paused = obj.get("paused").and_then(Value::as_bool) == Some(true);
        return DetailOutcome::Unavailable { reason: UnavailableReason::NotTracked { paused }, server_version };
    }

    let mut sidebar = match validate_sidebar_snapshot(raw) {
        Ok(s) => s,
        Err(reason) => return DetailOutcome::Unavailable { reason, server_version },
    };

    // Derive contextLimit when absent (0) and usagePercentage > 0, matching `dialogContextLimit`.
    if sidebar.context_limit == 0 && sidebar.usage_pct_tenths > 0 && sidebar.input_tokens > 0 {
        let pct = sidebar.usage_pct_tenths as f64 / 1000.0;
        if pct > 0.0 {
            sidebar.context_limit = (sidebar.input_tokens as f64 / pct).round() as u64;
        }
    }

    let mut missing: Vec<String> = Vec::new();
    let mut req_u64 = |name: &str| -> u64 {
        match non_neg_u64(obj.get(name)) {
            Some(v) => v,
            None => {
                missing.push(name.to_owned());
                0
            }
        }
    };
    let active_tags = req_u64("activeTags");
    let dropped_tags = req_u64("droppedTags");
    let total_tags = req_u64("totalTags");
    let active_bytes = req_u64("activeBytes");
    let last_nudge_tokens = req_u64("lastNudgeTokens");
    let protected_tag_count = req_u64("protectedTagCount");
    let history_block_tokens = req_u64("historyBlockTokens");

    let last_response_time = match finite_f64(obj.get("lastResponseTime")) {
        Some(v) => v.round() as i64,
        None => {
            missing.push("lastResponseTime".to_owned());
            0
        }
    };
    let cache_remaining_ms = match finite_f64(obj.get("cacheRemainingMs")) {
        Some(v) => v.round() as i64,
        None => {
            missing.push("cacheRemainingMs".to_owned());
            0
        }
    };
    let is_subagent = match obj.get("isSubagent").and_then(Value::as_bool) {
        Some(b) => b,
        None => {
            missing.push("isSubagent".to_owned());
            false
        }
    };
    let cache_expired = match obj.get("cacheExpired").and_then(Value::as_bool) {
        Some(b) => b,
        None => {
            missing.push("cacheExpired".to_owned());
            false
        }
    };
    let cache_ttl = match obj.get("cacheTtl").and_then(Value::as_str) {
        Some(s) => sanitize_bounded(s, 64),
        None => {
            missing.push("cacheTtl".to_owned());
            String::new()
        }
    };

    if !missing.is_empty() {
        return DetailOutcome::Unavailable { reason: UnavailableReason::Malformed { fields: missing }, server_version };
    }

    let mut ignored_fields = Vec::new();
    let window_geometry = match obj.get("windowGeometry") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let parsed = parse_window_geometry(v);
            if parsed.is_none() {
                ignored_fields.push("windowGeometry".to_owned());
            }
            parsed
        }
    };
    let compaction_marker = match obj.get("compactionMarker") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let parsed = parse_compaction_marker(v);
            if parsed.is_none() {
                ignored_fields.push("compactionMarker".to_owned());
            }
            parsed
        }
    };
    let pending_ops = obj
        .get("pendingOps")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(32)
                .filter_map(|item| {
                    let o = item.as_object()?;
                    let tag_id = o.get("tagId")?.as_i64()?;
                    let op = o.get("operation")?.as_str()?;
                    Some(PendingOp { tag_id, operation: sanitize_bounded(op, 64) })
                })
                .collect()
        })
        .unwrap_or_default();

    let dreamer_failures = obj
        .get("dreamerFailures")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .take(16)
                .filter_map(|item| {
                    let o = item.as_object()?;
                    let task = sanitize_bounded(o.get("task")?.as_str()?, 64);
                    let err = sanitize_bounded(o.get("error")?.as_str()?, 180);
                    Some((task, err))
                })
                .collect()
        })
        .unwrap_or_default();

    let dreamer_tick_failure = obj.get("dreamerTickFailure").and_then(Value::as_object).and_then(|o| {
        let stage = sanitize_bounded(o.get("stage")?.as_str()?, 64);
        let at = finite_f64(o.get("at"))?.round() as i64;
        Some((stage, at))
    });

    let config_reload_failure = obj.get("configReloadFailure").and_then(Value::as_object).and_then(|o| {
        let path = sanitize_bounded(o.get("path")?.as_str()?, 160);
        let msg = sanitize_bounded(o.get("message")?.as_str()?, 200);
        Some(format!("{path}: {msg}"))
    });

    let checkpoint_instructions = obj.get("checkpointInstructions").and_then(Value::as_object).and_then(|o| {
        let rows = non_neg_u64(o.get("rows"))?;
        let tokens = non_neg_u64(o.get("tokens"))?;
        (rows > 0 && tokens > 0).then_some((rows, tokens))
    });

    let embedding = obj.get("embedding").and_then(Value::as_object).and_then(|o| {
        let state = sanitize_bounded(o.get("state")?.as_str()?, 32);
        let indexed = non_neg_u64(o.get("indexed"))?;
        let total = non_neg_u64(o.get("total"))?;
        Some((state, indexed, total))
    });

    let (memory_histogram_total, memory_histogram_unclassified) = obj
        .get("memoryImportanceHistogram")
        .and_then(Value::as_object)
        .map(|h| (non_neg_u64(h.get("total")), non_neg_u64(h.get("unclassified"))))
        .unwrap_or((None, None));

    let mut warnings = Vec::new();
    if let Some(err) = &sidebar.last_transform_error {
        warnings.push(err.clone());
    }
    if let Some(warn) = &sidebar.project_binding_warning {
        warnings.push(warn.clone());
    }
    if let Some(err) = &config_reload_failure {
        warnings.push(format!("Config reload failed: {err}"));
    }
    for w in parse_string_list(obj, "hiddenVariantWarnings", 8, 200) {
        warnings.push(w);
    }
    for lim in &sidebar.host_limitations {
        warnings.push(format!("Host limitation: {lim}"));
    }
    if sidebar.fork_history_gap {
        warnings.push("Fork history gap detected; history rebuild needed.".to_owned());
    }
    if obj.get("memoryAuthorityMismatch").and_then(Value::as_bool) == Some(true) {
        warnings.push("Memory authority mismatch detected.".to_owned());
    }

    DetailOutcome::Ready(Box::new(StatusDetail {
        plugin_version: server_version,
        sidebar,
        active_tags,
        dropped_tags,
        total_tags,
        tag_counts_authoritative: obj.get("tagCountsAuthoritative").and_then(Value::as_bool).unwrap_or(true),
        active_bytes,
        last_nudge_tokens,
        protected_tag_count,
        is_subagent,
        pending_ops,
        window_geometry,
        cache_ttl,
        cache_ttl_source: bounded_opt_str(obj, "cacheTtlSource", 64),
        cache_ttl_model_key: bounded_opt_str(obj, "cacheTtlModelKey", 128),
        cache_ttl_ms: finite_f64(obj.get("cacheTtlMs")).map(|v| v.round() as i64),
        cache_remaining_ms,
        cache_expired,
        cache_never_expires: obj.get("cacheNeverExpires").and_then(Value::as_bool).unwrap_or(false)
            || cache_remaining_ms < 0,
        last_response_time,
        history_block_tokens,
        compression_budget: non_neg_u64(obj.get("compressionBudget")),
        compression_usage: bounded_opt_str(obj, "compressionUsage", 64),
        execute_threshold_mode: bounded_opt_str(obj, "executeThresholdMode", 32),
        execute_threshold_tokens: non_neg_u64(obj.get("executeThresholdTokens")),
        compaction_marker,
        active_profile: bounded_opt_str(obj, "activeProfile", 64),
        config_generation: non_neg_u64(obj.get("configGeneration")),
        config_adopted_at: finite_f64(obj.get("configAdoptedAt")).map(|v| v.round() as i64),
        config_reload_failure,
        dreamer_unsupported_tasks: parse_string_list(obj, "dreamerUnsupportedTasks", 16, 64),
        dreamer_skipped: parse_string_list(obj, "dreamerSkipped", 16, 120),
        dreamer_failures,
        dreamer_tick_failure,
        hidden_model_skips: parse_string_list(obj, "hiddenModelSkips", 16, 120),
        hidden_variant_warnings: parse_string_list(obj, "hiddenVariantWarnings", 8, 200),
        checkpoint_instructions,
        embedding,
        memory_histogram_total,
        memory_histogram_unclassified,
        warnings,
        ignored_fields,
    }))
}

fn parse_window_geometry(val: &Value) -> Option<WindowGeometry> {
    let obj = val.as_object()?;
    let usable_soft = non_neg_u64(obj.get("usableSoft"))?;
    let usable_hard = non_neg_u64(obj.get("usableHard")).unwrap_or(usable_soft);
    let geometry = sanitize_bounded(obj.get("geometry").and_then(Value::as_str).unwrap_or("shared"), 32);
    let deriv = obj.get("derivation")?.as_object()?;
    let window = non_neg_u64(deriv.get("window"))?;
    let reserve = non_neg_u64(deriv.get("reserve"))?;
    let reserve_source = sanitize_bounded(deriv.get("reserveSource")?.as_str()?, 32);
    let window_source = sanitize_bounded(deriv.get("windowSource").and_then(Value::as_str).unwrap_or("catalog"), 32);
    Some(WindowGeometry { usable_soft, usable_hard, geometry, window, reserve, reserve_source, window_source })
}

fn parse_compaction_marker(val: &Value) -> Option<CompactionMarker> {
    let obj = val.as_object()?;
    let code = match obj.get("code") {
        Some(Value::Null) | None => None,
        Some(Value::String(s)) => Some(sanitize_bounded(s, 32)),
        _ => return None,
    };
    let attempts = non_neg_u64(obj.get("attempts"))?;
    let last_error = match obj.get("lastError") {
        Some(Value::Null) | None => None,
        Some(Value::String(s)) => Some(sanitize_bounded(s, 180)),
        _ => return None,
    };
    Some(CompactionMarker { code, attempts, last_error })
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{Shutdown, TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::JoinHandle;

    use super::*;

    type MockRoutes = Arc<Mutex<Vec<(String, String, u16, Value)>>>;

    /// Minimal loopback fake Magic Context RPC server for adapter tests.
    struct FakeMagicServer {
        port: u16,
        pid: u64,
        instance_id: Option<String>,
        token: Option<String>,
        routes: MockRoutes,
        seen_auth: Arc<Mutex<Vec<Option<String>>>>,
        health_identity: Arc<Mutex<Option<String>>>,
        close_after_health: Arc<AtomicBool>,
        health_hits: Arc<AtomicUsize>,
        connections: Arc<AtomicUsize>,
        shutdown: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl FakeMagicServer {
        fn start(pid: u64, instance_id: Option<&str>, token: Option<&str>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake magic context");
            let port = listener.local_addr().unwrap().port();
            let routes: MockRoutes = Arc::new(Mutex::new(Vec::new()));
            let seen_auth: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
            let health_hits = Arc::new(AtomicUsize::new(0));
            let connections = Arc::new(AtomicUsize::new(0));
            let shutdown = Arc::new(AtomicBool::new(false));

            let t_routes = Arc::clone(&routes);
            let t_auth = Arc::clone(&seen_auth);
            let t_health = Arc::clone(&health_hits);
            let t_conns = Arc::clone(&connections);
            let t_stop = Arc::clone(&shutdown);
            let expected_tok = token.map(str::to_owned);
            let health_identity = Arc::new(Mutex::new(instance_id.map(str::to_owned)));
            let health_inst = Arc::clone(&health_identity);
            let close_after_health = Arc::new(AtomicBool::new(false));
            let close_health = Arc::clone(&close_after_health);

            let thread = std::thread::spawn(move || {
                for incoming in listener.incoming() {
                    if t_stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(mut stream) = incoming else { break };
                    if t_stop.load(Ordering::SeqCst) {
                        break;
                    }
                    t_conns.fetch_add(1, Ordering::SeqCst);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                    let Ok(mut reader) = stream.try_clone().map(BufReader::new) else { continue };
                    let mut health_passed = false;
                    loop {
                        let mut req_line = String::new();
                        if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                            break;
                        }
                        let mut parts = req_line.split_whitespace();
                        let method = parts.next().unwrap_or("").to_owned();
                        let path = parts.next().unwrap_or("").to_owned();
                        let mut content_len = 0usize;
                        let mut auth_header = None;
                        loop {
                            let mut line = String::new();
                            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                                break;
                            }
                            let trimmed = line.trim_end_matches(['\r', '\n']);
                            if trimmed.is_empty() {
                                break;
                            }
                            if let Some((k, v)) = trimmed.split_once(':') {
                                if k.trim().eq_ignore_ascii_case("content-length") {
                                    content_len = v.trim().parse().unwrap_or(0);
                                } else if k.trim().eq_ignore_ascii_case("authorization") {
                                    auth_header = Some(v.trim().to_owned());
                                }
                            }
                        }
                        let mut body = vec![0u8; content_len];
                        if content_len > 0 {
                            let _ = reader.read_exact(&mut body);
                        }
                        if path == "/health" && method == "GET" {
                            assert!(auth_header.is_none(), "/health must be unauthenticated");
                            t_health.fetch_add(1, Ordering::SeqCst);
                            let mut res = serde_json::Map::new();
                            res.insert("ok".into(), Value::Bool(true));
                            res.insert("pid".into(), Value::from(pid));
                            if let Some(inst) = health_inst.lock().unwrap().as_ref() {
                                res.insert("instance_id".into(), Value::String(inst.clone()));
                            }
                            write_json(&mut stream, 200, &Value::Object(res), true);
                            if close_health.load(Ordering::SeqCst) {
                                let _ = stream.shutdown(Shutdown::Both);
                                break;
                            }
                            health_passed = true;
                            continue;
                        }
                        t_auth.lock().unwrap().push(auth_header.clone());
                        if !health_passed {
                            write_json(
                                &mut stream,
                                403,
                                &json!({"error": "health required on this connection"}),
                                false,
                            );
                            break;
                        }
                        if let Some(exp) = &expected_tok
                            && auth_header.as_deref() != Some(format!("Bearer {exp}").as_str())
                        {
                            write_json(&mut stream, 401, &json!({ "error": "Unauthorized" }), false);
                            break;
                        }
                        let matched = t_routes
                            .lock()
                            .unwrap()
                            .iter()
                            .rev()
                            .find(|(m, p, _, _)| *m == method && *p == path)
                            .map(|(_, _, st, b)| (*st, b.clone()));
                        if let Some((st, val)) = matched {
                            write_json(&mut stream, st, &val, false);
                        } else {
                            write_json(&mut stream, 404, &json!({ "error": "not found" }), false);
                        }
                        break;
                    }
                }
            });

            Self {
                port,
                pid,
                instance_id: instance_id.map(str::to_owned),
                token: token.map(str::to_owned),
                routes,
                seen_auth,
                health_identity,
                close_after_health,
                health_hits,
                connections,
                shutdown,
                thread: Some(thread),
            }
        }

        fn route(&self, method: &str, path: &str, status: u16, body: Value) {
            self.routes.lock().unwrap().push((method.to_owned(), path.to_owned(), status, body));
        }

        fn write_port_file(&self, storage_dir: &Path, project_dir: &Path, started_at: u64) {
            let dir = storage_dir.join("rpc").join(project_hash(project_dir));
            std::fs::create_dir_all(&dir).unwrap();
            let suffix = self.instance_id.as_deref().map(|s| format!("-{s}")).unwrap_or_default();
            let path = dir.join(format!("port-{}{suffix}.json", self.pid));
            let mut obj = serde_json::Map::new();
            obj.insert("port".into(), Value::from(self.port));
            obj.insert("pid".into(), Value::from(self.pid));
            obj.insert("started_at".into(), Value::from(started_at));
            if let Some(tok) = &self.token {
                obj.insert("token".into(), Value::String(tok.clone()));
            }
            if let Some(inst) = &self.instance_id {
                obj.insert("instance_id".into(), Value::String(inst.clone()));
            }
            std::fs::write(path, Value::Object(obj).to_string()).unwrap();
        }
    }

    impl Drop for FakeMagicServer {
        fn drop(&mut self) {
            self.shutdown.store(true, Ordering::SeqCst);
            let _ = TcpStream::connect_timeout(
                &format!("127.0.0.1:{}", self.port).parse().unwrap(),
                Duration::from_millis(100),
            );
            if let Some(h) = self.thread.take() {
                let _ = h.join();
            }
        }
    }

    fn write_json(stream: &mut TcpStream, status: u16, body: &Value, keep_alive: bool) {
        let bytes = serde_json::to_vec(body).unwrap();
        let connection = if keep_alive { "keep-alive" } else { "close" };
        let head = format!(
            "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: {connection}\r\n\r\n",
            bytes.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(&bytes);
        let _ = stream.flush();
        if !keep_alive {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    /// Captured `SidebarSnapshot` JSON shape matching cached `rpc-types.ts`.
    fn captured_sidebar_json() -> Value {
        json!({
            "sessionId": "ses_mc_001",
            "usagePercentage": 47.6,
            "inputTokens": 95200,
            "contextLimit": 200000,
            "executeThreshold": 65,
            "executeThresholdClamped": false,
            "compaction_enabled": true,
            "systemPromptTokens": 12400,
            "docsTokens": 6100,
            "compartmentTokens": 14800,
            "compartmentCount": 3,
            "factTokens": 2300,
            "memoryTokens": 5400,
            "memoryCount": 18,
            "memoryBlockCount": 6,
            "profileTokens": 1200,
            "conversationTokens": 28500,
            "toolCallTokens": 19200,
            "toolDefinitionTokens": 5300,
            "pendingOpsCount": 2,
            "historianRunning": false,
            "compartmentInProgress": false,
            "sessionNoteCount": 4,
            "readySmartNoteCount": 1,
            "cacheTtl": "5m",
            "lastTransformError": null,
            "lastDreamerRunAt": 1797370000000_i64,
            "projectIdentity": "proj_abc",
            "totalInputTokens": 420000,
            "tailHygiene": {
                "u": 9400,
                "t": 38000,
                "severity": 0.247,
                "evaluable": true,
                "generationInvalidated": false,
                "baselineGeneration": 12,
                "computedAt": 1797373900000_i64
            },
            "futureUnknownField": { "nested": [1, 2, 3] }
        })
    }

    /// Captured `StatusDetail` JSON shape matching cached `rpc-types.ts`.
    fn captured_status_detail_json() -> Value {
        let mut obj = captured_sidebar_json().as_object().unwrap().clone();
        obj.insert("pluginVersion".into(), json!("0.49.143"));
        obj.insert("activeProfile".into(), json!("balanced"));
        obj.insert("configGeneration".into(), json!(4));
        obj.insert("configAdoptedAt".into(), json!(1797370000000_i64));
        obj.insert("tagCounter".into(), json!(84));
        obj.insert("activeTags".into(), json!(31));
        obj.insert("droppedTags".into(), json!(53));
        obj.insert("totalTags".into(), json!(84));
        obj.insert("tagCountsAuthoritative".into(), json!(true));
        obj.insert("activeBytes".into(), json!(184320));
        obj.insert("lastResponseTime".into(), json!(1797373800000_i64));
        obj.insert("lastNudgeTokens".into(), json!(48000));
        obj.insert("isSubagent".into(), json!(false));
        obj.insert(
            "pendingOps".into(),
            json!([{"tagId": 41, "operation": "drop"}, {"tagId": 42, "operation": "summarize"}]),
        );
        obj.insert("cacheTtlMs".into(), json!(300000));
        obj.insert("cacheRemainingMs".into(), json!(192000));
        obj.insert("cacheExpired".into(), json!(false));
        obj.insert("protectedTagCount".into(), json!(5));
        obj.insert("historyBudgetPercentage".into(), json!(25));
        obj.insert("historyBlockTokens".into(), json!(14800));
        obj.insert("compressionBudget".into(), json!(50000));
        obj.insert("compressionUsage".into(), json!("29.6%"));
        obj.insert("toastDurationMs".into(), json!(4000));
        obj.insert("executeThresholdMode".into(), json!("percentage"));
        obj.insert(
            "memoryImportanceHistogram".into(),
            json!({
                "total": 18,
                "unclassified": 2,
                "bands": { "0-19": 1, "20-39": 3, "40-59": 5, "60-79": 4, "80-100": 3 }
            }),
        );
        obj.insert(
            "windowGeometry".into(),
            json!({
                "usableSoft": 180000,
                "usableHard": 192000,
                "geometry": "shared_upfront",
                "derivation": {
                    "window": 200000,
                    "reserve": 20000,
                    "reserveSource": "output_catalog",
                    "geometry": "shared_upfront",
                    "windowSource": "catalog",
                    "absoluteWall": 200000
                }
            }),
        );
        obj.insert(
            "storage_versions".into(),
            json!({
                "context_db_schema_version": 14,
                "plugin_supported_version": 14
            }),
        );
        obj.insert("someNewerServerField".into(), json!("tolerated"));
        Value::Object(obj)
    }

    #[test]
    fn canonical_directory_key_normalizes_windows_spellings() {
        let a = project_directory_key(r"\\?\C:\Users\Demo\Work\App\");
        let b = project_directory_key("c:/users/demo/work/app");
        let c = project_directory_key(r"C:\Users\Demo\sub\..\Work\App");
        assert_eq!(a, "c:/users/demo/work/app");
        assert_eq!(a, b);
        assert_eq!(a, c);
        assert_eq!(project_directory_key(r"\\?\UNC\server\share\dir\"), "//server/share/dir");
        assert_eq!(project_directory_key("/home/User/Repo/"), "/home/User/Repo");
    }

    #[test]
    fn secret_token_redacts_in_debug_and_scrubs_errors() {
        let tok = SecretToken::new("super-secret-bearer-token-999".into());
        assert_eq!(format!("{tok:?}"), "[REDACTED]");
        let echoed = br#"{"error":"bad header Bearer super-secret-bearer-token-999"}"#;
        assert_eq!(scrub_error_body(echoed, Some(&tok)), "");
        let safe = br#"{"error":"session not found"}"#;
        assert_eq!(scrub_error_body(safe, Some(&tok)), "session not found");
    }

    #[test]
    fn discovers_verifies_health_fetches_sidebar_and_detail_with_bearer() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("project");
        std::fs::create_dir_all(&proj).unwrap();
        let storage = tmp.path().join("mc-storage");

        let live_pid = u64::from(std::process::id());
        let srv = FakeMagicServer::start(live_pid, Some("inst-a"), Some("tok-secret-123"));
        srv.route("POST", "/rpc/sidebar-snapshot", 200, captured_sidebar_json());
        srv.route("POST", "/rpc/status-detail", 200, captured_status_detail_json());
        srv.write_port_file(&storage, &proj, 1_700_000_000_000);

        let store = Storage::Dir(storage);
        let cancel = CancelHandle::new();

        let side = fetch_sidebar(&store, &proj, "ses_mc_001", &cancel);
        let SidebarOutcome::Ready(snap) = side else { panic!("expected Ready sidebar, got {side:?}") };
        assert_eq!(snap.usage_pct_tenths, 476);
        assert_eq!(snap.input_tokens, 95200);
        assert_eq!(snap.context_limit, 200000);
        assert_eq!(snap.system_prompt_tokens, 12400);
        assert_eq!(snap.docs_tokens, 6100);
        assert_eq!(snap.fact_tokens, 2300);
        assert_eq!(snap.compartment_count, 3);
        assert_eq!(snap.tail_hygiene.as_ref().unwrap().u_tokens, 9400);

        let detail = fetch_status_detail(&store, &proj, "ses_mc_001", Some("anthropic/claude-sonnet"), &cancel);
        let DetailOutcome::Ready(det) = detail else { panic!("expected Ready detail, got {detail:?}") };
        assert_eq!(det.plugin_version.as_deref(), Some("0.49.143"));
        assert_eq!(det.active_tags, 31);
        assert_eq!(det.dropped_tags, 53);
        assert_eq!(det.pending_ops.len(), 2);
        assert_eq!(det.compression_budget, Some(50000));
        assert_eq!(det.active_profile.as_deref(), Some("balanced"));

        // Verify Bearer header was actually sent on both RPC calls.
        let auths = srv.seen_auth.lock().unwrap();
        assert_eq!(auths.len(), 2);
        assert!(auths.iter().all(|a| a.as_deref() == Some("Bearer tok-secret-123")));
    }

    #[test]
    fn health_rejects_mismatched_pid_or_instance_and_hides_when_absent() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("project");
        std::fs::create_dir_all(&proj).unwrap();
        let storage = tmp.path().join("mc-storage");

        // Server reports live pid, instance="real", but port file claims instance="wrong".
        let live_pid = u64::from(std::process::id());
        let srv = FakeMagicServer::start(live_pid, Some("real"), None);
        let dir = storage.join("rpc").join(project_hash(&proj));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("port-{live_pid}-wrong.json")),
            json!({ "port": srv.port, "pid": live_pid, "started_at": 100, "instance_id": "wrong" }).to_string(),
        )
        .unwrap();

        let store = Storage::Dir(storage);
        let cancel = CancelHandle::new();
        assert_eq!(fetch_sidebar(&store, &proj, "ses_1", &cancel), SidebarOutcome::NotPresent);
        assert_eq!(srv.health_hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn session_owner_fallback_discovers_server_under_sibling_hash() {
        let tmp = tempfile::tempdir().unwrap();
        let proj_a = tmp.path().join("dir-a");
        let proj_b = tmp.path().join("dir-b");
        std::fs::create_dir_all(&proj_a).unwrap();
        std::fs::create_dir_all(&proj_b).unwrap();
        let storage = tmp.path().join("mc-storage");

        let live_pid = u64::from(std::process::id());
        let srv = FakeMagicServer::start(live_pid, Some("i1"), Some("tok-fb"));
        srv.route("POST", "/rpc/session-owner", 200, json!({ "owner": true }));
        srv.route("POST", "/rpc/sidebar-snapshot", 200, captured_sidebar_json());
        // Write port file under proj_b, then query for proj_a with matching sessionId.
        srv.write_port_file(&storage, &proj_b, 1_700_000_000_000);

        let store = Storage::Dir(storage);
        let cancel = CancelHandle::new();
        let out = fetch_sidebar(&store, &proj_a, "ses_mc_001", &cancel);
        assert!(matches!(out, SidebarOutcome::Ready(_)));
    }

    #[test]
    fn skips_dead_pid_port_files_before_any_network_call() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("project");
        std::fs::create_dir_all(&proj).unwrap();
        let storage = tmp.path().join("mc-storage");

        // Find a guaranteed-dead PID (u32::MAX - 3 is never a live process ID).
        let dead_pid = (u32::MAX - 3) as u64;
        assert!(!is_pid_alive(dead_pid), "test dead_pid must not be alive");

        // Listen on a real port so any stray TCP connect would increment `connections` / `health_hits`.
        let dead_srv = FakeMagicServer::start(dead_pid, Some("dead-inst"), None);
        dead_srv.route("POST", "/rpc/sidebar-snapshot", 200, captured_sidebar_json());
        dead_srv.write_port_file(&storage, &proj, 9_999_999_999_999);

        let store = Storage::Dir(storage.clone());
        let cancel = CancelHandle::new();
        assert_eq!(fetch_sidebar(&store, &proj, "ses_1", &cancel), SidebarOutcome::NotPresent);
        assert_eq!(dead_srv.connections.load(Ordering::SeqCst), 0, "dead-PID port file must never be dialed");
        assert_eq!(dead_srv.health_hits.load(Ordering::SeqCst), 0);

        // Even with a newer started_at on the dead port file, discovery skips it and finds the live server.
        let live_pid = u64::from(std::process::id());
        let live_srv = FakeMagicServer::start(live_pid, Some("live-inst"), None);
        live_srv.route("POST", "/rpc/sidebar-snapshot", 200, captured_sidebar_json());
        live_srv.write_port_file(&storage, &proj, 1_000);

        let out = fetch_sidebar(&store, &proj, "ses_1", &cancel);
        assert!(matches!(out, SidebarOutcome::Ready(_)));
        assert_eq!(dead_srv.connections.load(Ordering::SeqCst), 0, "dead-PID port file still never dialed");
        assert_eq!(live_srv.health_hits.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn caches_endpoint_records_but_checks_health_before_every_rpc() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("project");
        std::fs::create_dir_all(&proj).unwrap();
        let storage = tmp.path().join("mc-storage");

        let live_pid = u64::from(std::process::id());
        let srv1 = FakeMagicServer::start(live_pid, Some("inst-1"), Some("tok-1"));
        srv1.route("POST", "/rpc/sidebar-snapshot", 200, captured_sidebar_json());
        srv1.route("POST", "/rpc/status-detail", 200, captured_status_detail_json());
        srv1.write_port_file(&storage, &proj, 1_000);

        let store = Storage::Dir(storage.clone());
        let mut cache = EndpointCache::default();
        let cancel = CancelHandle::new();

        // First call verifies discovery and checks the RPC connection's endpoint again.
        assert!(matches!(fetch_sidebar_cached(&store, &mut cache, &proj, "ses_1", &cancel), SidebarOutcome::Ready(_)));
        assert_eq!(srv1.health_hits.load(Ordering::SeqCst), 2);

        // Cached detail and sidebar calls each check the endpoint.
        assert!(matches!(
            fetch_status_detail_cached(&store, &mut cache, &proj, "ses_1", None, &cancel),
            DetailOutcome::Ready(_)
        ));
        assert!(matches!(fetch_sidebar_cached(&store, &mut cache, &proj, "ses_1", &cancel), SidebarOutcome::Ready(_)));
        assert_eq!(srv1.health_hits.load(Ordering::SeqCst), 4);

        // Keep the old port reserved but make that listener fail identity verification.
        let srv2 = FakeMagicServer::start(live_pid, Some("inst-2"), Some("tok-2"));
        srv2.route("POST", "/rpc/sidebar-snapshot", 200, captured_sidebar_json());
        srv2.write_port_file(&storage, &proj, 2_000);
        *srv1.health_identity.lock().unwrap() = Some("retired".into());

        // Next call verifies the stale address, invalidates the cache and discovers srv2.
        assert!(matches!(fetch_sidebar_cached(&store, &mut cache, &proj, "ses_1", &cancel), SidebarOutcome::Ready(_)));
        assert_eq!(srv1.health_hits.load(Ordering::SeqCst), 5);
        assert_eq!(srv1.seen_auth.lock().unwrap().len(), 3);
        assert_eq!(srv2.health_hits.load(Ordering::SeqCst), 2);

        assert!(matches!(fetch_sidebar_cached(&store, &mut cache, &proj, "ses_1", &cancel), SidebarOutcome::Ready(_)));
        assert_eq!(srv2.health_hits.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn cached_pid_cannot_authorize_rpc_after_the_listener_identity_changes() {
        for replacement in [None, Some("replacement".to_owned())] {
            let temp = tempfile::tempdir().unwrap();
            let project = temp.path().join("project");
            std::fs::create_dir(&project).unwrap();
            let storage = temp.path().join("mc");
            let server = FakeMagicServer::start(u64::from(std::process::id()), Some("original"), Some("local-token"));
            server.route("POST", "/rpc/sidebar-snapshot", 200, captured_sidebar_json());
            server.write_port_file(&storage, &project, 1);
            let store = Storage::Dir(storage);
            let mut cache = EndpointCache::default();
            let cancel = CancelHandle::new();
            assert!(matches!(
                fetch_sidebar_cached(&store, &mut cache, &project, "ses_1", &cancel),
                SidebarOutcome::Ready(_)
            ));
            assert_eq!(server.seen_auth.lock().unwrap().len(), 1);
            *server.health_identity.lock().unwrap() = replacement;
            assert_eq!(
                fetch_sidebar_cached(&store, &mut cache, &project, "ses_1", &cancel),
                SidebarOutcome::NotPresent
            );
            assert_eq!(server.seen_auth.lock().unwrap().len(), 1, "no RPC may reach the replacement listener");
        }
    }

    #[test]
    fn authenticated_rpc_uses_only_the_health_socket_and_fails_if_that_socket_closes() {
        let pid = u64::from(std::process::id());
        let server = FakeMagicServer::start(pid, Some("instance"), Some("local-token"));
        server.route("POST", "/rpc/sidebar-snapshot", 200, captured_sidebar_json());
        let endpoint = Endpoint {
            port: server.port,
            pid,
            instance_id: Some("instance".into()),
            token: Some(SecretToken("local-token".into())),
        };
        let cancel = CancelHandle::new();
        let send =
            || rpc_post(&endpoint, "sidebar-snapshot", &json!({}), RPC_CONNECT_TIMEOUT, RPC_REQUEST_TIMEOUT, &cancel);
        assert!(send().is_ok());
        assert_eq!(
            server.connections.load(Ordering::SeqCst),
            1,
            "health and the authorized POST must share one connection"
        );
        assert_eq!(server.seen_auth.lock().unwrap().len(), 1);

        server.close_after_health.store(true, Ordering::SeqCst);
        assert!(send().is_err());
        assert_eq!(server.connections.load(Ordering::SeqCst), 2, "the library must not dial a replacement socket");
        assert_eq!(server.seen_auth.lock().unwrap().len(), 1, "the bearer must not reach another connection");
    }

    #[test]
    fn malformed_disabled_and_error_responses_report_unavailable_not_zeros() {
        // Missing required fields -> Malformed.
        let malformed = json!({ "sessionId": "ses_1", "inputTokens": 1000 });
        assert!(matches!(
            validate_sidebar_snapshot(&malformed),
            Err(UnavailableReason::Malformed { ref fields }) if fields.contains(&"usagePercentage".to_owned())
        ));

        // Disabled / paused -> NotTracked.
        let disabled = json!({ "sessionId": "ses_1", "disabled": true, "paused": true, "pluginVersion": "0.49.143" });
        assert_eq!(validate_sidebar_snapshot(&disabled), Err(UnavailableReason::NotTracked { paused: true }));
        assert_eq!(
            validate_status_detail(&disabled),
            DetailOutcome::Unavailable {
                reason: UnavailableReason::NotTracked { paused: true },
                server_version: Some("0.49.143".to_owned()),
            }
        );

        // Error envelope -> RpcError.
        let err = json!({ "error": "database locked" });
        assert_eq!(validate_sidebar_snapshot(&err), Err(UnavailableReason::RpcError("database locked".to_owned())));

        // Storage::Disabled never reads disk.
        let cancel = CancelHandle::new();
        assert_eq!(fetch_sidebar(&Storage::Disabled, Path::new("."), "ses_1", &cancel), SidebarOutcome::NotPresent);
    }
}
