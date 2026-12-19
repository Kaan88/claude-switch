//! Where the sandbox's setup is kept, and what it says: one folder under ProgramData per Windows
//! user, which only an administrator may change but for the parts the user's own side writes.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::{Value, json};
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::UI::Shell::{FOLDERID_ProgramData, SHGetKnownFolderPath};

use super::sys::{Local, Res, account_sid, last, own_sid, random};

/// What the setup makes and the installed helper does. Raised when either changes, so an older
/// setup is refused until it is made again.
pub const VERSION: u64 = 1;

/// Which sandbox this process uses: empty for the app, a name for tests, which then never touch
/// the one the user set up.
static INSTANCE: OnceLock<String> = OnceLock::new();

pub fn use_instance(name: &str) {
    let _ = INSTANCE.set(name.to_owned());
}

pub fn instance() -> &'static str {
    INSTANCE.get().map_or("", String::as_str)
}

/// The names of one Windows user's sandbox.
#[derive(Debug, Clone)]
pub struct Place {
    pub user: String,
    pub id: String,
}

impl Place {
    pub fn own() -> Res<Place> {
        Ok(Place::of(&own_sid()?, instance()))
    }

    pub fn of(user: &str, instance: &str) -> Place {
        let d = ring::digest::digest(&ring::digest::SHA256, format!("{user}\n{instance}").as_bytes());
        let id = d.as_ref()[..4].iter().map(|b| format!("{b:02x}")).collect();
        Place { user: user.to_owned(), id }
    }

    pub fn parent() -> Res<PathBuf> {
        let mut p: *mut u16 = std::ptr::null_mut();
        // SAFETY: asks the system, not an environment variable; the text is freed here.
        unsafe {
            let r = SHGetKnownFolderPath(&FOLDERID_ProgramData, 0, std::ptr::null_mut(), &mut p);
            if r != 0 || p.is_null() {
                return Err(format!("Windows does not say where ProgramData is (0x{r:08X})."));
            }
            let len = (0..).take_while(|i| *p.add(*i) != 0).count();
            let text = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
            CoTaskMemFree(p.cast());
            Ok(PathBuf::from(text).join("Claude Switch Sandbox"))
        }
    }

    pub fn root(&self) -> Res<PathBuf> {
        Ok(Place::parent()?.join(&self.id))
    }

    /// The account commands run as: without the network, or with it. At most 20 letters.
    pub fn account(&self, network: bool) -> String {
        format!("cs-{}-{}", if network { "online" } else { "offline" }, self.id)
    }

    pub fn group(&self) -> String {
        format!("cs-sandbox-{}", self.id)
    }
}

/// A finished setup, as the elevated part wrote it down.
#[derive(Debug, Clone)]
pub struct Setup {
    pub root: PathBuf,
    pub group: String,
    pub offline: String,
    pub online: String,
}

impl Setup {
    /// Whether the setup was finished, and for these accounts.
    pub fn is_ready(&self) -> Res<()> {
        match std::fs::read_to_string(ready(&self.root)) {
            Ok(sid) if sid == self.offline => Ok(()),
            _ => Err("the sandbox's setup was not finished; set it up again in Settings › Native agent".into()),
        }
    }

    pub fn helper(&self) -> PathBuf {
        helper_in(&self.root)
    }

    pub fn temp(&self) -> PathBuf {
        self.root.join("tmp")
    }

    pub fn text(place: &Place, group: &str, offline: &str, online: &str) -> String {
        json!({"version": VERSION, "user": place.user, "group": group, "offline": offline, "online": online})
            .to_string()
    }

    /// The setup of this user, when it is whole and of this version.
    pub fn load(place: &Place) -> Res<Setup> {
        const AGAIN: &str = "set it up again in Settings › Native agent";
        let root = place.root()?;
        let text = match std::fs::read_to_string(root.join("setup.json")) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !root.exists() => {
                return Err("the sandbox is not set up yet (Settings › Native agent)".into());
            }
            Err(_) => return Err(format!("the sandbox's setup is not whole; {AGAIN}")),
        };
        let v: Value = serde_json::from_str(&text).map_err(|_| format!("the sandbox's setup is damaged; {AGAIN}"))?;
        if v["version"].as_u64() != Some(VERSION) {
            return Err(format!("the sandbox was set up by another version of Claude Switch; {AGAIN}"));
        }
        let field = |k: &str| v[k].as_str().map(str::to_owned).ok_or_else(|| format!("the sandbox's setup is damaged; {AGAIN}"));
        let setup = Setup { root, group: field("group")?, offline: field("offline")?, online: field("online")? };
        if field("user")? != place.user {
            return Err(format!("the sandbox's setup is another user's; {AGAIN}"));
        }
        for (name, sid) in [
            (place.group(), &setup.group),
            (place.account(false), &setup.offline),
            (place.account(true), &setup.online),
        ] {
            if account_sid(&name).as_ref() != Some(sid) {
                return Err(format!("the sandbox's account {name} is gone or was replaced; {AGAIN}"));
            }
        }
        if !setup.helper().is_file() {
            return Err(format!("the sandbox's helper program is gone; {AGAIN}"));
        }
        Ok(setup)
    }
}

/// Written last of all, once commands ran in both accounts, and taken away first: without it the
/// sandbox is not offered, however much of it is there.
fn ready(root: &Path) -> PathBuf {
    own(root).join("ready")
}

pub fn set_ready(setup: &Setup) -> Res<()> {
    std::fs::write(ready(&setup.root), &setup.offline).map_err(|e| format!("The setup cannot be finished: {e}"))
}

