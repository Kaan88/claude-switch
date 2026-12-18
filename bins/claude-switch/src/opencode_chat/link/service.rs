//! Registration discovery (`service.json`), strict loopback URL validation, redacted credentials,
//! version compatibility checks, and starting the OpenCode service on explicit request.

use std::ffi::OsStr;
use std::fmt;
use std::fs::File;
use std::io::{self, Read};
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use claude_switch_core::{Place, launch};
use serde_json::Value;
use ureq::http::HeaderValue;

/// Maximum `service.json` size read from disk (64 KiB).
pub const MAX_REGISTRATION_BYTES: usize = 64 * 1024;
const START_TIMEOUT: Duration = Duration::from_secs(60);

/// A password held in memory without ever exposing its bytes in `Debug`, `Display` or serialization.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(Vec<u8>);

impl Secret {
    pub fn new(password: String) -> Self {
        Self(password.into_bytes())
    }

    /// Builds a sensitive HTTP `Authorization: Basic ...` header for user `opencode`.
    /// Temporary credential buffers are wiped before returning.
    pub fn basic_auth_header(&self) -> Result<HeaderValue, &'static str> {
        let mut raw = Vec::with_capacity("opencode:".len() + self.0.len());
        raw.extend_from_slice(b"opencode:");
        raw.extend_from_slice(&self.0);

        let mut encoded = String::with_capacity(6 + raw.len().div_ceil(3) * 4);
        encoded.push_str("Basic ");
        base64::engine::general_purpose::STANDARD.encode_string(&raw, &mut encoded);

        wipe(&mut raw);
        let mut encoded_bytes = encoded.into_bytes();
        let header = HeaderValue::from_bytes(&encoded_bytes);
        wipe(&mut encoded_bytes);

        let mut header = header.map_err(|_| "credentials could not form an authorization header")?;
        // Kept out of `Debug` output should `ureq` or `http` ever format headers.
        header.set_sensitive(true);
        Ok(header)
    }

    /// Returns `true` if `text` contains the raw password or its HTTP Basic token (`base64("opencode:<pw>")`).
    /// Temporary encoded buffers are wiped before returning.
    pub fn appears_in(&self, text: &str) -> bool {
        if text.is_empty() || self.0.is_empty() {
            return false;
        }
        if let Ok(pw) = std::str::from_utf8(&self.0)
            && !pw.is_empty()
            && text.contains(pw)
        {
            return true;
        }
        let mut raw = Vec::with_capacity("opencode:".len() + self.0.len());
        raw.extend_from_slice(b"opencode:");
        raw.extend_from_slice(&self.0);

        let mut b64 = String::with_capacity(raw.len().div_ceil(3) * 4);
        base64::engine::general_purpose::STANDARD.encode_string(&raw, &mut b64);
        wipe(&mut raw);

        let leaked = !b64.is_empty() && text.contains(&b64);
        let mut b64_bytes = b64.into_bytes();
        wipe(&mut b64_bytes);
        leaked
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        wipe(&mut self.0);
    }
}

fn wipe(bytes: &mut [u8]) {
    bytes.fill(0);
    std::hint::black_box(bytes);
}

/// Validated loopback host for an OpenCode server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoopbackHost {
    V4(Ipv4Addr),
    V6(Ipv6Addr),
    Localhost,
}

impl fmt::Display for LoopbackHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoopbackHost::V4(ip) => write!(f, "{ip}"),
            LoopbackHost::V6(ip) => write!(f, "[{ip}]"),
            LoopbackHost::Localhost => f.write_str("localhost"),
        }
    }
}

/// Validated `http://<loopback>:<port>` origin with no userinfo, path, query or fragment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaseUrl {
    host: LoopbackHost,
    port: u16,
}

impl BaseUrl {
    /// Accepts only `http://` loopback IP literals or `localhost` with an explicit non-zero port.
    /// Refuses userinfo (`@`), other hosts, paths (`/`), queries (`?`), fragments (`#`) and control characters.
    pub fn parse(raw: &str) -> Result<Self, &'static str> {
        let Some(authority) = raw.strip_prefix("http://") else {
            return Err("server URL must use http://");
        };
        if authority.is_empty()
            || authority.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
            || authority.contains(['@', '/', '\\', '?', '#'])
        {
            return Err("server URL must not contain userinfo, paths, queries or fragments");
        }

