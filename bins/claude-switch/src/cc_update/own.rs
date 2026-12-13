//! Switch's private Claude Code. Only a verified release selected by active.json can run.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use mdshared_app::update::Version;
use serde_json::{Value, json};

use super::lookup;

pub const NO_SELF_UPDATE: (&str, &str) = ("DISABLE_AUTOUPDATER", "1");
pub const REINSTALL: &str =
    "To reinstall Switch's copy, enable the Claude Code startup update in Settings and restart Switch.";
pub const UNSUPPORTED: &str = "Switch's own Claude Code is unavailable on this platform.";
const RELEASES: &str = "https://downloads.claude.ai/claude-code-releases";
const MAX_MANIFEST: usize = 64 * 1024;
const MAX_BINARY: u64 = 1024 * 1024 * 1024;

#[cfg(not(test))]
const PROGRAM: &str = super::install::PROGRAM;
#[cfg(test)]
const PROGRAM: &str = if cfg!(windows) { "claude.cmd" } else { "claude" };

pub type Download = Arc<dyn Fn(&Version, &Path, &dyn Fn() -> bool) -> Result<(), String> + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Own {
    pub home: PathBuf,
}

#[derive(Clone)]
pub struct Release {
    folder: String,
    pub version: Version,
}

#[derive(Clone, Default)]
pub struct Snapshot {
    bytes: Option<Vec<u8>>,
    pub current: Option<Release>,
    previous: Option<Release>,
}

impl Own {
    pub fn at(roots: &claude_switch_core::Roots) -> Self {
        Self { home: roots.config_file().with_file_name("claude-code") }
    }

    pub fn versions(&self) -> PathBuf {
        self.home.join("versions")
    }

    fn active(&self) -> PathBuf {
        self.home.join("active.json")
    }

    pub fn program(&self, release: &Release) -> PathBuf {
        self.versions().join(&release.folder).join(PROGRAM)
    }

    pub fn snapshot(&self) -> io::Result<Snapshot> {
        match local_dir(&self.home, false) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Snapshot::default()),
            Err(e) => return Err(e),
        }
        let active = self.active();
        match fs::symlink_metadata(&active) {
            Ok(meta) if meta.is_file() && !is_link(&meta) => {}
            Ok(_) => return Err(io::Error::other("expected a local active release record")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Snapshot::default()),
            Err(e) => return Err(e),
        }
        let bytes = match claude_switch_core::read_bounded(&active, MAX_MANIFEST) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Snapshot::default()),
            Err(e) => return Err(e),
        };
        let doc = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
        let current = Release::parse(&doc["current"]);
        let previous = Release::parse(&doc["previous"])
            .filter(|prev| current.as_ref().is_none_or(|cur| cur.folder != prev.folder));
        Ok(Snapshot { bytes: Some(bytes), current, previous })
    }

    pub fn stage(&self) -> io::Result<tempfile::TempDir> {
        if let Some(parent) = self.home.parent() {
            fs::create_dir_all(parent)?;
        }
        local_dir(&self.home, true)?;
        let versions = self.versions();
        local_dir(&versions, true)?;
        tempfile::Builder::new().prefix("release-").tempdir_in(versions)
    }

    pub fn staged_program(stage: &tempfile::TempDir) -> PathBuf {
        stage.path().join(PROGRAM)
    }

    pub fn publish(
        &self,
        before: &Snapshot,
        good_current: bool,
        stage: tempfile::TempDir,
        version: &Version,
    ) -> Result<(), String> {
        let folder = stage.path().file_name().and_then(|name| name.to_str()).ok_or("invalid release folder")?;
        let previous = if good_current { before.current.as_ref() } else { before.previous.as_ref() };
        let next = json!({
            "current": {"folder": folder, "version": version.to_string()},
            "previous": previous.map(|r| json!({"folder": r.folder, "version": r.version.to_string()})),
        });
        // The rename is the only publication step. On failure the stage is dropped and the
        // descriptor still names the same current and previous releases.
        claude_switch_core::replace_if_unchanged(&self.active(), before.bytes.as_deref(), next.to_string().as_bytes())
            .map_err(|e| format!("Switch's copy could not be activated ({e})"))?;
        let _ = stage.keep();
        for old in [&before.current, &before.previous].into_iter().flatten() {
            if previous.is_none_or(|kept| kept.folder != old.folder) {
                let program = self.program(old);
                if let Some(dir) = program.parent()
                    && local_dir(dir, false).is_ok()
                {
                    let _ = fs::remove_file(&program);
                    let _ = fs::remove_dir(dir);
                }
            }
        }
        Ok(())
    }

    pub fn checked_path(&self, release: &Release) -> Result<PathBuf, String> {
        let program = self.program(release);
        for dir in [&self.home, &self.versions(), program.parent().expect("release directory")] {
            local_dir(dir, false).map_err(|e| format!("Switch's Claude Code folder could not be opened ({e})"))?;
        }
        Ok(program)
    }

    fn launch_program(&self) -> Result<PathBuf, String> {
        let snapshot = self.snapshot().map_err(|e| format!("Switch's copy could not be read ({e})"))?;
        let release = snapshot.current.ok_or("Switch's checked Claude Code is missing")?;
        let program = self.checked_path(&release)?;
        verify_version(&program, &release.version, lookup::VERSION_LIMIT)?;
        Ok(program)
    }
}

