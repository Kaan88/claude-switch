use super::*;
use crate::util::testing::{TempDir, config_with, put};

fn pair(old: &str, new: &str) -> Pair {
    Pair { old: old.into(), new: new.into() }
}

#[test]
fn the_home_is_found_on_each_system() {
    assert_eq!(home_of(r"C:\Users\kaank\Desktop\x").as_deref(), Some(r"C:\Users\kaank"));
    assert_eq!(home_of("c:/users/Kaan/x").as_deref(), Some(r"c:\users\Kaan"));
    assert_eq!(home_of("/home/kaan/src/x").as_deref(), Some("/home/kaan"));
    assert_eq!(home_of("/Users/kaan").as_deref(), Some("/Users/kaan"));
    assert_eq!(home_of("/root/x").as_deref(), Some("/root"));
    assert_eq!(home_of(r"D:\work\x"), None);
    assert_eq!(home_of("/srv/x"), None);
}

#[test]
fn the_most_common_cwd_is_the_old_folder() {
    let t = TempDir::new("imp-cwd");
    let file = t.0.join("a.jsonl");
    let lines = [
        r#"{"type":"user","cwd":"C:\\Users\\kaank\\Desktop\\x\\sub"}"#,
        r#"{"type":"user","cwd":"C:\\Users\\kaank\\Desktop\\x"}"#,
        r#"{"type":"summary"}"#,
        r#"{"type":"assistant", "cwd": "C:\\Users\\kaank\\Desktop\\x"}"#,
        "not json at all",
    ];
    put(&file, &lines.join("\n"));
    assert_eq!(old_folder(&file).as_deref(), Some(r"C:\Users\kaank\Desktop\x"));
}

#[test]
fn windows_to_linux_moves_paths_and_separators() {
    let pairs = [pair(r"C:\Users\kaank\Desktop\x", "/home/kaan/src/x"), pair(r"C:\Users\kaank", "/home/kaan")];
    let note =
        r"Edit `C:\Users\kaank\Desktop\x\src\main.rs` and c:/users/KAANK/notes.md, then C:\Users\kaank\Desktop\xy.";
    assert_eq!(
        rewrite_paths(note, &pairs),
        "Edit `/home/kaan/src/x/src/main.rs` and /home/kaan/notes.md, then /home/kaan/Desktop/xy."
    );
    // Nothing else left: no line at the top.
    assert_eq!(check_note(note, &pairs, false), rewrite_paths(note, &pairs));
}

#[test]
fn a_path_already_in_its_new_form_under_the_old_folder_is_left_alone() {
    let pairs = [pair("/home/kaan", "/home/kaan/imported"), pair(r"D:\work", r"D:\work\restored")];
    assert_eq!(rewrite_paths("/home/kaan/imported/src/a.rs", &pairs), "/home/kaan/imported/src/a.rs");
    assert_eq!(rewrite_paths("/home/kaan/src/a.rs", &pairs), "/home/kaan/imported/src/a.rs");
    assert_eq!(
        rewrite_paths(r"D:\work\restored\a.rs and D:\work\b.rs", &pairs),
        r"D:\work\restored\a.rs and D:\work\restored\b.rs"
    );
    // A shorter new prefix (the home pair) does not stop a longer old one (the project's).
    let pairs = [pair("/home/kaan/src/x", "/home/kaan/work/x"), pair("/home/kaan", "/home/kaan")];
    assert_eq!(rewrite_paths("/home/kaan/src/x/a.rs", &pairs), "/home/kaan/work/x/a.rs");
}

#[test]
fn the_longest_prefix_wins_and_a_name_must_end_there() {
    let pairs = [pair(r"C:\Users\kaank", "/home/kaan"), pair(r"C:\Users\kaank\Desktop\x", "/work/x")];
    assert_eq!(rewrite_paths(r"C:\Users\kaank\Desktop\x\a.rs", &pairs), "/work/x/a.rs");
    assert_eq!(rewrite_paths(r"C:\Users\kaank\Desktop\x.rs", &pairs), "/home/kaan/Desktop/x.rs");
    assert_eq!(rewrite_paths(r"C:\Users\kaankx\a", &pairs), r"C:\Users\kaankx\a");
    // A sentence's full stop ends the path.
    assert_eq!(rewrite_paths(r"in C:\Users\kaank\Desktop\x.", &pairs), "in /work/x.");
}

#[test]
fn linux_paths_are_case_sensitive_and_get_backslashes_on_windows() {
    let pairs = [pair("/home/kaan/src/x", r"C:\Users\kaank\x"), pair("/home/kaan", r"C:\Users\kaank")];
    assert_eq!(rewrite_paths("see /home/kaan/src/x/a/b.rs", &pairs), r"see C:\Users\kaank\x\a\b.rs");
    assert_eq!(rewrite_paths("/home/Kaan/src", &pairs), "/home/Kaan/src");
    // A path inside a longer one is not touched.
    assert_eq!(rewrite_paths("/srv/home/kaan/a", &pairs), "/srv/home/kaan/a");
}