        let (host, port_str) = if let Some(rest) = authority.strip_prefix('[') {
            let Some((addr_str, after)) = rest.split_once(']') else {
                return Err("malformed IPv6 host in server URL");
            };
            let Some(port_str) = after.strip_prefix(':') else {
                return Err("server URL must include an explicit port");
            };
            let ip: Ipv6Addr = addr_str.parse().map_err(|_| "invalid IPv6 literal in server URL")?;
            if !ip.is_loopback() {
                return Err("server URL host is not a loopback address");
            }
            (LoopbackHost::V6(ip), port_str)
        } else {
            if authority.contains(['[', ']']) {
                return Err("malformed host in server URL");
            }
            let Some((host_str, port_str)) = authority.split_once(':') else {
                return Err("server URL must include an explicit port");
            };
            if port_str.contains(':') {
                return Err("malformed authority in server URL");
            }
            let host = if host_str.eq_ignore_ascii_case("localhost") {
                LoopbackHost::Localhost
            } else {
                let ip: Ipv4Addr = host_str.parse().map_err(|_| "server URL host must be a loopback address")?;
                if !ip.is_loopback() {
                    return Err("server URL host is not a loopback address");
                }
                LoopbackHost::V4(ip)
            };
            (host, port_str)
        };

        if port_str.is_empty() || port_str.starts_with('0') || !port_str.bytes().all(|b| b.is_ascii_digit()) {
            return Err("server URL port is invalid");
        }
        let port: u16 = port_str.parse().map_err(|_| "server URL port is out of range")?;
        if port == 0 {
            return Err("server URL port must be non-zero");
        }

        Ok(Self { host, port })
    }

    #[cfg(test)]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Formats `http://<host>:<port><path_and_query>` (where `path_and_query` starts with `/`).
    pub fn endpoint(&self, path_and_query: &str) -> String {
        debug_assert!(path_and_query.starts_with('/'));
        format!("http://{}:{}{path_and_query}", self.host, self.port)
    }
}

impl fmt::Display for BaseUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "http://{}:{}", self.host, self.port)
    }
}

/// Parsed OpenCode `service.json` registration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registration {
    pub url: BaseUrl,
    pub password: Secret,
    pub pid: Option<u64>,
    pub version: Option<String>,
    pub id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistrationError {
    NotFound,
    TooLarge,
    Io,
    InvalidJson,
    InvalidField(&'static str),
}

impl RegistrationError {
    /// Plain user-facing explanation for malformed or unreadable `service.json` files (`None` when absent).
    pub fn reason(&self) -> Option<String> {
        match self {
            Self::NotFound => None,
            Self::TooLarge => Some("OpenCode's service.json file is too large to read.".into()),
            Self::Io => Some("Could not read OpenCode's service.json file.".into()),
            Self::InvalidJson => Some("OpenCode's service.json file is malformed.".into()),
            Self::InvalidField(why) => Some(format!("OpenCode's service.json is invalid ({why}).")),
        }
    }
}

/// Default OpenCode registration path:
/// `<XDG_STATE_HOME if not empty, else <home>/.local/state>/opencode/service.json`.
pub fn default_registration_path() -> Option<PathBuf> {
    let home = if cfg!(windows) {
        std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()).or_else(|| std::env::var_os("HOME"))
    } else {
        std::env::var_os("HOME")
    };
    registration_path_from(std::env::var_os("XDG_STATE_HOME").as_deref(), home.as_deref())
}

pub(crate) fn registration_path_from(xdg_state_home: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    let base = match xdg_state_home {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => PathBuf::from(home.filter(|v| !v.is_empty())?).join(".local").join("state"),
    };
    Some(base.join("opencode").join("service.json"))
}

