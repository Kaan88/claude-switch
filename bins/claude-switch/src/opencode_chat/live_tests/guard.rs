//! Only live.py supplies this manifest, after checking each private child's PID and paths.
//! No discovery or HTTP probe is allowed to decide whether a registration is safe.
use super::*;
use std::{env, fs};

fn canonical(path: &Path) -> PathBuf {
    let path = fs::canonicalize(path).expect("missing private test path");
    // Git for Windows requires drive paths for the snapshot workspace.
    #[cfg(windows)]
    if let Some(drive) = path.to_str().and_then(|s| s.strip_prefix(r"\\?\"))
        && drive.as_bytes().get(1) == Some(&b':')
    {
        return PathBuf::from(drive);
    }
    path
}

fn exact(path: PathBuf) -> PathBuf {
    assert!(path.is_absolute() && canonical(&path) == path, "redirected private test path");
    path
}

fn root(run: &Value, child: &Value) -> PathBuf {
    let temp = exact(PathBuf::from(run["temp"].as_str().unwrap()));
    let root = exact(PathBuf::from(child["root"].as_str().unwrap()));
    assert_eq!(root.parent(), Some(temp.as_path()));
    let prefix = if cfg!(windows) { "oc-" } else { "opencode-record-" };
    assert!(root.file_name().unwrap().to_str().unwrap().starts_with(prefix));
    root
}

fn loopback(url: &str) -> bool {
    url.strip_prefix("http://127.0.0.1:")
        .and_then(|port| port.parse::<u16>().ok())
        .is_some_and(|p| p > 0 && url == format!("http://127.0.0.1:{p}"))
}

fn matches_child(run: &Value, child: &Value, reg: &Value) -> bool {
    run["token"].as_str().is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        && reg["run"] == run["token"]
        && reg["root"] == child["root"]
        && child["pid"].as_u64().is_some_and(|pid| pid > 0)
        && reg["pid"] == child["pid"]
        && child["url"].as_str().is_some_and(loopback)
        && reg["url"] == child["url"]
}

fn checked(run: &Value, child: &Value, name: &str) -> (PathBuf, PathBuf) {
    let dir = root(run, child);
    let path = exact(dir.join(name));
    let reg: Value = serde_json::from_slice(&fs::read(&path).unwrap()).expect("invalid registration");
    assert!(matches_child(run, child, &reg), "registration does not match this runner's verified child");
    if child == &run["main"] {
        let password = env::var("OPENCODE_PASSWORD").expect("missing private server password");
        assert!(
            !password.is_empty() && reg["password"].as_str() == Some(password.as_str()),
            "wrong private server password"
        );
    }
    (path, exact(dir.join("workspace")))
}

fn manifest() -> Value {
    let raw = env::var("OPENCODE_LIVE_RUN").expect("run through tools/opencode-record/live.py");
    let run: Value = serde_json::from_str(&raw).expect("invalid live run manifest");
    let dir = root(&run, &run["main"]);
    let data = if cfg!(windows) { "d" } else { "xdg_data" };
    for (key, relative) in [
        ("HOME", "home"),
        ("USERPROFILE", "home"),
        ("APPDATA", "appdata"),
        ("LOCALAPPDATA", "localappdata"),
        ("XDG_CONFIG_HOME", "xdg_config"),
        ("XDG_CACHE_HOME", "xdg_cache"),
        ("XDG_STATE_HOME", "xdg_state"),
        ("XDG_DATA_HOME", data),
        ("OPENCODE_CONFIG_DIR", "config"),
        ("MAGIC_CONTEXT_STORAGE_DIR", "magic-context"),
        ("TEMP", "tmp"),
        ("TMP", "tmp"),
        ("TMPDIR", "tmp"),
        ("BUN_INSTALL_CACHE_DIR", "bun-cache"),
        ("NPM_CONFIG_CACHE", "npm-cache"),
        ("GIT_CONFIG_GLOBAL", "home/.gitconfig"),
    ] {
        let expected = exact(dir.join(relative));
        assert!(env::var_os(key).as_deref().map(Path::new) == Some(&expected), "missing or non-private {key}");
    }
    let db = exact(dir.join(data).join("opencode.db"));
    assert!(env::var_os("OPENCODE_DB").as_deref() == Some(db.as_os_str()), "wrong private DB");
    for key in [
        "GIT_CONFIG_NOSYSTEM",
        "OPENCODE_DISABLE_AUTOUPDATE",
        "OPENCODE_DISABLE_MODELS_FETCH",
        "OPENCODE_DISABLE_FREE_MODELS",
        "OPENCODE_DISABLE_CLAUDE_CODE",
        "OPENCODE_DISABLE_FILEWATCHER",
        "OPENCODE_DISABLE_PROJECT_CONFIG",
    ] {
        assert!(env::var(key).as_deref() == Ok("1"), "missing isolation flag {key}");
    }
    checked(&run, &run["main"], "service.json");
    run
}

pub(super) fn server(role: &str) -> (PathBuf, PathBuf) {
    let run = manifest();
    checked(&run, &run[role], "service.json")
}

pub(super) fn control() -> String {
    let run = manifest();
    let url = run["control"].as_str().unwrap();
    assert!(loopback(url));
    url.to_owned()
}

pub(super) fn cold(child: &Value) -> (PathBuf, PathBuf) {
    checked(&manifest(), child, "service.json")
}

pub(super) fn publish_restart(child: &Value) {
    let run = manifest();
    let (original, _) = checked(&run, &run["crash"], "service.json");
    assert_eq!(child["root"], run["crash"]["root"]);
    let (replacement, _) = checked(&run, child, "restart.json");
    fs::rename(replacement, original).expect("publish verified registration");
}

pub(super) fn magic_storage() -> PathBuf {
    let run = manifest();
    assert_eq!(run["plugin"], "@cortexkit/opencode-magic-context@0.49.143");
    root(&run, &run["main"]).join("magic-context")
}

pub(super) fn binary(reg: &Path) -> PathBuf {
    let run = manifest();
    assert_eq!(reg, root(&run, &run["main"]).join("service.json"));
    exact(PathBuf::from(run["binary"].as_str().unwrap()))
}

#[test]
fn rejects_stale_redirected_and_unbound_registrations() {
    let run = json!({"token":"a".repeat(64)});
    let child = json!({"root":"private","url":"http://127.0.0.1:1234","pid":17});
    let mut reg = child.clone();
    assert!(!matches_child(&run, &child, &reg));
    reg["run"] = run["token"].clone();
    assert!(matches_child(&run, &child, &reg));
    for (key, bad) in [
        ("run", json!("b".repeat(64))),
        ("root", json!("other")),
        ("pid", json!(18)),
        ("url", json!("http://127.0.0.1:5432")),
    ] {
        let mut changed = reg.clone();
        changed[key] = bad;
        assert!(!matches_child(&run, &child, &changed));
    }
    for url in ["http://127.0.0.1:0", "http://127.0.0.1:1234@other", "http://localhost:1234"] {
        assert!(!loopback(url));
    }
}
