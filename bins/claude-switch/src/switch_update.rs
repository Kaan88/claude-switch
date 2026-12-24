//! Claude Switch's update check, background installation, and restart offer.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use claude_switch_core::config::{UpdatePrefs, file_at, is_address};
use mdshared_app::job::Job;
use mdshared_app::relaunch;
use mdshared_app::update::{Download, MAX_MANIFEST_BYTES, Platform, UpdateManifest, Version, newer};
use mdshared_app::updater::{self, App, Fetch, Files, Guarded, InstallError, Offer};

use crate::cc_update::Notice;
use crate::state::AppState;

const FILE: &str = "claude-switch-update.txt";
/// The installed executable on Windows.
#[cfg(any(windows, all(test, target_arch = "x86_64")))]
const EXE: &str = "claude-switch.exe";
/// The release asset this platform updates from: the executable on Windows, on Linux the AppImage
/// `tools/package-appimage.sh` packs (the toolkit replaces the running `$APPIMAGE` with it), on
/// macOS the zip of the `.app` bundle `tools/package-macos.sh` packs, one per processor (the
/// toolkit unpacks it and swaps the running bundle).
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
const ASSET: &str = "claude-switch.exe";
#[cfg(target_os = "linux")]
const ASSET: &str = "claude-switch-x86_64.AppImage";
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const ASSET: &str = "claude-switch-macos-aarch64.zip";
#[cfg(all(target_os = "macos", not(target_arch = "aarch64")))]
const ASSET: &str = "claude-switch-macos-x86_64.zip";
const MAX_EXE_BYTES: usize = 128 * 1024 * 1024;
const CHECK_TIMEOUT: Duration = Duration::from_secs(5);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10 * 60);
pub const RESTART: u32 = 0x4700_0002;
pub const RESTART_LABEL: &str = "Restart to update";

#[cfg(windows)]
const UNINSTALL: &str =
    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\{4F2C369B-84AF-4A46-AE8B-D22103025F78}_is1";

const APP: App = App {
    name: "Claude Switch",
    version: env!("CARGO_PKG_VERSION"),
    // The check reads the manifest address from settings.
    manifest_url: "",
    manifest_env: "",
    engine: None,
    extras: &[],
    uninstall_key: None,
};

fn fetch(url: &str, cap: usize, timeout: Duration) -> Result<Vec<u8>, String> {
    mdshared_fetch::fetch_file("claude-switch", url, cap, timeout)
}

fn check(base: &str, current: &Version, fetch: Fetch<'_>) -> Result<Option<Offer>, String> {
    if !is_address(base) {
        return Err("Claude Switch updates need an HTTPS address.".into());
    }
    let bytes = fetch(&file_at(base, FILE), MAX_MANIFEST_BYTES, CHECK_TIMEOUT)
        .map_err(|why| format!("Could not download the update list ({why})."))?;
    let Some(platform) = Platform::current() else {
        return Ok(None);
    };
    let manifest = UpdateManifest::parse(&bytes).map_err(|why| format!("Invalid update list ({why})."))?;
    let Some(asset) = newer(current, &manifest, platform) else {
        return Ok(None);
    };
    // A mirror can provide the manifest. The executable must come from the matching GitHub release.
    let url = format!("https://github.com/Kaan88/claude-switch/releases/download/v{}/{ASSET}", manifest.version);
    if asset.name != ASSET || asset.url != url {
        return Err("The update list names an unexpected app download.".into());
    }
    if manifest.version.is_prerelease() && !current.is_prerelease() {
        return Ok(None);
    }
    let size = asset.size();
    if !matches!(size, Some(size) if size <= MAX_EXE_BYTES as u64) {
        return Err("The update list has no valid download size.".into());
    }
    Ok(Some(Offer {
        version: manifest.version,
        notes: manifest.notes,
        app: Download::new(url, asset.sha256).with_size(size),
        engine: None,
        extras: Vec::new(),
    }))
}

/// Whether the automatic check reads `base` at all: an https address (a folder cannot serve
/// the app's manifest, so checking it would only fail at every start).
fn quietly_checkable(base: &str) -> bool {
    base.get(..8).is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"))
}

fn may_check(automatic: bool, enabled: bool, second_window: bool) -> bool {
    !second_window && (!automatic || updater::check_due(enabled, true, 0, 0))
}

fn source_is_current(updates: &UpdatePrefs, second: bool, automatic: bool, base: &str) -> bool {
    may_check(automatic, updates.app, second) && updates.base == base
}

/// This process's installation, noted at the start: the executable's paths, the toolkit's
/// guarded updater session (CS19, 2026-12-06) and the file's identity for the check's own early
/// word. The session takes the installation's permanent lock (`claude-switch.exe.lck`) for every
/// write, so a second Switch process, or a second install in this one, cannot stage over the
/// first, and it checks the identity under that lock before staging and again before the swap:
/// an older process never installs over a newer file. On Linux the toolkit's AppImage install
/// does the same with its `.lck` and `.lku` claim beside the image, verifying the running image
/// again before the swap (mdshared-app `docs/LINUX.md`).
struct Installation {
    files: Files,
    session: Guarded,
    original: same_file::Handle,
}

impl Installation {
    /// `Ok(None)` for a copy that is not a release installation; `Err` with the reason when it
    /// is one that could not be opened for updating (the reason is shown, not swallowed). On
    /// Linux a release installation is an AppImage the toolkit verified as the one this process
    /// runs from, in a folder this account can write to; a bare binary is not one.
    fn identify() -> Result<Option<Self>, String> {
        let Some(files) = updater::installed_files(&APP) else {
            // An AppImage the toolkit would not update (a folder this account cannot write to,
            // or a launch it cannot verify) says so instead of "not a release copy".
            #[cfg(target_os = "linux")]
            if mdshared_app::appimage::path().is_some() {
                return Err(NOT_IN_PLACE.into());
            }
            // A bundle opened where it was downloaded, from its disk image, or in a folder this
            // account cannot write to says what to do instead.
            #[cfg(target_os = "macos")]
            if let Some(blocker) = mdshared_app::bundle::running_blocker() {
                return Err(bundle_not_in_place(blocker));
            }
            return Ok(None);
        };
        if !cfg!(any(windows, target_os = "linux", target_os = "macos")) {
            return Ok(None);
        }
        Self::of(files).map(Some)
    }

    fn of(files: Files) -> Result<Self, String> {
        let original = same_file::Handle::from_path(&files.app)
            .map_err(|e| format!("Claude Switch could not open its own executable to update it: {e}"))?;
        // The toolkit records no version (APP has no uninstall key): `record_version` does,
        // only where the installer's entry names this executable.
        let session = Guarded::new(APP, files.clone())
            .map_err(|e| format!("Claude Switch could not prepare its installation for updates: {e}"))?;
        Ok(Self { files, session, original })
    }

    /// The executable is still the one this process started from: only for the check's early
    /// word; the install itself relies on the session's check under the lock.
    fn unchanged(&self) -> bool {
        same_file::Handle::from_path(&self.files.app).is_ok_and(|current| current == self.original)
    }
}

/// What another Switch installing at the same time leaves this one with: nothing to remember.
const BUSY: &str = "Another Claude Switch is installing an update. Try again later.";
/// What an installation this account cannot lock (or write) needs.
const INSTALLER: &str = "Run the Claude Switch installer to update this installation.";

/// Why an AppImage cannot update in place (`Installation::identify`).
#[cfg(target_os = "linux")]
const NOT_IN_PLACE: &str =
    "This AppImage cannot update itself: keep it in a folder you can write to and start it from there.";