impl Release {
    fn parse(value: &Value) -> Option<Self> {
        let folder = value["folder"].as_str()?;
        let id = folder.strip_prefix("release-")?;
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        Some(Self { folder: folder.into(), version: value["version"].as_str()?.parse().ok()? })
    }
}

fn local_dir(path: &Path, create: bool) -> io::Result<()> {
    if create {
        match fs::create_dir(path) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() && !is_link(&meta) { Ok(()) } else { Err(io::Error::other("expected a local directory")) }
}

fn is_link(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        const REPARSE_POINT: u32 = 0x400;
        meta.file_attributes() & REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    meta.is_symlink()
}

pub fn verify_version(program: &Path, expected: &Version, limit: Duration) -> Result<Version, String> {
    let meta = fs::symlink_metadata(program).map_err(|e| format!("Switch's Claude Code could not be opened ({e})"))?;
    if !meta.is_file() || is_link(&meta) {
        return Err("Switch's Claude Code is not a regular file".into());
    }
    let actual = lookup::read_own_version(program, limit)?;
    if &actual != expected {
        return Err(format!("Switch's Claude Code reported {actual}, expected {expected}"));
    }
    Ok(actual)
}

pub fn platform() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH, cfg!(target_env = "musl")) {
        ("windows", "x86_64", _) => Some("win32-x64"),
        ("windows", "aarch64", _) => Some("win32-arm64"),
        ("macos", "x86_64", _) => Some("darwin-x64"),
        ("macos", "aarch64", _) => Some("darwin-arm64"),
        ("linux", "x86_64", false) => Some("linux-x64"),
        ("linux", "aarch64", false) => Some("linux-arm64"),
        ("linux", "x86_64", true) => Some("linux-x64-musl"),
        ("linux", "aarch64", true) => Some("linux-arm64-musl"),
        _ => None,
    }
}

pub fn download(version: &Version, path: &Path, cancelled: &dyn Fn() -> bool) -> Result<(), String> {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

    let platform = platform().ok_or(UNSUPPORTED.trim_end_matches('.'))?;
    // Use the same ring provider as usage_fetch, which also builds without aws-lc.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = TlsConfig::builder()
        .provider(TlsProvider::Rustls)
        .root_certs(RootCerts::PlatformVerifier)
        .unversioned_rustls_crypto_provider(provider)
        .build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(tls)
        .https_only(true)
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_per_read(Some(Duration::from_secs(15)))
        .timeout_global(Some(Duration::from_secs(600)))
        .user_agent("claude-switch")
        .build()
        .into();
    let base = format!("{RELEASES}/{version}");
    let mut manifest =
        agent.get(format!("{base}/manifest.json")).call().map_err(|e| format!("release manifest: {e}"))?;
    let body = manifest.body_mut().with_config().limit(MAX_MANIFEST as u64).read_to_vec().map_err(|e| e.to_string())?;
    let (checksum, size) = manifest_asset(&body, version, platform)?;
    if cancelled() {
        return Err("the download was cancelled".into());
    }
    let mut asset = agent
        .get(format!("{base}/{platform}/{}", super::install::PROGRAM))
        .call()
        .map_err(|e| format!("release download: {e}"))?;
    let mut reader = asset.body_mut().as_reader();
    let mut file = File::options().write(true).create_new(true).open(path).map_err(|e| e.to_string())?;
    verified_copy(&mut reader, &mut file, size, &checksum, cancelled)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(fs::Permissions::from_mode(0o700)).map_err(|e| e.to_string())?;
    }
    file.sync_all().map_err(|e| e.to_string())
}

fn manifest_asset(body: &[u8], version: &Version, platform: &str) -> Result<(String, u64), String> {
    let doc: Value = serde_json::from_slice(body).map_err(|e| format!("invalid release manifest ({e})"))?;
    if doc["version"].as_str() != Some(&version.to_string()) {
        return Err("the release manifest names a different version".into());
    }
    let asset = &doc["platforms"][platform];
    if asset["binary"].as_str() != Some(super::install::PROGRAM) {
        return Err(format!("no recognized executable for {platform} in the release manifest"));
    }
    let checksum = asset["checksum"]
        .as_str()
        .filter(|sum| sum.len() == 64 && sum.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| format!("no valid SHA-256 for {platform} in the release manifest"))?;
    let size = asset["size"]
        .as_u64()
        .filter(|size| (1..=MAX_BINARY).contains(size))
        .ok_or_else(|| format!("no valid download size for {platform} in the release manifest"))?;
    Ok((checksum.to_ascii_lowercase(), size))
}