pub(crate) fn read_registration_with(
    path: &Path,
    max_bytes: usize,
    attempts: usize,
    retry_delay: Duration,
) -> Result<Registration, RegistrationError> {
    read_registration_retrying(path, max_bytes, attempts, || {
        if !retry_delay.is_zero() {
            std::thread::sleep(retry_delay);
        }
    })
}

pub(super) fn read_registration_retrying(
    path: &Path,
    max_bytes: usize,
    attempts: usize,
    mut on_retry: impl FnMut(),
) -> Result<Registration, RegistrationError> {
    let attempts = attempts.max(1);
    let mut last_err = RegistrationError::Io;
    for attempt in 0..attempts {
        match read_registration_once(path, max_bytes) {
            Ok(reg) => return Ok(reg),
            Err(
                err @ (RegistrationError::NotFound | RegistrationError::TooLarge | RegistrationError::InvalidField(_)),
            ) => {
                return Err(err);
            }
            Err(err @ (RegistrationError::InvalidJson | RegistrationError::Io)) => {
                last_err = err;
                if attempt + 1 < attempts {
                    on_retry();
                }
            }
        }
    }
    Err(last_err)
}

fn read_registration_once(path: &Path, max_bytes: usize) -> Result<Registration, RegistrationError> {
    let file = File::open(path).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound => RegistrationError::NotFound,
        _ => RegistrationError::Io,
    })?;
    let mut buf = Vec::new();
    file.take(max_bytes as u64 + 1).read_to_end(&mut buf).map_err(|_| RegistrationError::Io)?;
    if buf.len() > max_bytes {
        wipe(&mut buf);
        return Err(RegistrationError::TooLarge);
    }
    let parsed = parse_registration_bytes(&buf);
    wipe(&mut buf);
    parsed
}

pub(crate) fn parse_registration_bytes(bytes: &[u8]) -> Result<Registration, RegistrationError> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| RegistrationError::InvalidJson)?;
    let obj = value.as_object().ok_or(RegistrationError::InvalidField("registration must be a JSON object"))?;

    let raw_url =
        obj.get("url").and_then(Value::as_str).ok_or(RegistrationError::InvalidField("registration is missing url"))?;
    let url = BaseUrl::parse(raw_url).map_err(RegistrationError::InvalidField)?;

    let password_str = obj
        .get("password")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or(RegistrationError::InvalidField("registration is missing password"))?;
    let password = Secret::new(password_str.to_owned());

    let pid = match obj.get("pid") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_u64().ok_or(RegistrationError::InvalidField("registration pid is invalid"))?),
    };
    let version = match obj.get("version") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let s = v.as_str().ok_or(RegistrationError::InvalidField("registration version is invalid"))?;
            (!s.is_empty()).then(|| s.to_owned())
        }
    };
    let id = match obj.get("id") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let s = v.as_str().ok_or(RegistrationError::InvalidField("registration id is invalid"))?;
            (!s.is_empty()).then(|| s.to_owned())
        }
    };

    Ok(Registration { url, password, pid, version, id })
}

/// Outcome of validating `/api/info` (and, when needed, `/api/session/active`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Compatibility {
    Supported { version: String, pid: Option<u64> },
    Unsupported { version: String, why: String },
}