/// Why a macOS bundle cannot update where it is (`Installation::identify`).
#[cfg(target_os = "macos")]
fn bundle_not_in_place(blocker: mdshared_app::bundle::Blocker) -> String {
    use mdshared_app::bundle::Blocker;
    match blocker {
        Blocker::Translocated | Blocker::ReadOnlyVolume => {
            "Claude Switch can update itself once it is moved to the Applications folder and opened from there.".into()
        }
        _ => "Claude Switch cannot update itself: the folder it is in cannot be written to.".into(),
    }
}

/// What a volume that cannot replace an app bundle in one step needs (macOS only; the check is
/// [`cannot_exchange_bundles`]).
#[cfg(target_os = "macos")]
const NO_EXCHANGE: &str = "Could not install the update: the disk Claude Switch is on cannot replace apps in one \
                           step. Move Claude Switch to the Applications folder on your startup disk, then try again.";

/// The toolkit's refusal for a volume that cannot exchange application bundles atomically. Not
/// platform-gated so the prefix match is tested everywhere.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn cannot_exchange_bundles(why: &str) -> bool {
    why.starts_with("this volume cannot exchange application bundles atomically")
}

/// The words for a refused or failed install. `CHANGED` and `BUSY` are not failures of the version.
fn install_error(error: InstallError) -> String {
    // Outside Windows the toolkit says every refusal as `Failed`; its AppImage install's two that
    // are no fault of the version (mdshared-app updater.rs at the pinned rev) read as on Windows.
    #[cfg(target_os = "linux")]
    let error = match error {
        InstallError::Failed(why) if why == "the running AppImage no longer identifies this installation" => {
            InstallError::InstallationChanged
        }
        InstallError::Failed(why) if why.starts_with("cannot lock the installed AppImage for updating") => {
            InstallError::Busy
        }
        other => other,
    };
    // On macOS the toolkit refuses a volume that cannot swap a bundle in one step (mdshared-app
    // bundle/macos.rs at the pinned rev) as `Failed`; the user can act on it, so say how.
    #[cfg(target_os = "macos")]
    if let InstallError::Failed(why) = &error
        && cannot_exchange_bundles(why)
    {
        return NO_EXCHANGE.into();
    }
    match error {
        InstallError::InstallationChanged => CHANGED.into(),
        InstallError::Busy => BUSY.into(),
        InstallError::InstallerRequired => INSTALLER.into(),
        InstallError::Failed(why) => format!("Could not install the update ({why})."),
        other => format!("Could not install the update ({other})."),
    }
}

fn install(offer: &Offer, session: &Guarded, bytes: Vec<u8>) -> Result<(), InstallError> {
    // The toolkit checks the size and hash, writes the verified .new file under the lock,
    // checks the executable again, swaps it in, and removes an incomplete stage on failure. The
    // HTTP body has no on-disk partial.
    let body = std::cell::Cell::new(Some(bytes));
    session.install(offer, &|_, _, _| body.take().ok_or_else(|| "Missing download.".into()))
}

#[cfg(windows)]
fn record_version(files: &Files, version: &Version) {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<_>>();
    let mut path = vec![0u16; 32_768];
    let mut bytes = (path.len() * size_of::<u16>()) as u32;
    // SAFETY: NUL-terminated key/value names and a writable buffer of the supplied byte size.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(&UNINSTALL["HKCU\\".len()..]).as_ptr(),
            wide("InstallLocation").as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            path.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status == 0
        && let Some(end) = path.iter().position(|&c| c == 0)
        && end > 0
    {
        let dir = PathBuf::from(std::ffi::OsString::from_wide(&path[..end]));
        if dir.is_absolute() && same_file::is_same_file(dir.join(EXE), &files.app).unwrap_or(false) {
            updater::record_version(&App { uninstall_key: Some(UNINSTALL), ..APP }, version);
            record_major_minor(version);
        }
    }
}

/// Inno's `MajorVersion` and `MinorVersion` (and the standard `VersionMajor` and `VersionMinor`)
/// beside `DisplayVersion` (the toolkit writes only that one): each updated where the installer
/// wrote it, never added.
#[cfg(windows)]
fn record_major_minor(version: &Version) {
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_DWORD, RRF_RT_REG_DWORD, RegGetValueW, RegSetKeyValueW,
    };
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<_>>();
    let key = wide(&UNINSTALL["HKCU\\".len()..]);
    let pairs = [
        ("MajorVersion", version.major),
        ("MinorVersion", version.minor),
        ("VersionMajor", version.major),
        ("VersionMinor", version.minor),
    ];
    for (name, number) in pairs {
        let Ok(number) = u32::try_from(number) else { continue };
        let name = wide(name);
        let mut old = 0u32;
        let mut size = size_of::<u32>() as u32;
        // SAFETY: NUL-terminated names, a DWORD buffer of the given size.
        let there = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&raw mut old).cast(),
                &mut size,
            )
        } == 0;
        if there && old != number {
            // SAFETY: as above; the data is one DWORD.
            unsafe {
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    key.as_ptr(),
                    name.as_ptr(),
                    REG_DWORD,
                    (&raw const number).cast(),
                    size_of::<u32>() as u32,
                )
            };
        }
    }
}

#[cfg(not(windows))]
fn record_version(_: &Files, _: &Version) {}

/// The program to name in a command that may run after this process has ended (a hook in a
/// settings file other tabs read): inside an AppImage the executable lives only while this
/// process's image is mounted, so the verified AppImage itself; else this executable.
pub(crate) fn lasting_program() -> std::io::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    if let Some(files) = updater::installed_files(&APP) {
        return Ok(files.app);
    }
    std::env::current_exe()
}

/// The command that starts the updated executable: the toolkit's restart, with the look the
/// command line forced on this window (`--theme`) carried over.
pub(crate) fn restart_command(target: &std::path::Path, forced_dark: Option<bool>) -> std::process::Command {
    let mut command = relaunch::command(target);
    if let Some(dark) = forced_dark {
        command.args(["--theme", if dark { "dark" } else { "light" }]);
    }
    command
}

/// Beside Switch's settings: the version whose install failed last, why and when, so the next
/// automatic checks do not download it and fail the same way again.
/// What the Settings row says of an http address at the start (only https is read).
const HTTP_BASE: &str = "Claude Switch updates are read only from an https address.";

const FAILED_FILE: &str = "claude-switch-update-failed.json";
/// How long an automatic check leaves a version whose install failed alone.
const RETRY_AFTER: Duration = Duration::from_secs(24 * 60 * 60);
/// Why an install stopped because the executable is no longer the one this window started from:
/// nothing to remember (the next start runs the new file).
const CHANGED: &str = "The executable changed. Reopen Claude Switch and try again.";

#[derive(Clone, Debug, PartialEq, Eq)]
struct Failed {
    version: Version,
    why: String,
    at_ms: u64,
}

impl Failed {
    fn read(path: &std::path::Path) -> Option<Failed> {
        let bytes = claude_switch_core::read_bounded(path, 16 * 1024).ok()?;
        let v: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        Some(Failed {
            version: v["version"].as_str()?.parse().ok()?,
            why: v["why"].as_str()?.chars().take(500).collect(),
            at_ms: v["atMs"].as_u64()?,
        })
    }

