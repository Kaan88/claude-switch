//! Folders for tests under the system's temporary folder.
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// `<tag>-<pid>-<n>-<nanos>` under the temporary folder, not created. No other test has it: not
/// one of this run, nor of a run beside it, nor of an earlier run whose process had the same id
/// (Windows soon gives an ended process's id to a new one).
pub(crate) fn unique(tag: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    std::env::temp_dir().join(format!("{tag}-{}-{n}-{nanos}", std::process::id()))
}

/// Writes an executable script at `path` holding `text`, written by a `sh` of its own rather than
/// by this process. Were this process to write it, a program another test thread starts in the
/// same moment could inherit the open file (between its fork and its exec), and starting the
/// script would then fail with "text file busy" (ETXTBSY) until that program has started. A
/// handle of the `sh`, which has ended when this returns, is never inherited by this process's
/// children.
#[cfg(unix)]
pub(crate) fn write_program(path: &Path, text: &str) {
    let status = std::process::Command::new("sh")
        .args(["-c", "printf '%s' \"$2\" >\"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(path)
        .arg(text)
        .stdin(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "{} could not be written", path.display());
}

/// A fixture path written the Windows way, as this system spells it: as is on Windows, and
/// elsewhere without the drive and with `/` (`C:\work\repo` is `/work/repo`).
pub(crate) fn native(windows: &str) -> String {
    if cfg!(windows) {
        return windows.to_string();
    }
    let rest = match windows.as_bytes() {
        [d, b':', ..] if d.is_ascii_alphabetic() => &windows[2..],
        _ => windows,
    };
    rest.replace('\\', "/")
}

/// A [`unique`] folder (not created) that goes, with all it holds, when the test ends, also when
/// it fails.
pub(crate) struct Scratch(PathBuf);

impl Scratch {
    pub(crate) fn new(tag: &str) -> Scratch {
        Scratch(unique(tag))
    }

    /// A created one with a short path, directly in `/tmp`: a Unix socket's path must stay under
    /// 104 bytes on macOS, and its temporary folder (`/var/folders/…/T/`) takes half of that.
    #[cfg(unix)]
    pub(crate) fn short(tag: &str) -> Scratch {
        let long = unique(tag);
        let name = long.file_name().expect("a unique name");
        let scratch = Scratch(Path::new("/tmp").join(name));
        std::fs::create_dir_all(&scratch.0).unwrap();
        scratch
    }

    /// The same, created.
    pub(crate) fn created(tag: &str) -> Scratch {
        let scratch = Scratch::new(tag);
        std::fs::create_dir_all(&scratch.0).unwrap();
        scratch
    }
}

impl Deref for Scratch {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A real-source fixture with one transcript owned by the signed-in Work account and its login
/// settings path, so tests can change the UUID under the same slug without running Claude Code.
pub(crate) fn owner_session(scratch: &Path, id: &str) -> (crate::state::AppState, PathBuf) {
    use claude_switch_core::{Roots, accounts, sessions::ScanCache};
    let roots = Roots { home: scratch.join("home"), appdata: scratch.join("appdata") };
    let cwd = scratch.join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    let mut app = crate::state::AppState::new(crate::source::Source::Real(roots.clone()), None, Default::default());
    let folder = roots.primary_cli_dir().join("projects").join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let work = accounts::add_sharing(&roots, &mut app.config, "Work", true).unwrap();
    std::fs::create_dir_all(&work.cli_dir).unwrap();
    // The login check only tests the marker's existence. Create it without opening that path.
    let marker = work.cli_dir.join("fixture-marker");
    std::fs::write(&marker, "").unwrap();
    std::fs::rename(marker, work.cli_dir.join(".credentials.json")).unwrap();
    let login = accounts::claude_json(&roots, &work);
    std::fs::write(&login, r#"{"oauthAccount":{"accountUuid":"u-work"}}"#).unwrap();
    let user = serde_json::json!({
        "type": "user", "cwd": cwd, "entrypoint": "cli", "message": {"role": "user", "content": "hi"}
    });
    std::fs::write(
        folder.join(format!("{id}.jsonl")),
        format!("{user}\n{{\"type\":\"session-owner\",\"accountUuid\":\"u-work\"}}\n"),
    )
    .unwrap();
    let scan = app.source.scan(&app.config, &mut ScanCache::default());
    app.apply_scan(scan);
    app.refresh_launch_profiles_for_test();
    (app, login)
}

/// A session and its untouched copy as Claude Code 2.1.332 wrote them, under these ids. The
/// original ends where the copy was made. What `/fork` alone writes, to tell its background copy
/// where it comes from, is left out: Switch opens its copies with `--fork-session`, and real ones
/// do not have it.
pub(crate) fn recorded_fork(original: &str, copy: &str) -> (String, String) {
    const FROM: &str = "b251c8e6-184e-48ea-a1db-c43a9618612d";
    const TO: &str = "d356e845-f0ad-412a-a14a-bd7e652ebc66";
    let old = include_str!(
        "../../../crates/core/src/transcript/fixtures/fork-2.1.332/b251c8e6-184e-48ea-a1db-c43a9618612d.jsonl"
    );
    let new = include_str!(
        "../../../crates/core/src/transcript/fixtures/fork-2.1.332/d356e845-f0ad-412a-a14a-bd7e652ebc66.jsonl"
    );
    let named = |line: &str| format!("{}\n", line.replace(FROM, original).replace(TO, copy));
    let old: String = old.lines().take_while(|line| !line.contains("<command-name>/fork")).map(named).collect();
    let new: String = new.lines().filter(|line| !line.contains("<fork-source>")).map(named).collect();
    assert!(old.contains("alpha") && new.contains("requestSessionId") && !old.contains("requestSessionId"));
    (old, new)
}

/// A made-up session and its untouched copy, in the shape `--fork-session` gives newer copies: the
/// name once and not after every turn, the results of calls made together in one line with the
/// rest, and a file snippet that also says how its path is shown.
pub(crate) fn made_up_fork(original: &str, copy: &str) -> (Vec<serde_json::Value>, Vec<serde_json::Value>) {
    use serde_json::json;
    let name = |id: &str| json!({"type":"custom-title","customTitle":"Parser","sessionId":id});
    let call = |uuid: &str, parent: &str, id: &str| {
        json!({"type":"assistant","uuid":uuid,"parentUuid":parent,"message":{"role":"assistant","content":[
            {"type":"tool_use","id":id,"name":"Read","input":{"file_path":format!("{id}.txt")}}]}})
    };
    let result = |uuid: &str, call: &str, id: &str| {
        json!({"type":"user","uuid":uuid,"parentUuid":call,"sourceToolAssistantUUID":call,"message":{"role":"user",
            "content":[{"type":"tool_result","tool_use_id":id,"content":format!("text of {id}")}]}})
    };
    let mut chat = vec![
        json!({"type":"user","uuid":"u1","parentUuid":null,"message":{"role":"user","content":"Read both."}}),
        call("c1", "u1", "one"),
        call("c2", "c1", "two"),
        result("r1", "c1", "one"),
        result("r2", "c2", "two"),
        json!({"type":"attachment","uuid":"e1","parentUuid":"r2",
            "attachment":{"type":"edited_text_file","filename":"/w/src/one.txt","snippet":"1 one"}}),
        json!({"type":"assistant","uuid":"a1","parentUuid":"e1","message":{"role":"assistant",
            "content":[{"type":"text","text":"Both read."}]}}),
    ];
    for record in &mut chat {
        record["sessionId"] = json!(original);
        record["cwd"] = json!("/w");
    }
    let mut copied = chat.clone();
    for record in &mut copied {
        record["forkedFrom"] = json!({"sessionId":original,"messageUuid":record["uuid"]});
        record["sessionId"] = json!(copy);
    }
    copied[3]["parentUuid"] = json!("c2");
    copied[4]["parentUuid"] = json!("r1");
    copied[5]["attachment"]["displayPath"] = json!("src/one.txt");
    copied.push(name(copy));
    chat.insert(1, name(original));
    chat.insert(5, name(original));
    chat.push(name(original));
    (chat, copied)
}

/// Records as a transcript has them.
pub(crate) fn lines(records: &[serde_json::Value]) -> String {
    records.iter().map(|record| format!("{record}\n")).collect()
}

#[test]
fn a_scratch_folder_is_its_own_and_goes_when_dropped() {
    let (a, b) = (Scratch::created("cs-scratch"), Scratch::new("cs-scratch"));
    assert_ne!(*a, *b);
    std::fs::write(a.join("file"), "x").unwrap();
    let path = a.to_path_buf();
    drop(a);
    assert!(!path.exists());
}