/// The single place deciding whether a running OpenCode server is supported by native chat.
///
/// Known versions:
/// - `2.5.x` (the stable series, tested first)
/// - `0.0.0-dev-<n>` (development builds, verified for expected v2 response shapes)
///
/// Any other version is `Unsupported` unless its major version is `2` AND the server's answers
/// (`/api/info` and `/api/session/active`) match the expected OpenCode v2 shape.
pub fn check_compatibility(info: &Value, active: Option<&Value>) -> Compatibility {
    let Some(obj) = info.as_object() else {
        return Compatibility::Unsupported {
            version: "unknown".into(),
            why: "Server info response was not a JSON object.".into(),
        };
    };
    let Some(version) = obj.get("version").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
        return Compatibility::Unsupported {
            version: "unknown".into(),
            why: "Server info did not report a version.".into(),
        };
    };
    let pid = obj.get("pid").and_then(Value::as_u64);
    let info_shape_ok = pid.is_some()
        && obj.get("urls").and_then(Value::as_array).is_some()
        && obj.get("paths").and_then(Value::as_object).is_some();
    let active_shape_ok = active.is_some_and(|v| v.get("data").and_then(Value::as_object).is_some());

    if is_known_stable_2_5(version) {
        if info_shape_ok {
            Compatibility::Supported { version: version.to_owned(), pid }
        } else {
            Compatibility::Unsupported {
                version: version.to_owned(),
                why: "Server info did not have the expected OpenCode 2.5 shape.".into(),
            }
        }
    } else if is_known_dev(version) {
        if info_shape_ok && active_shape_ok {
            Compatibility::Supported { version: version.to_owned(), pid }
        } else {
            Compatibility::Unsupported {
                version: version.to_owned(),
                why: "Dev server answers did not match the expected OpenCode v2 shape.".into(),
            }
        }
    } else if is_major_2(version) {
        if info_shape_ok && active_shape_ok {
            Compatibility::Supported { version: version.to_owned(), pid }
        } else {
            Compatibility::Unsupported {
                version: version.to_owned(),
                why: format!("OpenCode {version} is untested and its answers did not match the expected shape."),
            }
        }
    } else {
        Compatibility::Unsupported {
            version: version.to_owned(),
            why: format!("OpenCode {version} is not supported by native chat."),
        }
    }
}

/// Whether `version` requires an extra `/api/session/active` shape check beyond `/api/info`.
pub fn needs_shape_probe(info: &Value) -> bool {
    let Some(version) = info.get("version").and_then(Value::as_str).map(str::trim) else {
        return false;
    };
    is_known_dev(version) || (is_major_2(version) && !is_known_stable_2_5(version))
}

fn is_known_stable_2_5(version: &str) -> bool {
    version.strip_prefix("2.5.").is_some_and(|patch| !patch.is_empty() && patch.bytes().all(|b| b.is_ascii_digit()))
}

fn is_known_dev(version: &str) -> bool {
    version.strip_prefix("0.0.0-dev-").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

fn is_major_2(version: &str) -> bool {
    let Some(rest) = version.strip_prefix("2.") else {
        return false;
    };
    let core = rest.split(['-', '+']).next().unwrap_or("");
    let Some((minor, patch)) = core.split_once('.') else {
        return false;
    };
    !minor.is_empty()
        && minor.bytes().all(|b| b.is_ascii_digit())
        && !patch.is_empty()
        && patch.bytes().all(|b| b.is_ascii_digit())
}

/// Starts the shared OpenCode service (`opencode service start`) without a console window,
/// using the same sanitized child environment as [`crate::opencode_tab::launch`].
///
/// The server it registers is noted as this process's own, unless the same one was registered
/// before the start, so that the quit can stop it ([`super::exit`]).
pub fn start_opencode_service() -> Result<(), String> {
    let program = opencode_cli::find_program().ok_or_else(|| "OpenCode is not installed.".to_owned())?;
    let cmd = start_service_command(&program);
    let path = default_registration_path();
    let before = path.as_deref().and_then(super::exit::read_identity);
    opencode_cli::run(cmd, &["service", "start"], START_TIMEOUT).map_err(|err| format_start_error(&err))?;
    let after = path.as_deref().and_then(super::exit::read_identity);
    super::exit::note_started(super::exit::started_identity(before, after));
    Ok(())
}

fn format_start_error(raw: &str) -> String {
    let clean = super::http::sanitize_bounded(raw, 240);
    if clean.is_empty() { "Could not start OpenCode's background server.".into() } else { clean }
}

pub(crate) fn start_service_command(program: &Path) -> std::process::Command {
    let mut spec = launch::shell(&std::env::temp_dir());
    spec.program = program.to_owned();
    spec.place = Place::Detached;
    // Match `opencode_tab::launch`: OpenCode gives PWD precedence over the process folder.
    spec.env_remove.push("PWD".into());
    crate::run::command_for(&spec, program)
}