    fn write(&self, path: &std::path::Path) -> Result<(), String> {
        let value = serde_json::json!({ "version": self.version.to_string(), "why": self.why, "atMs": self.at_ms });
        let bytes = serde_json::to_vec_pretty(&value).map_err(|e| e.to_string())?;
        claude_switch_core::write_app_file(path, &bytes).map_err(|e| e.to_string())
    }

    /// Whether an automatic check leaves `offered` alone: the same version failed less than
    /// [`RETRY_AFTER`] ago (a time in the future, a clock set back, counts as long ago).
    fn holds(&self, offered: &Version, now_ms: u64) -> bool {
        self.version == *offered && now_ms >= self.at_ms && now_ms - self.at_ms < RETRY_AFTER.as_millis() as u64
    }

    /// What Settings and About say while the version is left alone.
    fn told(&self) -> String {
        format!("{} {}", self.why.trim_end(), retry_note(&self.version))
    }
}

fn retry_note(version: &Version) -> String {
    format!(
        "Claude Switch tries version {version} again a day after that, or takes a newer one; Check for updates tries \
         now."
    )
}

#[derive(Default)]
pub struct SwitchUpdate {
    installation: Option<Arc<Installation>>,
    /// Why a release installation could not be opened for updating, when that was the case.
    unavailable: Option<String>,
    phase: Phase,
    pub(crate) restarting: bool,
    pub(crate) feedback: Option<String>,
    /// Where a failed install is remembered ([`FAILED_FILE`]); none in the demo.
    failed_file: Option<PathBuf>,
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    Checking {
        startup: bool,
        base: String,
        job: Job<Result<Option<Offer>, String>>,
    },
    Downloading {
        startup: bool,
        base: String,
        offer: Offer,
        job: Job<Result<Vec<u8>, String>>,
    },
    Applying {
        offer: Offer,
        job: Job<Result<(), String>>,
    },
    Ready {
        target: PathBuf,
    },
}

impl SwitchUpdate {
    pub fn holds_start(&self) -> bool {
        matches!(self.phase, Phase::Checking { startup: true, .. })
    }

    pub fn applying(&self) -> bool {
        matches!(self.phase, Phase::Applying { .. })
    }

    pub fn label(&self) -> &'static str {
        match self.phase {
            Phase::Idle => updater::CHECK,
            Phase::Checking { .. } => "Checking…",
            Phase::Downloading { .. } | Phase::Applying { .. } => "Preparing update…",
            Phase::Ready { .. } => RESTART_LABEL,
        }
    }

    pub fn ready_target(&self) -> Option<&std::path::Path> {
        match &self.phase {
            Phase::Ready { target, .. } => Some(target),
            _ => None,
        }
    }
}

/// What in a tab the restart would end, said as the whole notice ([`AppState::restart_busy`]).
/// A Claude tab holds it while anything in it runs or is on its way, its background work too (a
/// dev server, a subagent, a worker job): the same test as a tab going to sleep
/// (`goal::unrest_for_memory`, not strict: a draft is saved). Any other tab whose program runs
/// (a shell, OpenCode, split panes) holds it as well: Switch cannot tell its prompt from work.
fn tab_working_inner(
    tab: &crate::tabs::Tab,
    native: Option<crate::native_chat_tab::work::NativeWork>,
    now: std::time::Instant,
) -> Option<String> {
    if let Some(native) = native {
        if native.any() {
            return Some(format!(
                "Tab \"{}\" has {}, which the restart would end. {WHEN_DONE}",
                tab.title(),
                native.restart_summary()
            ));
        }
        let work = tab.opencode_work();
        if work.any() {
            return Some(format!("Tab \"{}\" has {}. {WHEN_DONE}", tab.title(), work.native_restart_summary()));
        }
        return tab.any_running().then(|| {
            format!(
                "Tab \"{}\" runs a program of its own, which the restart would end. Close the tab, then restart to update.",
                tab.title()
            )
        });
    }
    let work = tab.opencode_work();
    if work.any() {
        let hint = if work.answers {
            " Use Review unfinished work in the tab menu to check answers or rejection reasons before restarting."
        } else {
            ""
        };
        return Some(format!("Tab \"{}\" has unfinished OpenCode work.{hint}", tab.title()));
    }
    if !tab.any_running() {
        return None;
    }
    let claude = tab.pane.is_some() && tab.panes.extra.is_empty() && tab.opencode.is_none();
    if claude {
        // Without a verified transcript the sleep test cannot read the session ("the transcript
        // is not read" would hold for ever; review 3). Such a tab holds only for what it can
        // still have: background work carried over a `/clear` (or any), or a resumed session not
        // verified yet, whose turn may run. A new tab, or a `/clear` with nothing sent and
        // nothing in the background, has nothing to lose (review 4).
        let pane = tab.pane.as_ref()?;
        let written = pane.verified_transcript().is_some_and(std::path::Path::is_file);
        if !written {
            if let Some(why) = crate::view::chat::goal::background_hold(pane) {
                return Some(format!("Tab \"{}\": {why}. {WHEN_DONE}", tab.title()));
            }
            let resuming = tab.last_verified.is_none() && tab.resume_id.is_some();
            if resuming {
                return Some(format!("Tab \"{}\": its session is still being resumed. {WHEN_DONE}", tab.title()));
            }
            return None;
        }
        let why = crate::view::chat::goal::unrest_for_memory(tab, now, false)?;
        return Some(format!("Tab \"{}\": {why}. {WHEN_DONE}", tab.title()));
    }
    Some(format!(
        "Tab \"{}\" runs a program of its own, which the restart would end. Close the tab, then restart to update.",
        tab.title()
    ))
}

#[cfg(all(test, target_os = "windows", target_arch = "x86_64"))]
fn tab_working(tab: &crate::tabs::Tab, now: std::time::Instant) -> Option<String> {
    tab_working_inner(tab, None, now)
}

const WHEN_DONE: &str = "Restart to update when it is done.";

fn restart_blocker(second_window: bool, busy: Option<String>, save_blocked: bool) -> Result<(), String> {
    if second_window {
        Err("Use the main Claude Switch window.".into())
    } else if let Some(why) = busy {
        Err(why)
    } else if save_blocked {
        Err("Claude Switch needs to be able to save your tabs and layout before restarting.".into())
    } else {
        Ok(())
    }
}

impl AppState {
    /// Only the window that holds the handover pipe may replace this executable. Every real window
    /// notes its executable at the start, so a second window that takes over later (its first
    /// window closed) can check on demand, and sees a file replaced meanwhile as changed.
    pub(crate) fn start_switch_update(&mut self) {
        if let crate::source::Source::Real(roots) = &self.source {
            self.switch_update.failed_file = Some(roots.config_file().with_file_name(FAILED_FILE));
            match Installation::identify() {
                Ok(installation) => self.switch_update.installation = installation.map(Arc::new),
                Err(why) => {
                    self.switch_update.installation = None;
                    self.switch_update.unavailable = Some(why);
                }
            }
        }
        self.check_switch_update(true);
    }

    pub(crate) fn switch_update_action(&mut self, now: Instant) {
        if self.switch_update.ready_target().is_some() {
            match self.switch_restart_allowed() {
                Ok(()) => {
                    self.switch_update.restarting = true;
                    self.quit = true;
                }
                Err(why) => {
                    self.switch_update.feedback = Some(why.clone());
                    if self.dialog.is_none() {
                        self.toast(why, now);
                    }
                }
            }
        } else {
            self.check_switch_update(false);
        }
    }