pub fn unset_ready(root: &Path) -> Res<()> {
    match std::fs::remove_file(ready(root)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("the sandbox cannot be switched off: {e}"))
        }
        _ => Ok(()),
    }
}

pub fn helper_in(root: &Path) -> PathBuf {
    root.join("bin").join("claude-switch-sandbox.exe")
}

fn own(root: &Path) -> PathBuf {
    root.join("user")
}

/// The accounts' passwords, encrypted for this Windows user.
pub fn save_passwords(root: &Path, offline: &str, online: &str) -> Res<()> {
    let text = json!({"offline": offline, "online": online}).to_string();
    let sealed = protect(text.as_bytes(), true)?;
    std::fs::write(own(root).join("accounts"), sealed)
        .map_err(|e| format!("The sandbox accounts' passwords cannot be kept: {e}"))
}

pub fn password(root: &Path, network: bool) -> Res<String> {
    const GONE: &str = "the sandbox accounts' passwords cannot be read; set the sandbox up again in Settings";
    let sealed = std::fs::read(own(root).join("accounts")).map_err(|_| GONE.to_owned())?;
    let text = protect(&sealed, false).map_err(|_| GONE.to_owned())?;
    let v: Value = serde_json::from_slice(&text).map_err(|_| GONE.to_owned())?;
    v[if network { "online" } else { "offline" }].as_str().map(str::to_owned).ok_or_else(|| GONE.to_owned())
}

fn protect(data: &[u8], seal: bool) -> Res<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr().cast_mut() };
    let mut out = CRYPT_INTEGER_BLOB { cbData: 0, pbData: std::ptr::null_mut() };
    use std::ptr::{null, null_mut};
    // SAFETY: the input outlives the call; the output is the system's, copied and freed here.
    unsafe {
        let ok = if seal {
            CryptProtectData(&input, null(), null(), null(), null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            return Err(last("Windows cannot protect the sandbox accounts' passwords"));
        }
        let _free = Local(out.pbData.cast());
        Ok(std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec())
    }
}

/// A folder commands may write in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Open {
    pub path: PathBuf,
    /// A SID of its own that only this folder's commands carry.
    pub sid: String,
    /// Everything in the folder has its permissions. Not yet, when the walk through it was cut
    /// short: it is done again.
    pub whole: bool,
}

/// What the sandbox changed on the user's own files, kept so that removal undoes all of it.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Changes {
    /// The accounts' group, whose entries these are: known here even when it is gone from Windows.
    pub group: String,
    pub folders: Vec<Open>,
    /// Files and folders the accounts may read.
    pub reads: Vec<PathBuf>,
    /// Folders on the way to those, which the accounts may pass through.
    pub passes: Vec<PathBuf>,
}

/// Holds the list of changes for one process at a time.
pub struct Lock(#[allow(dead_code, reason = "held for its lock")] File);

pub fn lock(root: &Path) -> Res<Lock> {
    let f = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(own(root).join("lock"))
        .and_then(|f| f.lock().map(|()| f))
        .map_err(|e| format!("the sandbox's list of folders cannot be locked: {e}"))?;
    Ok(Lock(f))
}

impl Changes {
    pub fn load(root: &Path) -> Res<Changes> {
        let text = match std::fs::read_to_string(own(root).join("changes.json")) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Changes::default()),
            Err(e) => return Err(format!("the sandbox's list of folders cannot be read: {e}")),
        };
        let broken = || "the sandbox's list of folders is damaged".to_owned();
        let v: Value = serde_json::from_str(&text).map_err(|_| broken())?;
        let paths = |k: &str| -> Res<Vec<PathBuf>> {
            let list = v[k].as_array().ok_or_else(broken)?;
            list.iter().map(|p| p.as_str().map(PathBuf::from).ok_or_else(broken)).collect()
        };
        let folders = v["folders"].as_array().ok_or_else(broken)?;
        let folders = folders
            .iter()
            .map(|f| {
                let (path, sid) = (PathBuf::from(f["path"].as_str()?), f["sid"].as_str()?.to_owned());
                Some(Open { path, sid, whole: f["whole"].as_bool()? })
            })
            .collect::<Option<_>>()
            .ok_or_else(broken)?;
        let group = v["group"].as_str().ok_or_else(broken)?.to_owned();
        Ok(Changes { group, folders, reads: paths("reads")?, passes: paths("passes")? })
    }

    /// Written beside and moved into place, so a list is never half there.
    pub fn save(&self, root: &Path) -> Res<()> {
        let folders: Vec<Value> =
            self.folders.iter().map(|f| json!({"path": f.path, "sid": f.sid, "whole": f.whole})).collect();
        let v = json!({"group": self.group, "folders": folders, "reads": self.reads, "passes": self.passes});
        let (new, at) = (own(root).join("changes.new"), own(root).join("changes.json"));
        std::fs::write(&new, v.to_string())
            .and_then(|()| std::fs::rename(&new, &at))
            .map_err(|e| format!("the sandbox's list of folders cannot be saved: {e}"))
    }

    /// The entry of `folder`, made on first use.
    pub fn open(&mut self, folder: &Path) -> Res<usize> {
        let same = |f: &Open| f.path.as_os_str().eq_ignore_ascii_case(folder.as_os_str());
        if let Some(i) = self.folders.iter().position(same) {
            return Ok(i);
        }
        // In the form of a local account's, which nothing else can have: 128 random bits.
        let b: [u8; 16] = random()?;
        let n = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        let sid = format!("S-1-5-21-{}-{}-{}-{}", n(0), n(4), n(8), n(12));
        self.folders.push(Open { path: folder.to_path_buf(), sid, whole: false });
        Ok(self.folders.len() - 1)
    }
}