fn verified_copy(
    reader: &mut impl Read,
    writer: &mut impl Write,
    size: u64,
    checksum: &str,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = [0; 64 * 1024];
    let mut total = 0;
    loop {
        if cancelled() {
            return Err("the download was cancelled".into());
        }
        let len = reader.read(&mut buffer).map_err(|e| e.to_string())?;
        if len == 0 {
            break;
        }
        total += len as u64;
        if total > size {
            return Err("the download exceeded the release manifest size".into());
        }
        let bytes = &buffer[..len];
        digest.update(bytes);
        writer.write_all(bytes).map_err(|e| e.to_string())?;
    }
    let hash: String = digest.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect();
    if total != size || hash != checksum {
        return Err("the download did not match the release manifest's size or SHA-256".into());
    }
    Ok(())
}

#[cfg(not(test))]
static SELECTION: std::sync::RwLock<Option<(Own, bool)>> = std::sync::RwLock::new(None);

#[cfg(test)]
thread_local! {
    static SELECTION: std::cell::RefCell<Option<(Own, bool)>> = const { std::cell::RefCell::new(None) };
}

pub fn follow(own: Option<Own>, enabled: bool) {
    let selection = own.map(|own| (own, enabled));
    #[cfg(not(test))]
    {
        *SELECTION.write().unwrap_or_else(|e| e.into_inner()) = selection;
    }
    #[cfg(test)]
    SELECTION.with(|value| *value.borrow_mut() = selection);
}

fn selection() -> Option<(Own, bool)> {
    #[cfg(not(test))]
    return SELECTION.read().unwrap_or_else(|e| e.into_inner()).clone();
    #[cfg(test)]
    SELECTION.with(|value| value.borrow().clone())
}

#[cfg(test)]
pub fn in_use() -> Option<Own> {
    selection().and_then(|(own, enabled)| enabled.then_some(own))
}

/// Some(Err) means the launch must stop. None leaves other programs to their usual resolver.
pub fn program_for(program: &Path) -> Option<io::Result<PathBuf>> {
    let (own, enabled) = selection()?;
    (enabled && crate::term::is_claude_program(program) || owns_path(&own, program)).then(|| {
        platform().ok_or_else(|| io::Error::other(UNSUPPORTED))?;
        own.launch_program().map_err(|why| io::Error::other(format!("{why}. {REINSTALL}")))
    })
}

fn owns_path(own: &Own, program: &Path) -> bool {
    program
        .strip_prefix(own.versions())
        .ok()
        .is_some_and(|p| p.components().count() == 2 && p.file_name().is_some_and(|name| name == PROGRAM))
}

pub fn is_own(program: &Path) -> bool {
    selection().is_some_and(|(own, _)| owns_path(&own, program))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_the_manifest_size_and_digest_before_the_binary_can_run() {
        let version: Version = "2.1.340".parse().unwrap();
        let checksum = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let manifest = json!({
            "version": "2.1.340",
            "platforms": {"test": {"binary": super::super::install::PROGRAM, "checksum": checksum, "size": 3}},
        });
        let (checksum, size) = manifest_asset(manifest.to_string().as_bytes(), &version, "test").unwrap();
        let mut staged = Vec::new();
        verified_copy(&mut &b"abc"[..], &mut staged, size, &checksum, &|| false).unwrap();
        assert_eq!(staged, b"abc");
        for body in [b"abd".as_slice(), b"ab", b"abcd"] {
            assert!(verified_copy(&mut &body[..], &mut Vec::new(), size, &checksum, &|| false).is_err());
        }
        assert!(manifest_asset(manifest.to_string().as_bytes(), &"2.1.339".parse().unwrap(), "test").is_err());
    }

    #[test]
    fn a_stale_publication_cannot_replace_another_install() {
        let dir = crate::testing::Scratch::created("cs-cc-stale");
        let own = Own { home: dir.join("own") };
        let before = own.snapshot().unwrap();
        let winner = own.stage().unwrap();
        let loser = own.stage().unwrap();
        let first = Own::staged_program(&winner);
        let second = Own::staged_program(&loser);
        fs::write(&first, b"current").unwrap();
        fs::write(&second, b"discard").unwrap();
        own.publish(&before, false, winner, &"2.1.340".parse().unwrap()).unwrap();
        assert!(own.publish(&before, false, loser, &"2.1.339".parse().unwrap()).is_err());
        assert_eq!(own.program(&own.snapshot().unwrap().current.unwrap()), first);
        assert_eq!(fs::read(first).unwrap(), b"current");
        assert!(!second.exists());
    }
}