    /// What keeps the restart from happening now, said as the thing to wait for.
    ///
    /// A Claude tab holds it only while its turn runs (an idle one at its prompt is reopened
    /// after the restart); a JSON tab while its session is not at rest; any other tab while its
    /// program runs (release review of 0.1.17, 5).
    fn restart_busy(&self) -> Option<String> {
        let now = std::time::Instant::now();
        if let Some(why) = self
            .tabs
            .list
            .iter()
            .find_map(|t| tab_working_inner(t, t.native.is_some().then(|| self.native_work(t)), now))
        {
            return Some(why);
        }
        let why = if self.restore.restoring() {
            "Your tabs are still opening."
        } else if self.cc_update.changes_program() {
            "Claude Code is being updated."
        } else if self.cc_update.holds() {
            if self.cc_update.looking() {
                "Claude Code is still being checked."
            } else {
                "Close this dialog first; a Claude Code update is waiting."
            }
        } else if self.desktop_job.is_some() {
            "The desktop app is still starting."
        } else if self.naming_job.is_some() {
            "A name is still being suggested."
        } else if self.meaning.running() {
            "Sessions are still being summarized for search by meaning (Cancel it in the sessions list)."
        } else if self.branch_jobs != 0 {
            "A branch is still being made."
        } else if !self.codex_openings.is_empty() {
            "A Codex tab is still starting."
        } else if self.opencode.job_pending() {
            "OpenCode is still being checked."
        } else if self.native_page.saves_key() {
            "An API key is still being saved."
        } else if self.mcp_servers.changing() {
            "An MCP server is still being changed."
        } else if self.duplicates.changing() {
            "A duplicate hide or restore is still running."
        } else if self.housekeeping_work.is_some() {
            "Housekeeping is still moving something to the Recycle Bin."
        } else if self.workers.cancel_pending() {
            "A worker is still being stopped."
        } else if let Some(why) = self.handover_restart_blocker() {
            why
        } else if !self.compact.retiring.is_empty() {
            "A handover is still finishing its background work."
        } else if self.compact_dialog_working() {
            // The restart skips `cancel_compact_work`: wait for a Compact dialog's job.
            "The Compact dialog is still doing background work."
        } else {
            return None;
        };
        Some(format!("{why} {WHEN_DONE}"))
    }

    pub(crate) fn switch_restart_allowed(&self) -> Result<(), String> {
        restart_blocker(self.restore.second_window, self.restart_busy(), self.autosave.unread || self.autosave.blocked)
    }

    fn check_switch_update(&mut self, startup: bool) {
        if !matches!(self.switch_update.phase, Phase::Idle) {
            return;
        }
        if !may_check(startup, self.config.updates.app, self.restore.second_window) {
            if !startup {
                self.switch_update_notice("Use the main Claude Switch window.".into());
            }
            return;
        }
        let base = self.config.updates.base.clone();
        // A folder address (Claude Code's list from a local copy) has no app manifest over
        // https: the automatic check leaves it alone without a word at every start.
        if startup && !quietly_checkable(&base) {
            // An http address is likely a typing slip: the Settings row says so, quietly.
            if base.get(..7).is_some_and(|scheme| scheme.eq_ignore_ascii_case("http://")) {
                self.switch_update.feedback = Some(HTTP_BASE.into());
            }
            return;
        }
        let Some(installation) = self.switch_update.installation.clone() else {
            // A release copy that could not be opened says why, also at the start: shown on the
            // update row, never read as "not a release copy".
            if let Some(why) = self.switch_update.unavailable.clone() {
                self.switch_update.feedback = Some(why.clone());
                if !startup {
                    self.switch_update_notice(why);
                }
            } else if !startup {
                self.switch_update_notice("Open a release copy of Claude Switch to check for updates.".into());
            }
            return;
        };
        self.switch_update.feedback = None;
        let address = base.clone();
        match Job::start(self.wake_fn(), move |_, _| {
            if installation.unchanged() {
                installation.session.clean_up();
                check(&address, &APP.current_version(), &fetch)
            } else {
                Err(CHANGED.into())
            }
        }) {
            Ok(job) => self.switch_update.phase = Phase::Checking { startup, base, job },
            Err(e) => self.switch_update_notice(format!("Could not start the update check ({e}).")),
        }
    }

    /// The remembered failed install that holds `offered` back: only for an automatic check.
    fn failed_install(&self, automatic: bool, offered: &Version) -> Option<Failed> {
        let failed = Failed::read(self.switch_update.failed_file.as_deref()?)?;
        (automatic && failed.holds(offered, claude_switch_core::usage::now_ms())).then_some(failed)
    }