#[test]
fn an_unmapped_old_path_puts_one_line_on_top() {
    let pairs = [pair(r"C:\Users\kaank\Desktop\x", "/home/kaan/x"), pair(r"C:\Users\kaank", "/home/kaan")];
    let note = r"Build in C:\Users\kaank\Desktop\x; the SDK is in D:\tools\sdk.";
    let checked = check_note(note, &pairs, false);
    assert_eq!(
        checked,
        "Imported from Windows: `C:\\Users\\kaank\\Desktop\\x` is now `/home/kaan/x`; other Windows paths may not exist here.\n\nBuild in /home/kaan/x; the SDK is in D:\\tools\\sdk."
    );
    let pairs = [pair("/home/kaan/x", r"C:\Users\kaank\x"), pair("/home/kaan", r"C:\Users\kaank")];
    let checked = check_note("Logs in /var/log/x.log, code in /home/kaan/x/a.rs", &pairs, true);
    assert!(checked.starts_with("Imported from Linux: `/home/kaan/x` is now `C:\\Users\\kaank\\x`;"), "{checked}");
    assert!(checked.ends_with(r"code in C:\Users\kaank\x\a.rs"));
}

#[test]
fn windows_to_windows_for_another_user() {
    let pairs = [pair(r"C:\Users\anna\proj", r"C:\Users\kaank\proj"), pair(r"C:\Users\anna", r"C:\Users\kaank")];
    let note = r"Open C:/Users/ANNA/proj/a.txt and C:\Users\anna\.config, keep D:\data.";
    let checked = check_note(note, &pairs, true);
    assert_eq!(checked, r"Open C:\Users\kaank\proj\a.txt and C:\Users\kaank\.config, keep D:\data.");
    // Without the home pair, the old user's other folders are left and said.
    let checked = check_note(r"See C:\Users\anna\Documents\b.txt", &pairs[..1], true);
    assert!(checked.starts_with("Imported from another Windows account: "), "{checked}");
}

#[test]
fn the_suggested_folder_is_the_moved_one_when_it_exists() {
    let t = TempDir::new("imp-suggest");
    let home = t.0.join("me");
    std::fs::create_dir_all(home.join("proj")).unwrap();
    let (pair, folder) = suggest("/home/kaan/proj", &home);
    assert_eq!(pair.unwrap().old, "/home/kaan");
    assert_eq!(folder, PathBuf::from(rewrite_paths("/home/kaan/proj", &[pair_to(&home)])));
    assert!(folder.is_dir());
    let (_, folder) = suggest("/home/kaan/gone", &home);
    assert_eq!(folder, home);
}

fn pair_to(home: &Path) -> Pair {
    pair("/home/kaan", &home.to_string_lossy())
}

#[test]
fn a_foreign_claude_folder_is_scanned_as_the_main_window_does() {
    let t = TempDir::new("imp-scan");
    let roots = t.roots();
    let config = config_with(&roots, &[]);
    let copied = t.0.join("copied").join(".claude");
    let line = |text: &str| {
        serde_json::json!({"type":"user","cwd":"/home/kaan/src/x","sessionId":"s","entrypoint":"cli",
            "message":{"role":"user","content":text}})
        .to_string()
    };
    put(
        &copied.join("projects/-home-kaan-src-x/11111111-2222-3333-4444-555555555555.jsonl"),
        &(line("Fix the parser") + "\n"),
    );
    put(
        &copied.join("projects/-home-kaan-src-x/66666666-2222-3333-4444-555555555555.jsonl"),
        &(r#"{"type":"custom-title","customTitle":"Named one"}"#.to_owned() + "\n" + &line("hi") + "\n"),
    );
    put(
        &copied.join("projects/-home-kaan-src-x/77777777-2222-3333-4444-555555555555.jsonl"),
        &(line("owned") + "\n" + r#"{"type":"session-owner","accountUuid":"u-import"}"# + "\n"),
    );
    put(&copied.join(".credentials.json"), "{}");
    let listing = |dir: &Path| -> Vec<String> {
        let mut all: Vec<_> = walk(dir);
        all.sort();
        all
    };
    let before = listing(&copied);
    for picked in [copied.clone(), copied.join("projects")] {
        let mut found = scan_folder(&picked, &config).unwrap();
        found.sort_by(|a, b| a.title.cmp(&b.title));
        let titles: Vec<_> = found.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(titles, ["Fix the parser", "Named one", "owned"]);
        assert_eq!(found[0].cwd, PathBuf::from("/home/kaan/src/x"));
        // Import never launches these: owner discovery (up to MiB of reads per large transcript)
        // is skipped, on the window's thread.
        assert!(found.iter().all(|s| s.owner_uuid.is_none()));
    }
    assert_eq!(listing(&copied), before, "nothing was written in the picked folder");
    assert!(scan_folder(&t.0, &config).is_err());
}

fn walk(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        out.push(e.path().to_string_lossy().into_owned());
        if e.path().is_dir() {
            out.extend(walk(&e.path()));
        }
    }
    out
}

#[test]
fn the_prompt_names_every_pair() {
    let pairs = [pair(r"C:\x", "/home/k/x"), pair(r"C:\Users\k", "/home/k")];
    let text = prompt_note(&pairs, false);
    assert!(text.contains(r"`C:\x` is now `/home/k/x`; `C:\Users\k` is now `/home/k`"));
    assert!(text.contains("with `/` separators"));
}