    /// After an install: a failure is remembered (not one because the executable changed), a
    /// success forgets an earlier one. Best effort: a file that cannot be written only means the
    /// next start tries again.
    fn remember_install(&self, version: &Version, failed: Option<&String>) {
        let Some(path) = self.switch_update.failed_file.as_deref() else { return };
        match failed {
            Some(why) if why == CHANGED || why == BUSY => {}
            Some(why) => {
                let failed =
                    Failed { version: version.clone(), why: why.clone(), at_ms: claude_switch_core::usage::now_ms() };
                let _ = failed.write(path);
            }
            None => {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    fn switch_update_notice(&mut self, why: String) {
        self.switch_update.feedback = Some(why.clone());
        self.cc_notice(Notice::Warn, "Claude Switch update", why);
    }

    /// A completed check releases startup before downloading the executable in the background.
    pub(crate) fn take_switch_update(&mut self, now: Instant) -> bool {
        match &mut self.switch_update.phase {
            Phase::Checking { startup, base, job } => {
                let Some(result) = job.take() else { return false };
                let (startup, base) = (*startup, std::mem::take(base));
                self.switch_update.phase = Phase::Idle;
                if !self.quit && source_is_current(&self.config.updates, self.restore.second_window, startup, &base) {
                    match result {
                        // An automatic check leaves alone a version whose install failed lately.
                        Ok(Some(offer)) => match self.failed_install(startup, &offer.version) {
                            Some(failed) => self.switch_update.feedback = Some(failed.told()),
                            None => self.download_switch_update(startup, base, offer),
                        },
                        Ok(None) if !startup => {
                            let text = "Claude Switch is up to date.";
                            self.switch_update.feedback = Some(text.into());
                            if self.dialog.is_none() {
                                self.toast(text.into(), now);
                            }
                        }
                        Ok(None) => {}
                        // An automatic check's failure (often only offline) is said in the
                        // Settings and About row, not over the window at every start.
                        Err(why) if startup => self.switch_update.feedback = Some(why),
                        Err(why) => self.switch_update_notice(why),
                    }
                }
                if startup && !self.quit {
                    self.start_cc_update(now);
                    if !self.cc_update.holds() {
                        self.cc_release(now);
                    }
                }
            }
            Phase::Downloading { startup, base, job, .. } => {
                let Some(result) = job.take() else { return false };
                let current = source_is_current(&self.config.updates, self.restore.second_window, *startup, base);
                let Phase::Downloading { offer, .. } = std::mem::take(&mut self.switch_update.phase) else {
                    unreachable!()
                };
                if !self.quit && current {
                    match result {
                        Ok(bytes) => self.apply_switch_update(offer, bytes),
                        Err(why) => self.switch_update_notice(format!("Could not download the update ({why}).")),
                    }
                }
            }
            Phase::Applying { job, .. } => {
                let Some(result) = job.take() else { return false };
                let Phase::Applying { offer, .. } = std::mem::take(&mut self.switch_update.phase) else {
                    unreachable!()
                };
                self.remember_install(&offer.version, result.as_ref().err());
                match result {
                    Ok(()) => {
                        let files = self.switch_update.installation.as_ref().map(|i| &i.files);
                        if let Some(target) = relaunch::target(files) {
                            self.switch_update.phase = Phase::Ready { target };
                            let text = format!("Version {} starts when you reopen Claude Switch.", offer.version);
                            self.switch_update.feedback = Some(text.clone());
                            self.cc_notice_with(
                                Notice::Note,
                                "Claude Switch update ready",
                                text,
                                Some((RESTART, RESTART_LABEL.into())),
                            );
                        } else {
                            self.switch_update_notice("The updated executable could not be found.".into());
                        }
                    }
                    Err(why) if why == CHANGED || why == BUSY || why == INSTALLER => self.switch_update_notice(why),
                    Err(why) => self.switch_update_notice(format!("{why} {}", retry_note(&offer.version))),
                }
            }
            Phase::Idle | Phase::Ready { .. } => return false,
        }
        crate::dialogs::refresh_updates(self);
        true
    }

    fn download_switch_update(&mut self, startup: bool, base: String, offer: Offer) {
        let url = offer.app.url.clone();
        let size = offer.app.size().expect("the check requires a size") as usize;
        match Job::start(self.wake_fn(), move |_, _| fetch(&url, size, DOWNLOAD_TIMEOUT)) {
            Ok(job) => self.switch_update.phase = Phase::Downloading { startup, base, offer, job },
            Err(e) => self.switch_update_notice(format!("Could not start the update download ({e}).")),
        }
    }

    fn apply_switch_update(&mut self, offer: Offer, bytes: Vec<u8>) {
        let Some(installation) = self.switch_update.installation.clone() else { return };
        let download = offer.clone();
        match Job::start(self.wake_fn(), move |_, _| {
            install(&download, &installation.session, bytes).map_err(install_error)?;
            record_version(&installation.files, &download.version);
            Ok(())
        }) {
            Ok(job) => self.switch_update.phase = Phase::Applying { offer, job },
            Err(e) => self.switch_update_notice(format!("Could not start the update install ({e}).")),
        }
    }
}

#[cfg(all(test, target_os = "windows", target_arch = "x86_64"))]
mod tests {
    use super::*;
    use crate::testing::Scratch;
    use mdshared_app::selfupdate;
    use std::fs;

    const BASE: &str = "https://mirror.example/raw/branch/main";
    const FIXTURE: &str = include_str!("../../../tools/fixtures/claude-switch-update.txt");
    const VECTORS: &str = include_str!("../../../tools/fixtures/claude-switch-update-vectors.txt");
    const URL: &str = "https://github.com/Kaan88/claude-switch/releases/download/v0.2.0/claude-switch.exe";
    const SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn look(current: &str, offered: &str) -> Option<Offer> {
        check(BASE, &current.parse().unwrap(), &|url, cap, timeout| {
            assert_eq!(url, format!("{BASE}/{FILE}"));
            assert_eq!(cap, MAX_MANIFEST_BYTES);
            assert_eq!(timeout, CHECK_TIMEOUT);
            Ok(FIXTURE.replace("0.2.0", offered).into_bytes())
        })
        .unwrap()
    }

    #[test]
    fn checks_the_saved_base_and_only_offers_newer_versions() {
        assert!(look("0.1.12", "0.2.0").is_some());
        assert!(look("0.2.0", "0.2.0").is_none());
        assert!(look("0.3.0", "0.2.0").is_none());
    }

    #[test]
    fn only_a_prerelease_can_take_another_prerelease() {
        assert!(look("1.0.0", "2.0.0-rc.1").is_none());
        assert!(look("2.0.0-rc.1", "2.0.0-rc.2").is_some());
        assert!(look("2.0.0-rc.2", "2.0.0-rc.1").is_none());
        assert!(look("2.0.0-rc.2", "2.0.0").is_some());
    }

    #[test]
    fn the_switch_only_disables_automatic_checks_and_secondary_windows_cannot_update() {
        assert!(may_check(true, true, false));
        assert!(!may_check(true, false, false));
        assert!(may_check(false, false, false));
        assert!(!may_check(true, true, true));
        assert!(!may_check(false, true, true));

        let updates = UpdatePrefs { app: false, base: BASE.into(), ..UpdatePrefs::default() };
        assert!(source_is_current(&updates, false, false, BASE));
        assert!(!source_is_current(&updates, false, true, BASE));
        assert!(!source_is_current(&updates, false, false, "https://old.example"));
    }

    #[test]
    fn restart_needs_the_primary_window_idle_and_able_to_save() {
        assert!(restart_blocker(false, None, false).is_ok());
        assert!(restart_blocker(true, None, false).is_err());
        assert!(restart_blocker(false, Some("x".into()), false).is_err());
        assert!(restart_blocker(false, None, true).is_err());
    }

    #[test]
    fn a_failed_startup_check_releases_the_queue_and_a_manual_check_does_not_hold_it() {
        let mut state = AppState::new(crate::source::Source::Demo, None, Default::default());
        let now = Instant::now();
        for startup in [true, false] {
            let base = state.config.updates.base.clone();
            let job = Job::start(|| {}, |_, _| Err("The test source did not answer.".into())).unwrap();
            state.switch_update.phase = Phase::Checking { startup, base, job };
            assert_eq!(state.cc_update_queue(crate::cc_update::Queued::NewSession), startup);
            let until = Instant::now() + Duration::from_secs(2);
            while !state.take_switch_update(now) {
                assert!(Instant::now() < until);
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(!state.updates_hold_start());
            assert_eq!(state.switch_update.feedback.as_deref(), Some("The test source did not answer."));
            // An automatic failure says nothing over the window, so the New session queued
            // during the start opens at once; a manual check's failure is a notice.
            assert_eq!(state.info.is_none(), startup);
            let opened = matches!(state.dialog, Some(crate::dialogs::Dialog::NewSession(_)));
            assert_eq!(opened, startup, "the queued New session ran (only when it was queued)");
            state.dialog = None;
            state.info = None;
        }
    }

    #[test]
    fn only_an_https_address_is_checked_automatically() {
        assert!(quietly_checkable(BASE));
        assert!(quietly_checkable("HTTPS://mirror.example/cs"));
        assert!(!quietly_checkable(r"C:\mirror\cs"));
        assert!(!quietly_checkable(r"\\server\share\cs"));
        assert!(!quietly_checkable("http://mirror.example/cs"));
        let dir = Scratch::created("cs-switch-folder-base");
        let files = Files { app: dir.join(EXE), engine: None, extras: Vec::new() };
        fs::write(&files.app, "old").unwrap();
        let mut state = AppState::new(crate::source::Source::Demo, None, Default::default());
        state.config.updates.base = r"C:\mirror\cs".into();
        state.switch_update.installation = Some(Arc::new(Installation::of(files).unwrap()));
        state.check_switch_update(true);
        assert!(matches!(state.switch_update.phase, Phase::Idle), "nothing read, nothing said");
        assert!(state.switch_update.feedback.is_none() && state.info.is_none());
        // An http address: still not read, but the Settings row says why.
        state.config.updates.base = "http://mirror.example/cs".into();
        state.check_switch_update(true);
        assert!(matches!(state.switch_update.phase, Phase::Idle));
        assert_eq!(state.switch_update.feedback.as_deref(), Some(HTTP_BASE));
        assert!(state.info.is_none());
    }

    /// Release review of 0.1.17, 5: a background summary run holds the restart; a tab whose
    /// program has ended does not.
    #[test]
    fn a_background_summary_run_holds_the_restart() {
        let mut state = AppState::new(crate::source::Source::Demo, None, Default::default());
        state.meaning.hold();
        assert!(state.meaning.running());
        assert!(state.restart_busy().is_some_and(|why| why.contains("summarized")), "{:?}", state.restart_busy());
        state.meaning.cancel();
        while state.meaning.running() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        state.take_meaning_job();
        let new = crate::tabs::NewTab { label: "t".into(), color: [0; 3], session: None, account: None };
        let tab = state.tabs.open(new, crate::term::Term::empty((8, 4)));
        assert!(tab_working(state.tabs.get(tab).unwrap(), std::time::Instant::now()).is_none(), "nothing runs in it");
        assert_eq!(state.restart_busy(), None);
        // A new Claude tab with nothing sent yet (no transcript) holds nothing (review 3).
        let dir = crate::testing::Scratch::created("restart-new-tab");
        let pane =
            state.new_session_pane(crate::view::model::Source::File(dir.join("unwritten.jsonl")), dir.to_path_buf());
        let mut term = crate::term::Term::empty((80, 24));
        term.program = Some(std::sync::Arc::new(claude_switch_stream::fake::Fake::new()));
        let new =
            crate::tabs::NewTab { label: "new".into(), color: [0; 3], session: None, account: Some("main".into()) };
        let tab = state.tabs.open(new, term);
        state.tabs.get_mut(tab).unwrap().pane = Some(pane);
        assert!(state.tabs.get(tab).unwrap().any_running(), "its Claude Code runs");
        assert_eq!(state.restart_busy(), None, "nothing sent: nothing to lose");
        // A /clear with nothing sent and nothing in the background: nothing to lose either.
        state.tabs.get_mut(tab).unwrap().last_verified = Some("old".into());
        assert_eq!(state.restart_busy(), None, "cleared, idle");
        // ...but background work carried over the /clear holds it (review 4).
        let agent = claude_switch_core::transcript::Subagent {
            id: "w".into(),
            waiting: true,
            recently_written: true,
            ..Default::default()
        };
        state.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().agents_mut().push(agent);
        let why = state.restart_busy().expect("held by the carried background work");
        assert!(why.contains("subagent"), "{why}");
        state.tabs.get_mut(tab).unwrap().pane.as_mut().unwrap().agents_mut().clear();
        // A resumed session whose transcript is not verified yet: its turn may run (review 4).
        let t = state.tabs.get_mut(tab).unwrap();
        (t.last_verified, t.resume_id) = (None, Some("resumed".into()));
        let why = state.restart_busy().expect("held while the resume is not verified");
        assert!(why.contains("being resumed"), "{why}");
    }

    #[test]
    fn the_window_refuses_a_restart_while_it_cannot_save_or_is_not_the_main_one() {
        let mut state = AppState::new(crate::source::Source::Demo, None, Default::default());
        assert!(state.switch_restart_allowed().is_ok());
        state.restore.second_window = true;
        assert_eq!(state.switch_restart_allowed(), Err("Use the main Claude Switch window.".to_string()));
        state.restore.second_window = false;
        state.autosave.blocked = true;
        assert!(state.switch_restart_allowed().unwrap_err().contains("save your tabs"));
        state.autosave.blocked = false;
        let job = Job::start(
            || {},
            |_, _| {
                std::thread::sleep(Duration::from_secs(1));
                Err("stopped".into())
            },
        )
        .unwrap();
        state.compact.retiring.push(job);
        assert!(state.switch_restart_allowed().unwrap_err().contains("background work"));
        state.compact.retiring.clear();
        assert_eq!(state.restart_busy(), None);
        state.branch_jobs = 1;
        assert_eq!(
            state.restart_busy().as_deref(),
            Some("A branch is still being made. Restart to update when it is done.")
        );
        let why = state.switch_restart_allowed().unwrap_err();
        assert_eq!(why, "A branch is still being made. Restart to update when it is done.");
    }

    #[test]
    fn failed_fetch_and_invalid_addresses_or_sizes_are_reported() {
        let version = "0.1.12".parse().unwrap();
        let result = check(BASE, &version, &|_, _, _| Err("timed out".into()));
        assert!(result.unwrap_err().contains("timed out"));
        let no_fetch = |_: &str, _, _| panic!("should not fetch");
        assert!(check("http://mirror.example", &version, &no_fetch).is_err());
        assert!(check(r"C:\fixture", &version, &no_fetch).is_err());
        for size in ["", "windows-x86_64.size: 134217729"] {
            let manifest = FIXTURE.replace("windows-x86_64.size: 3", size);
            assert!(check(BASE, &version, &|_, _, _| Ok(manifest.as_bytes().to_vec())).is_err());
        }
    }

    #[test]
    fn accepts_the_manifest_written_by_the_release_fixture() {
        let version = "0.1.12".parse().unwrap();
        let offer = check(BASE, &version, &|_, _, _| Ok(FIXTURE.as_bytes().to_vec())).unwrap().unwrap();
        assert_eq!(offer.version.to_string(), "0.2.0");
        assert_eq!(offer.app.url, URL);
        assert_eq!(offer.app.size(), Some(3));
        assert_eq!(offer.app.sha256, SHA256);
    }

    #[test]
    fn a_mirror_cannot_choose_a_different_executable_url() {
        let version = "0.1.12".parse().unwrap();
        for (from, to) in [
            ("github.com", "example.org"),
            ("github.com", "user@github.com"),
            ("Kaan88", "other-owner"),
            ("/claude-switch/", "/other-repo/"),
            ("/v0.2.0/", "/v0.2.1/"),
            ("https://", "http://"),
            ("/claude-switch.exe", "/extra/claude-switch.exe"),
            ("claude-switch.exe", "claude-switch.exe?download=1"),
        ] {
            let manifest = FIXTURE.replace(URL, &URL.replace(from, to));
            let result = check(BASE, &version, &|_, _, _| Ok(manifest.as_bytes().to_vec()));
            assert!(result.is_err(), "{to}: {result:?}");
        }
    }

    #[test]
    fn the_update_list_must_name_the_claude_switch_executable() {
        let version = "0.1.12".parse().unwrap();
        let manifest = FIXTURE.replace("asset: claude-switch.exe", "asset: other.exe");
        let result = check(BASE, &version, &|_, _, _| Ok(manifest.as_bytes().to_vec()));
        assert_eq!(result.unwrap_err(), "The update list names an unexpected app download.");
    }

    #[test]
    fn only_verified_bytes_replace_the_executable_and_failed_swaps_leave_it_alone() {
        let dir = Scratch::created("cs-switch-update");
        let files = Files { app: dir.join(EXE), engine: None, extras: Vec::new() };
        let stage = selfupdate::staged(&files.app);
        let retired = selfupdate::retired(&files.app);
        fs::write(&files.app, "old").unwrap();
        let installation = Installation::of(files.clone()).unwrap();
        let session = &installation.session;
        // The offer is newer than this build, as a real one is.
        let offer = look("0.0.1", "99.0.0").unwrap();
        let why = |e: InstallError| install_error(e);
        assert!(why(install(&offer, session, b"a".to_vec()).unwrap_err()).contains("bytes long"));
        assert!(why(install(&offer, session, b"xyz".to_vec()).unwrap_err()).contains("SHA-256"));
        assert!(!stage.exists());
        assert!(!retired.exists());
        fs::create_dir(&retired).unwrap();
        assert!(install(&offer, session, b"abc".to_vec()).is_err());
        assert_eq!(fs::read(&files.app).unwrap(), b"old");
        assert!(!stage.exists());
        fs::remove_dir(&retired).unwrap();
        assert!(installation.unchanged());
        install(&offer, session, b"abc".to_vec()).unwrap();
        assert!(!installation.unchanged());
        assert_eq!(fs::read(&files.app).unwrap(), b"abc");
        assert_eq!(fs::read(&retired).unwrap(), b"old");
        assert!(!stage.exists());
        // This session's executable is gone: a second install from it is refused and changes
        // nothing, and its clean-up leaves the retired copy alone.
        let refused = install(&offer, session, b"abc".to_vec()).unwrap_err();
        assert_eq!(refused, InstallError::InstallationChanged);
        assert_eq!(install_error(refused), CHANGED);
        session.clean_up();
        assert!(retired.exists());
        // The next start's session cleans up after the swap.
        drop(installation);
        Installation::of(files.clone()).unwrap().session.clean_up();
        assert!(!retired.exists());
    }

    #[test]
    fn a_second_install_waits_for_the_one_holding_the_lock() {
        let dir = Scratch::created("cs-switch-update-busy");
        let files = Files { app: dir.join(EXE), engine: None, extras: Vec::new() };
        fs::write(&files.app, "old").unwrap();
        let installation = Installation::of(files.clone()).unwrap();
        let offer = look("0.0.1", "99.0.0").unwrap();
        // Another process installing holds the permanent lock beside the executable.
        let lock = fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(format!("{EXE}.lck")))
            .unwrap();
        lock.lock().unwrap();
        let busy = install(&offer, &installation.session, b"abc".to_vec()).unwrap_err();
        assert_eq!(busy, InstallError::Busy);
        assert_eq!(fs::read(&files.app).unwrap(), b"old", "nothing staged or swapped");
        assert!(!selfupdate::staged(&files.app).exists());
        lock.unlock().unwrap();
        drop(lock);
        install(&offer, &installation.session, b"abc".to_vec()).unwrap();
        assert_eq!(fs::read(&files.app).unwrap(), b"abc");
    }

    #[test]
    fn install_errors_have_the_app_s_words_and_only_real_failures_are_remembered() {
        assert_eq!(install_error(InstallError::InstallationChanged), CHANGED);
        assert_eq!(install_error(InstallError::Busy), BUSY);
        assert_eq!(install_error(InstallError::InstallerRequired), INSTALLER);
        assert_eq!(
            install_error(InstallError::Failed("disk full".into())),
            "Could not install the update (disk full)."
        );

        let dir = Scratch::created("cs-switch-update-busy-memory");
        let file = dir.join(FAILED_FILE);
        let mut state = AppState::new(crate::source::Source::Demo, None, Default::default());
        state.switch_update.failed_file = Some(file.clone());
        applying(&mut state, "0.2.0", Err(BUSY.into()));
        assert!(!file.exists(), "a busy installation is not a failure of the version");
        assert_eq!(state.switch_update.feedback.as_deref(), Some(BUSY));
        applying(&mut state, "0.2.0", Err(INSTALLER.into()));
        assert!(file.exists(), "a locked-out account fails the same way next time");
        assert_eq!(state.switch_update.feedback.as_deref(), Some(INSTALLER));
    }

    /// Runs the job a phase waits for to its end and hands its result to the state.
    fn settle(state: &mut AppState) {
        let until = Instant::now() + Duration::from_secs(5);
        while !state.take_switch_update(Instant::now()) {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn applying(state: &mut AppState, version: &str, result: Result<(), String>) {
        let offer = look("0.1.0", version).unwrap();
        let job = Job::start(|| {}, move |_, _| result).unwrap();
        state.switch_update.phase = Phase::Applying { offer, job };
        settle(state);
    }

    #[test]
    fn a_failed_install_is_remembered_and_an_automatic_check_leaves_that_version_alone_for_a_day() {
        let dir = Scratch::created("cs-switch-update-failed");
        let file = dir.join(FAILED_FILE);
        let mut state = AppState::new(crate::source::Source::Demo, None, Default::default());
        state.switch_update.failed_file = Some(file.clone());

        // An install that failed: remembered with its version and reason, and said with the retry.
        applying(&mut state, "0.2.0", Err("Could not install the update (Access is denied).".into()));
        let failed = Failed::read(&file).expect("remembered");
        assert_eq!(failed.version.to_string(), "0.2.0");
        assert_eq!(failed.why, "Could not install the update (Access is denied).");
        let feedback = state.switch_update.feedback.clone().unwrap();
        assert!(feedback.contains("Access is denied") && feedback.contains("again a day after"), "{feedback}");

        // The next automatic check offers 0.2.0 again: nothing is downloaded, Settings says why.
        let now = claude_switch_core::usage::now_ms();
        let offered: Version = "0.2.0".parse().unwrap();
        assert!(state.failed_install(true, &offered).is_some());
        let base = state.config.updates.base.clone();
        let offer = look("0.1.0", "0.2.0").unwrap();
        let job = Job::start(|| {}, move |_, _| Ok(Some(offer))).unwrap();
        state.switch_update.phase = Phase::Checking { startup: true, base, job };
        settle(&mut state);
        assert!(matches!(state.switch_update.phase, Phase::Idle), "no download");
        let feedback = state.switch_update.feedback.clone().unwrap();
        assert!(feedback.starts_with("Could not install the update (Access is denied).") && feedback.contains("0.2.0"));
        // Check for updates tries now; a newer version, or a day later, is taken again.
        assert!(state.failed_install(false, &offered).is_none());
        assert!(state.failed_install(true, &"0.2.1".parse().unwrap()).is_none());
        let day = RETRY_AFTER.as_millis() as u64;
        assert!(failed.holds(&offered, failed.at_ms + day - 1) && !failed.holds(&offered, failed.at_ms + day));
        assert!(!failed.holds(&offered, failed.at_ms - 1), "a clock set back does not hold it forever");
        assert!(now >= failed.at_ms);

        // A swap stopped because the executable changed is not a failure of the version.
        std::fs::remove_file(&file).unwrap();
        applying(&mut state, "0.2.0", Err(CHANGED.into()));
        assert!(!file.exists());
        assert_eq!(state.switch_update.feedback.as_deref(), Some(CHANGED));

        // An install that worked forgets an earlier failure.
        applying(&mut state, "0.2.0", Err("Could not install the update (disk full).".into()));
        assert!(file.exists());
        applying(&mut state, "0.2.0", Ok(()));
        assert!(!file.exists());

        // An unreadable record holds nothing back.
        std::fs::write(&file, "not json").unwrap();
        assert!(state.failed_install(true, &offered).is_none());
    }

    #[test]
    fn the_restart_keeps_a_theme_forced_at_launch() {
        let target = std::path::Path::new(r"C:\Programs\Claude Switch\claude-switch.exe");
        let args = |forced| -> Vec<String> {
            restart_command(target, forced).get_args().map(|a| a.to_string_lossy().into_owned()).collect()
        };
        assert_eq!(args(None), [relaunch::FLAG]);
        assert_eq!(args(Some(true)), [relaunch::FLAG, "--theme", "dark"]);
        assert_eq!(args(Some(false)), [relaunch::FLAG, "--theme", "light"]);
        let parsed = crate::cli_args::parse(args(Some(true)), false).unwrap();
        assert!(parsed.restarted && parsed.forced_dark == Some(true), "the new process reads them");
        assert_eq!(restart_command(target, None).get_program(), target.as_os_str());
    }

    /// Review e, 2026-12-07: a release copy that cannot be opened for updating says why, on the
    /// update row and in the notice, instead of "not a release copy".
    #[test]
    fn an_installation_that_cannot_be_opened_keeps_its_reason() {
        let dir = Scratch::created("cs-switch-update-unopened");
        let missing = Files { app: dir.join("gone").join(EXE), engine: None, extras: Vec::new() };
        let why = Installation::of(missing).err().unwrap();
        assert!(why.contains("could not open its own executable"), "{why}");
        let mut state = AppState::new(crate::source::Source::Demo, None, Default::default());
        state.switch_update.unavailable = Some(why.clone());
        state.check_switch_update(false);
        assert_eq!(state.switch_update.feedback.as_deref(), Some(why.as_str()));
    }

    /// A second window notes its executable at the start too: once it takes over (its first
    /// window closed) it may check, and a file replaced since its start reads as changed.
    #[test]
    fn a_window_that_takes_over_checks_its_own_executable() {
        let dir = Scratch::created("cs-switch-update-takeover");
        let app = dir.join(EXE);
        fs::write(&app, "old").unwrap();
        let installation = Installation::of(Files { app: app.clone(), engine: None, extras: Vec::new() }).unwrap();
        let mut state = AppState::new(crate::source::Source::Demo, None, Default::default());
        state.switch_update.installation = Some(Arc::new(installation));
        state.restore.second_window = true;
        state.check_switch_update(false);
        assert!(matches!(state.switch_update.phase, Phase::Idle));
        assert_eq!(state.switch_update.feedback.as_deref(), Some("Use the main Claude Switch window."));
        // The first window swapped a new file in and closed; this one took over.
        fs::rename(&app, selfupdate::retired(&app)).unwrap();
        fs::write(&app, "new").unwrap();
        state.restore.second_window = false;
        state.check_switch_update(false);
        assert!(matches!(state.switch_update.phase, Phase::Checking { .. }));
        settle(&mut state);
        assert_eq!(state.switch_update.feedback.as_deref(), Some(CHANGED));
    }

    /// The cases of tools/fixtures/claude-switch-update-vectors.txt, decoded as the Forgejo
    /// mirror's test decodes them: whether Switch reads it, why, and the bytes.
    fn vectors() -> Vec<(bool, String, Vec<u8>)> {
        let mut cases: Vec<(bool, String, Vec<u8>)> = Vec::new();
        for line in VECTORS.lines() {
            if let Some(rest) = line.strip_prefix("== ") {
                let (kind, why) = rest.split_once(' ').expect("== ok|bad WHY");
                assert!(matches!(kind, "ok" | "bad"), "{line}");
                cases.push((kind == "ok", why.to_owned(), Vec::new()));
                continue;
            }
            let Some((_, _, bytes)) = cases.last_mut() else { continue };
            let mut chars = line.chars();
            while let Some(c) = chars.next() {
                if c != '\\' {
                    bytes.extend(c.to_string().as_bytes());
                    continue;
                }
                match chars.next() {
                    Some('r') => bytes.push(b'\r'),
                    Some('t') => bytes.push(b'\t'),
                    Some('x') => {
                        let hex: String = chars.by_ref().take(2).collect();
                        bytes.push(u8::from_str_radix(&hex, 16).expect("a byte"));
                    }
                    Some('u') => {
                        let hex: String = chars.by_ref().skip(1).take_while(|&c| c != '}').collect();
                        let c = char::from_u32(u32::from_str_radix(&hex, 16).unwrap()).unwrap();
                        bytes.extend(c.to_string().as_bytes());
                    }
                    other => panic!("an unknown escape: {other:?}"),
                }
            }
            bytes.push(b'\n');
        }
        cases
    }

    /// The Forgejo mirror is tested against the same cases: it mirrors exactly what this reads.
    #[test]
    fn the_shared_update_manifest_vectors_read_as_they_say() {
        let cases = vectors();
        assert!(cases.len() >= 30, "{}", cases.len());
        let version = "0.1.0".parse().unwrap();
        for (reads, why, bytes) in cases {
            let result = check(BASE, &version, &|_, _, _| Ok(bytes.clone()));
            if reads {
                assert!(matches!(result, Ok(Some(_))), "{why}: {result:?}");
            } else {
                assert!(result.is_err(), "{why}: {result:?}");
            }
        }
        // The release's own file is the first case, as the release writes it (line feeds): a
        // checkout that gave the fixture CRLF (core.autocrlf, kept off by .gitattributes) must not
        // fail the release's tests.
        assert_eq!(vectors()[0].2, FIXTURE.replace("\r\n", "\n").as_bytes());
    }
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod linux_tests {
    use super::*;

    const BASE: &str = "https://mirror.example/raw/branch/main";
    const SHA256: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn manifest(asset: &str, url: &str) -> String {
        format!(
            "manifest: 1\nversion: 0.2.0\nlinux-x86_64.asset: {asset}\nlinux-x86_64.url: {url}\n\
             linux-x86_64.sha256: {SHA256}\nlinux-x86_64.size: 3\n"
        )
    }

    fn look(text: String) -> Result<Option<Offer>, String> {
        check(BASE, &"0.1.19".parse().unwrap(), &|url, _, _| {
            assert_eq!(url, format!("{BASE}/{FILE}"));
            Ok(text.clone().into_bytes())
        })
    }

    #[test]
    fn linux_takes_the_appimage_of_the_matching_release() {
        let url = "https://github.com/Kaan88/claude-switch/releases/download/v0.2.0/claude-switch-x86_64.AppImage";
        let offer = look(manifest(ASSET, url)).unwrap().unwrap();
        assert_eq!(offer.app.url, url);
        assert_eq!(offer.app.size(), Some(3));
    }

    #[test]
    fn linux_refuses_another_file_and_ignores_a_windows_only_list() {
        let url = "https://github.com/Kaan88/claude-switch/releases/download/v0.2.0/other.AppImage";
        assert!(look(manifest("other.AppImage", url)).is_err());
        let exe = "https://github.com/Kaan88/claude-switch/releases/download/v0.2.0/claude-switch.exe";
        assert!(look(manifest(EXE, exe)).is_err());
        let windows = include_str!("../../../tools/fixtures/claude-switch-update.txt");
        assert!(look(windows.into()).unwrap().is_none());
    }

    /// The AppImage install's refusals that are no fault of the version are not remembered.
    #[test]
    fn the_appimage_refusals_read_as_on_windows() {
        let failed = |why: &str| install_error(InstallError::Failed(why.into()));
        assert_eq!(failed("the running AppImage no longer identifies this installation"), CHANGED);
        assert_eq!(failed("cannot lock the installed AppImage for updating: busy"), BUSY);
        assert_eq!(failed("disk full"), "Could not install the update (disk full).");
    }

    /// The macOS refusal for a volume without atomic bundle exchange is matched by its prefix.
    #[test]
    fn a_volume_that_cannot_exchange_bundles_is_recognised_by_its_prefix() {
        assert!(cannot_exchange_bundles(
            "this volume cannot exchange application bundles atomically: Operation not supported (os error 45)"
        ));
        assert!(!cannot_exchange_bundles("disk full"));
        assert!(!cannot_exchange_bundles("error: this volume cannot exchange application bundles atomically"));
    }

    /// A test binary is not an AppImage: no installation, and no reason to show for it.
    #[test]
    fn a_plain_binary_is_not_a_release_installation() {
        assert!(matches!(Installation::identify(), Ok(None)));
    }
}
