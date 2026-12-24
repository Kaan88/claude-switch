use super::*;
use crate::util::testing::{TempDir, config_with, log_in, put};
const ID: &str = "01234567-89ab-cdef-0123-456789abcdef";
const COPY: &str = "11111111-2222-4333-8444-555555555555";

fn session(cwd: &Path) -> Session {
    Session {
        id: ID.into(),
        kind: crate::SessionKind::Claude,
        title: "T".into(),
        last_prompt: String::new(),
        grouping: Default::default(),
        turn_ended: false,
        code_mode: false,
        answered: false,
        transcript_ms: 0,
        cwd: cwd.to_path_buf(),
        branch: None,
        last_active_ms: 0,
        bytes: 3 * 1024 * 1024,
        last_app: App::Cli,
        desktop_id: None,
        desktop_account: None,
        archived: false,
        worker: false,
        file: PathBuf::new(),
        owner_uuid: None,
        model: None,
        endpoint: None,
        endpoint_id: None,
    }
}

fn setup(t: &TempDir) -> (Roots, Config) {
    let roots = t.roots();
    let config = config_with(&roots, &[("work", "Work")]);
    for a in &config.accounts {
        log_in(&roots, a);
    }
    (roots, config)
}

#[test]
fn first_secondary_sign_in_seeds_mcp_and_creates_shared_projects_before_launch() {
    let t = TempDir::new("launch-first-secondary");
    let roots = t.roots();
    put(&roots.home.join(".claude.json"), r#"{"mcpServers":{"one":{}},"oauthAccount":{"private":true}}"#);
    let mut config = crate::config::load(&roots);
    let work = crate::accounts::add(&roots, &mut config, "Work").unwrap();
    let main_projects = roots.primary_cli_dir().join("projects");
    assert!(!main_projects.exists());
    assert_eq!(login(&roots, &config, &work.slug).unwrap().args, ["auth", "login"]);
    assert_eq!(read_json(&work.cli_dir.join(".claude.json")), Some(json!({"mcpServers":{"one":{}}})));
    assert_eq!(
        std::fs::canonicalize(main_projects).unwrap(),
        std::fs::canonicalize(work.cli_dir.join("projects")).unwrap()
    );
}

#[test]
fn separate_secondary_projects_allow_only_reachable_transcripts_and_are_never_replaced() {
    let t = TempDir::new("launch-separate-projects");
    let (roots, config) = setup(&t);
    let mut s = session(&t.0);
    let work_projects = config.accounts[1].cli_dir.join("projects");
    s.file = roots.primary_cli_dir().join("projects/project").join(format!("{ID}.jsonl"));
    put(&s.file, "main data");
    let work_file = work_projects.join("project").join(format!("{ID}.jsonl"));
    put(&work_file, "work data");
    assert!(resume(&roots, &config, &s, "work", App::Cli, &[]).is_err());
    assert!(new_session(&roots, &config, "work", App::Cli, &t.0).is_err());
    s.file = work_file.clone();
    assert!(resume(&roots, &config, &s, "work", App::Cli, &[]).is_ok());
    assert!(resume(&roots, &config, &s, "main", App::Cli, &[]).is_err());
    assert_eq!(std::fs::read_to_string(work_file).unwrap(), "work data");
}

#[test]
fn a_copy_forks_the_session_also_while_it_runs_but_needs_a_login() {
    let t = TempDir::new("lau-fork");
    let (roots, config) = setup(&t);
    let folder = t.0.join("kweb-mail");
    std::fs::create_dir_all(&folder).unwrap();
    let s = session(&folder);
    // A running original and a start a moment ago do not stop a copy.
    note_launch(&roots, &s.id, "main");
    let l = fork(&roots, &config, &s, "main", COPY).unwrap();
    assert_eq!(l.program, PathBuf::from("claude"));
    assert_eq!(l.args, ["--resume", ID, "--fork-session", "--session-id", COPY]);
    assert!(fork(&roots, &config, &s, "main", ID).is_err());
    assert!(fork(&roots, &config, &s, "main", "--bad").is_err());
    assert_eq!(l.cwd.as_deref(), Some(folder.as_path()));
    assert_eq!(l.place, Place::Terminal);
    assert_eq!(l.label, "Main · kweb-mail · Copy");
    assert_eq!(l.env_remove[0], "CLAUDE_CONFIG_DIR");
    let w = fork(&roots, &config, &s, "work", COPY).unwrap();
    assert_eq!(w.env.get("CLAUDE_CONFIG_DIR"), Some(&config.accounts[1].cli_dir.to_string_lossy().into_owned()));
    assert_eq!(w.label, "Work · kweb-mail · Copy");
    // The copy is not noted as a start of the original.
    let history = std::fs::read_to_string(roots.appdata.join("claude-switch").join("history.json")).unwrap();
    assert_eq!(history.matches(ID).count(), 1);
    std::fs::remove_file(config.accounts[1].cli_dir.join(".credentials.json")).unwrap();
    assert_eq!(fork(&roots, &config, &s, "work", COPY), Err(Refusal::NotLoggedIn("Work".into(), "work".into())));
    assert!(matches!(fork(&roots, &config, &s, "nobody", COPY), Err(Refusal::NoSuchAccount(_))));
}

#[test]
fn a_shell_gets_no_session_identity_and_no_config_folder() {
    let t = TempDir::new("lau-shell");
    let l = shell(&t.0);
    assert_eq!(l.env_remove[0], "CLAUDE_CONFIG_DIR");
    assert_eq!(l.env_remove[1..], SESSION_VARS);
    assert!(l.env.is_empty());
    assert_eq!(l.place, Place::Terminal);
}

#[test]
fn a_session_running_anywhere_is_refused() {
    let t = TempDir::new("lau-running");
    let (roots, config) = setup(&t);
    let s = session(&t.0);
    let running = [Running {
        session_id: s.id.clone(),
        pid: 42,
        app: App::Desktop,
        account: "work".into(),
        cwd: PathBuf::new(),
        version: None,
    }];
    for app in [App::Cli, App::Desktop] {
        for account in ["main", "work"] {
            let r = resume(&roots, &config, &s, account, app, &running);
            assert_eq!(r, Err(Refusal::AlreadyRunning(running[0].clone())));
        }
    }
    let text = Refusal::AlreadyRunning(running[0].clone()).to_string();
    assert!(text.contains("the desktop app") && !text.contains("42"));
}

#[test]
fn the_first_account_removes_the_config_variable_and_a_further_one_sets_it() {
    let t = TempDir::new("lau-env");
    let (roots, mut config) = setup(&t);
    config.keep_background_shells = false; // these look at the account's own variables
    let folder = t.0.join("kweb-mail");
    std::fs::create_dir_all(&folder).unwrap();
    let s = session(&folder);
    let main = resume(&roots, &config, &s, "main", App::Cli, &[]).unwrap();
    assert_eq!(main.program, PathBuf::from("claude"));
    assert_eq!(main.args, ["--resume", ID]);
    // The real folder: macOS's temp folder is reached through a link.
    assert_eq!(main.cwd, crate::config::resolve_trust_dir(&folder));
    assert!(main.cwd.is_some());
    assert!(main.env.is_empty());
    assert_eq!(main.env_remove[0], "CLAUDE_CONFIG_DIR");
    assert_eq!(main.env_remove[1..], SESSION_VARS);
    assert_eq!(main.place, Place::Terminal);
    assert_eq!(main.label, "Main · kweb-mail · Resume");
    let work = resume(&roots, &config, &s, "work", App::Cli, &[]).unwrap();
    assert_eq!(work.args, ["--resume", ID]);
    assert_eq!(work.env.get("CLAUDE_CONFIG_DIR"), Some(&config.accounts[1].cli_dir.to_string_lossy().into_owned()));
    assert_eq!(work.env_remove, SESSION_VARS);
}

/// The first account's desktop app is the default profile, which Windows' handler for `claude:`
/// links starts: the CLI's `--desktop --resume` reaches it.
#[test]
fn the_first_account_resumes_in_the_desktop_app_through_the_cli() {
    let t = TempDir::new("lau-desk-main");
    let (roots, mut config) = setup(&t);
    config.keep_background_shells = false; // these look at the account's own variables
    let main = resume(&roots, &config, &session(&t.0), "main", App::Desktop, &[]).unwrap();
    assert_eq!(main.program, PathBuf::from("claude"));
    assert_eq!(main.args, ["--desktop", "--resume", ID]);
    assert_eq!(main.place, Place::Detached);
    assert!(main.env.is_empty());
}

/// A further account's `claude --desktop --resume` would open the link in the default profile (the
/// first account's window): its own desktop app is started with its data folder and the link.
#[cfg(windows)]
#[test]
fn a_further_account_resumes_in_its_own_desktop_app() {
    let t = TempDir::new("lau-desk-work");
    let (roots, config) = setup(&t);
    let work = resume(&roots, &config, &session(&t.0), "work", App::Desktop, &[]).unwrap();
    assert!(is_desktop_request(&work), "the verified installed executable, never `claude`");
    assert_eq!(
        work.args,
        [
            format!("--user-data-dir={}", config.accounts[1].desktop_dir.display()),
            "--".to_owned(),
            format!("claude://resume?session={ID}"),
        ]
    );
    assert_eq!(work.place, Place::Detached);
    assert!(work.cwd.is_none());
    // The app's Code tab works in the standard CLI folder, as "Open Desktop as this account".
    assert!(work.env.is_empty());
    assert!(work.env_remove.iter().any(|name| name == "CLAUDE_CONFIG_DIR"));
    assert!(!work.args.iter().any(|a| a == "--desktop"), "no CLI handoff, so no terminal-only worker");
    // Still refused as before: a running session, an invalid id.
    let running = [Running {
        session_id: ID.into(),
        pid: 1,
        app: App::Cli,
        account: "main".into(),
        cwd: t.0.clone(),
        version: None,
    }];
    assert!(matches!(
        resume(&roots, &config, &session(&t.0), "work", App::Desktop, &running),
        Err(Refusal::AlreadyRunning(_))
    ));
}

#[test]
fn no_launch_passes_on_a_sessions_identity_or_login() {
    let t = TempDir::new("lau-identity");
    let (roots, config) = setup(&t);
    for account in ["main", "work"] {
        #[allow(unused_mut)] // the desktop app's launch is Windows-only
        let mut launches = vec![
            resume(&roots, &config, &session(&t.0), account, App::Cli, &[]).unwrap(),
            new_session(&roots, &config, account, App::Cli, &t.0).unwrap(),
            login(&roots, &config, account).unwrap(),
            fork(&roots, &config, &session(&t.0), account, COPY).unwrap(),
            shell(&t.0),
        ];
        #[cfg(windows)]
        launches.push(resume(&roots, &config, &session(&t.0), account, App::Desktop, &[]).unwrap());
        #[cfg(windows)]
        launches.push(desktop_launch(PathBuf::from("Claude.exe"), find_account(&config, account).unwrap()));
        for l in launches {
            for var in [
                "CLAUDE_CODE_OAUTH_TOKEN",
                "ANTHROPIC_API_KEY",
                "ANTHROPIC_AUTH_TOKEN",
                "CLAUDECODE",
                "CLAUDE_CODE_ENTRYPOINT",
                "CLAUDE_CODE_SESSION_ID",
                "CLAUDE_CODE_HOST_SESSION_ID",
                "CLAUDE_CODE_ACCOUNT_UUID",
                "CLAUDE_CODE_ORGANIZATION_UUID",
                "CLAUDE_CODE_MESSAGING_SOCKET",
                "CLAUDE_CODE_MESSAGING_TOKEN",
                "CLAUDE_CODE_CHILD_SESSION",
                "CLAUDE_CODE_EXECPATH",
            ] {
                assert!(l.env_remove.iter().any(|v| v == var), "{} keeps {var}", l.label);
            }
        }
    }
}

#[test]
fn provider_prefix_rules_are_case_insensitive_and_forward_compatible() {
    for name in ["Anthropic_Base_URL", "anthropic_FUTURE", "cLaUdE_code_use_BEDROCK", "CLAUDE_CONFIG_DIR", "claudecode"]
    {
        assert!(scrub_name(OsStr::new(name)), "{name}");
    }
    for name in ["PATH", "X_CLAUDE_CONFIG_DIR", "ANTHROPICS", "CLAUDECODES"] {
        assert!(!scrub_name(OsStr::new(name)), "{name}");
    }
}

/// zsh names every command after an exported `ARGV0`: the AppImage's own must not reach a tab.
#[test]
fn on_linux_the_appimages_own_variables_reach_no_child() {
    for name in ["ARGV0", "APPDIR", "APPIMAGE", "OWD"] {
        assert_eq!(scrub_name(OsStr::new(name)), cfg!(target_os = "linux"), "{name}");
    }
    for name in ["argv0", "APPDIRS", "OWDX", "XDG_DATA_DIRS"] {
        assert!(!scrub_name(OsStr::new(name)), "{name}");
    }
}

#[test]
fn a_session_opened_a_moment_ago_is_refused() {
    let t = TempDir::new("lau-moment");
    let (roots, config) = setup(&t);
    let s = session(&t.0);
    let again = |account: &str, app: App| resume(&roots, &config, &s, account, app, &[]);
    let noted_at = |at: u64| {
        write_json(&history_file(&roots), &json!({(ID): {"account": "main", "at": at}})).unwrap();
    };
    let refusal = Err(Refusal::Invalid("This session was opened a moment ago. Give it a few seconds to start.".into()));
    noted_at(now_ms() - 5_000);
    assert_eq!(again("main", App::Cli), refusal);
    assert_eq!(again("work", App::Desktop), refusal);
    noted_at(now_ms() - 21_000);
    assert!(again("main", App::Cli).is_ok());
    noted_at(now_ms() + 3_600_000);
    assert!(again("main", App::Cli).is_ok(), "a time far ahead does not lock the session");
    note_starting(&roots, &s.id, "work");
    assert_eq!(again("main", App::Cli), refusal);
    assert_eq!(last_account(&roots, &config, &s).as_deref(), Some("work"));
    noted_at(0);
    note_launch(&roots, &s.id, "main");
    assert_eq!(again("main", App::Cli), refusal, "the same account again still records the new time");
    // A move between engines: Switch ended the process itself and saw it gone.
    let moved = resume_moved(&roots, &config, &s, "main", &[]).unwrap();
    assert_eq!(moved.args, ["--resume", ID]);
}

#[test]
fn the_old_history_format_is_still_read() {
    let t = TempDir::new("lau-old-history");
    let (roots, config) = setup(&t);
    let s = session(&t.0);
    put(&history_file(&roots), &json!({(ID): "work", "other": "main"}).to_string());
    assert_eq!(last_account(&roots, &config, &s).as_deref(), Some("work"));
    assert!(resume(&roots, &config, &s, "work", App::Cli, &[]).is_ok());
    note_starting(&roots, "new-one", "main");
    assert_eq!(last_account(&roots, &config, &s).as_deref(), Some("work"), "older entries stay as they were");
}

#[test]
fn non_uuid_transcript_stems_never_reach_resume_or_fork() {
    let t = TempDir::new("lau-stem");
    let (roots, config) = setup(&t);
    let mut s = session(&t.0);
    s.id = "not-a-uuid".into();
    assert!(matches!(resume(&roots, &config, &s, "main", App::Cli, &[]), Err(Refusal::Invalid(_))));
    assert!(matches!(fork(&roots, &config, &s, "main", COPY), Err(Refusal::Invalid(_))));
}

#[test]
fn a_gone_folder_resumes_in_the_home_folder_and_a_missing_login_is_refused() {
    let t = TempDir::new("lau-home");
    let (roots, mut config) = setup(&t);
    let s = session(&t.0.join("gone"));
    let home = crate::config::resolve_trust_dir(&roots.home).unwrap();
    assert_eq!(resume(&roots, &config, &s, "main", App::Cli, &[]).unwrap().cwd, Some(home));
    assert!(matches!(resume(&roots, &config, &s, "nobody", App::Cli, &[]), Err(Refusal::NoSuchAccount(_))));
    config.accounts.push(crate::util::testing::further(&roots, "new", "New"));
    assert_eq!(
        resume(&roots, &config, &s, "new", App::Cli, &[]),
        Err(Refusal::NotLoggedIn("New".into(), "new".into()))
    );
}

/// A further account's desktop app does not use its CLI, so the CLI's sign-in is not asked for; the
/// first account's Desktop resume goes through its CLI and still is.
#[cfg(windows)]
#[test]
fn a_further_accounts_desktop_resume_does_not_need_its_cli_signed_in() {
    let t = TempDir::new("lau-desk-nologin");
    let (roots, config) = setup(&t);
    let s = session(&t.0);
    std::fs::remove_file(config.accounts[1].cli_dir.join(".credentials.json")).unwrap();
    assert_eq!(
        resume(&roots, &config, &s, "work", App::Cli, &[]),
        Err(Refusal::NotLoggedIn("Work".into(), "work".into()))
    );
    let desktop = resume(&roots, &config, &s, "work", App::Desktop, &[]).unwrap();
    assert!(is_desktop_request(&desktop));
    std::fs::remove_file(config.accounts[0].cli_dir.join(".credentials.json")).unwrap();
    assert_eq!(
        resume(&roots, &config, &s, "main", App::Desktop, &[]),
        Err(Refusal::NotLoggedIn("Main".into(), "main".into()))
    );
}

#[test]
fn resuming_as_a_further_account_brings_its_links_and_mcp_up_to_date() {
    let t = TempDir::new("lau-share");
    let (roots, config) = setup(&t);
    std::fs::create_dir_all(roots.primary_cli_dir().join("skills")).unwrap();
    put(&roots.home.join(".claude.json"), r#"{"oauthAccount":{},"mcpServers":{"m":{"command":"x"}}}"#);
    resume(&roots, &config, &session(&t.0), "work", App::Cli, &[]).unwrap();
    let work = &config.accounts[1];
    assert!(work.cli_dir.join("skills").is_dir());
    let v = read_json(&work.cli_dir.join(".claude.json")).unwrap();
    assert_eq!(v["mcpServers"], serde_json::json!({"m": {"command": "x"}}), "the settings sync brought the servers in");
    assert!(v.get("oauthAccount").is_some(), "the account's own login stays");
}

#[test]
fn new_sessions_and_logins_are_terminal_launches() {
    let t = TempDir::new("lau-new");
    let (roots, config) = setup(&t);
    let n = new_session(&roots, &config, "work", App::Cli, &t.0.join("proj")).unwrap();
    assert!(n.args.is_empty());
    assert_eq!(n.cwd, Some(t.0.join("proj")));
    assert_eq!(n.label, "Work · proj · New");
    assert!(n.env.contains_key("CLAUDE_CONFIG_DIR"));
    let l = login(&roots, &config, "main").unwrap();
    assert_eq!(l.args, ["auth", "login"]);
    assert_eq!(l.place, Place::Terminal);
    assert_eq!(l.env_remove[0], "CLAUDE_CONFIG_DIR");
    assert!(is_login(&l));
    let mut other = l;
    other.args[1] = "status".into();
    assert!(!is_login(&other));
}

#[cfg(windows)]
#[test]
fn the_desktop_app_gets_its_own_data_folder_for_a_further_account() {
    let t = TempDir::new("lau-desktop");
    let (roots, config) = setup(&t);
    let exe = PathBuf::from("C:\\Apps\\Claude.exe");
    let main = desktop_launch(exe.clone(), &config.accounts[0]);
    assert!(main.args.is_empty());
    assert_eq!(main.place, Place::Detached);
    let work = desktop_launch(exe, &config.accounts[1]);
    assert_eq!(work.args, [format!("--user-data-dir={}", config.accounts[1].desktop_dir.display())]);
    for launch in [main, work] {
        assert!(launch.env.is_empty());
        assert_eq!(launch.env_remove[0], "CLAUDE_CONFIG_DIR");
        assert_eq!(launch.env_remove[1..], SESSION_VARS);
    }
    let _ = roots;
}

#[cfg(windows)]
#[test]
fn desktop_open_plans_arguments_without_verifying_an_installation() {
    let t = TempDir::new("desktop-plan");
    let (_, config) = setup(&t);
    let work = open_desktop(&config, "work").unwrap();
    assert!(is_desktop_request(&work));
    assert_eq!(work.args, [format!("--user-data-dir={}", config.accounts[1].desktop_dir.display())]);
    assert!(work.env.is_empty());
    assert!(work.env_remove.iter().any(|name| name == "CLAUDE_CONFIG_DIR"));
}

#[test]
fn the_shell_is_the_first_one_on_the_path() {
    let t = TempDir::new("lau-shell");
    put(&t.0.join("b").join("powershell.exe"), "");
    put(&t.0.join("c").join("cmd.exe"), "");
    let path = std::env::join_paths([t.0.join("a"), t.0.join("b"), t.0.join("c")]).unwrap();
    let names = ["pwsh.exe", "powershell.exe", "cmd.exe"];
    assert_eq!(first_on_path(Some(&path), &names), Some("powershell.exe"));
    assert_eq!(first_on_path(None, &names), None);
    let s = shell(&t.0);
    assert_eq!(s.place, Place::Terminal);
    assert_eq!(s.cwd.as_deref(), Some(t.0.as_path()));
}

/// Every way a Claude Code session starts as `account`: new (the handover's new session and
/// "continue in another folder" start through these too), resume (a restored tab also), copy, branch.
fn sessions_started(roots: &Roots, config: &Config, s: &Session, account: &str) -> Vec<Launch> {
    vec![
        new_session(roots, config, account, App::Cli, &s.cwd).unwrap(),
        resume(roots, config, s, account, App::Cli, &[]).unwrap(),
        fork(roots, config, s, account, COPY).unwrap(),
        branch(roots, config, s, account, COPY).unwrap(),
    ]
}

#[test]
fn only_a_launch_that_continues_a_code_mode_session_turns_code_mode_on() {
    let t = TempDir::new("lau-code-mode");
    let (roots, config) = setup(&t);
    let mut s = session(&t.0);
    s.file = roots.primary_cli_dir().join("projects").join("C--x").join(format!("{ID}.jsonl"));
    let on = |launch: &Launch| launch.env.get("CLAUDE_CODE_EXPERIMENTAL_CODE_MODE").cloned();
    put(&s.file, "{\"type\":\"user\",\"message\":{\"content\":\"hi\"}}\n");
    for account in ["main", "work"] {
        assert!(sessions_started(&roots, &config, &s, account).iter().all(|launch| on(launch).is_none()));
    }
    put(&s.file, "{\"type\":\"repl-mode\",\"replMode\":true}\n{\"type\":\"user\",\"message\":{\"content\":\"hi\"}}\n");
    // Use the same snapshot the window receives, without a new body read by the launcher.
    s.code_mode = crate::sessions::read_transcript(&s.file).unwrap().code_mode;
    assert!(s.code_mode);
    for account in ["main", "work"] {
        let set: Vec<_> = sessions_started(&roots, &config, &s, account).iter().map(on).collect();
        // New, resume, copy, branch.
        assert_eq!(set, [None, Some("1".into()), Some("1".into()), Some("1".into())], "{account}");
        let desktop = resume(&roots, &config, &s, account, App::Desktop, &[]).unwrap_err();
        assert!(matches!(&desktop, Refusal::Invalid(why) if why.contains("Code Mode")), "{account}: {desktop:?}");
    }
}

#[test]
fn a_linked_further_account_is_told_where_its_memory_is_however_a_session_starts() {
    let t = TempDir::new("lau-memory");
    let (roots, mut config) = setup(&t);
    config.keep_background_shells = false; // these look at the account's own variables
    let folder = t.0.join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let s = session(&folder);
    let work = &config.accounts[1];
    let started = sessions_started(&roots, &config, &s, "work");
    // The first account's folder as it is on disk, spelled plainly: Claude Code adds
    // `projects/<project>/memory` to it and so names the first account's files without the link.
    let root = started[0].env.get(MEMORY_VAR).expect("the new session is told").clone();
    assert!(!root.starts_with(r"\\?\"), "{root}");
    let same = |a: &Path, b: &Path| std::fs::canonicalize(a).unwrap() == std::fs::canonicalize(b).unwrap();
    assert!(same(Path::new(&root), &roots.primary_cli_dir()));
    assert!(same(&Path::new(&root).join("projects"), &work.cli_dir.join("projects")));
    assert!(!same(Path::new(&root), &work.cli_dir));
    for launch in &started {
        assert_eq!(launch.env.get(MEMORY_VAR), Some(&root), "{}", launch.label);
        assert_eq!(launch.env.len(), 2, "the account's folder and its memory: {}", launch.label);
    }

    // Never the first account, however it starts.
    for launch in sessions_started(&roots, &config, &s, "main") {
        assert!(launch.env.is_empty(), "{}", launch.label);
    }
    assert!(resume(&roots, &config, &s, "main", App::Desktop, &[]).unwrap().env.is_empty());

    // Not a sign-in, a tool-less request (`naming`) or a shell.
    let others = [
        login(&roots, &config, "work").unwrap(),
        cli_launch(work, &["-p"], folder.clone(), Place::Detached, String::new()),
        shell(&folder),
    ];
    for launch in &others {
        assert!(!launch.env.contains_key(MEMORY_VAR), "{:?}", launch.args);
    }
    // Not the desktop app, which is not the CLI and has a folder of its own.
    #[cfg(windows)]
    for launch in [
        open_desktop(&config, "work").unwrap(),
        new_session(&roots, &config, "work", App::Desktop, &folder).unwrap(),
        resume(&roots, &config, &s, "work", App::Desktop, &[]).unwrap(),
    ] {
        assert!(launch.env.is_empty(), "{}", launch.label);
    }
    // The window's own value never reaches a child: it goes with the other Claude variables.
    assert!(scrub_name(OsStr::new(MEMORY_VAR)));
}

#[test]
fn an_account_with_a_projects_folder_of_its_own_is_told_nothing_about_memory() {
    let t = TempDir::new("lau-memory-own");
    let (roots, mut config) = setup(&t);
    config.keep_background_shells = false; // these look at the account's own variables
    let mut s = session(&t.0);
    // Its own transcripts, in its own folder: nothing is linked, so its memory is where Claude
    // Code keeps it anyway.
    s.file = config.accounts[1].cli_dir.join("projects").join("project").join(format!("{ID}.jsonl"));
    put(&s.file, "work data");
    let started = [
        resume(&roots, &config, &s, "work", App::Cli, &[]).unwrap(),
        fork(&roots, &config, &s, "work", COPY).unwrap(),
        branch(&roots, &config, &s, "work", COPY).unwrap(),
    ];
    for launch in &started {
        assert_eq!(launch.env.keys().collect::<Vec<_>>(), [CONFIG_VAR], "{}", launch.label);
    }
    assert_eq!(crate::share::memory_root(&roots, &config.accounts[1]), None);
    assert_eq!(crate::share::memory_root(&roots, &config.accounts[0]), None);
}

#[test]
fn a_carry_to_another_account_is_warned_about() {
    let t = TempDir::new("lau-carry");
    let (roots, config) = setup(&t);
    let mut s = session(&t.0);
    assert_eq!(last_account(&roots, &config, &s), None);
    assert!(carry_warning(&roots, &config, &s, "main").unwrap().contains("unknown"));
    let w = carry_warning(&roots, &config, &s, "work").unwrap();
    assert!(w.contains("unknown") && w.contains("Work") && w.contains("3.0 MB"));
    s.desktop_account = Some("work".into());
    assert_eq!(last_account(&roots, &config, &s).as_deref(), Some("work"));
    note_launch(&roots, &s.id, "main");
    assert_eq!(last_account(&roots, &config, &s).as_deref(), Some("main"));
    note_launch(&roots, &s.id, "nobody");
    assert_eq!(last_account(&roots, &config, &s).as_deref(), Some("work"), "an unknown account is not believed");
}

#[test]
fn verified_ownership_is_persisted_without_creating_a_launch_cooldown() {
    let t = TempDir::new("verified-owner");
    let (roots, config) = setup(&t);
    let s = session(&t.0);
    assert!(last_account(&roots, &config, &s).is_none());
    record_verified_owner(&roots, &s.id, "work").unwrap();
    assert_eq!(last_account(&roots, &config, &s).as_deref(), Some("work"));
    assert!(!launched_a_moment_ago(&roots, &s.id));
}

#[test]
fn every_sessions_last_account_is_read_at_once_as_one_by_one() {
    let t = TempDir::new("last-accounts");
    let (roots, config) = setup(&t);
    let s = session(&t.0);
    assert!(last_accounts(&roots, &config).is_empty());
    note_launch(&roots, &s.id, "main");
    let other = "BBBBBBBB-0000-4000-8000-000000000000";
    record_verified_owner(&roots, other, "work").unwrap();
    note_launch(&roots, "cccc-gone", "nobody");
    let all = last_accounts(&roots, &config);
    assert_eq!(all.get(&s.id.to_ascii_lowercase()).map(String::as_str), Some("main"));
    assert_eq!(all.get(&other.to_ascii_lowercase()).map(String::as_str), Some("work"), "by lowercase id");
    assert!(!all.contains_key("cccc-gone"), "an unknown account is not believed");
    assert_eq!(last_account(&roots, &config, &s), all.get(&s.id.to_ascii_lowercase()).cloned());
}

#[test]
fn a_session_launch_becomes_a_stream_launch_with_its_id_and_without_its_prompt() {
    let flags = ["-p", "--input-format", "stream-json"];
    let id = "11111111-2222-4333-8444-555555555555";
    let new = Launch {
        program: PathBuf::from("claude"),
        args: vec![
            "--permission-mode".into(),
            "default".into(),
            "--model".into(),
            "haiku".into(),
            "--".into(),
            "go on".into(),
        ],
        cwd: None,
        env: BTreeMap::new(),
        env_remove: vec!["CLAUDE_CONFIG_DIR".into()],
        place: Place::Terminal,
        label: "x".into(),
    };
    let (stream_launch, prompt) = stream(new.clone(), &flags, id).unwrap();
    assert_eq!(stream_launch.place, Place::Stream);
    assert_eq!(stream_launch.args, ["-p", "--input-format", "stream-json", "--model", "haiku", "--session-id", id]);
    assert_eq!(prompt.as_deref(), Some("go on"));
    assert_eq!(stream_launch.env_remove, new.env_remove, "the environment is the launch's own");
    assert_eq!(
        stream_launch.env.get("CLAUDE_CODE_ENABLE_SDK_FILE_CHECKPOINTING").map(String::as_str),
        Some("true"),
        "file checkpointing on, for the rewind"
    );
    let resume =
        Launch { args: vec!["--resume".into(), id.into(), "--permission-mode".into(), "plan".into()], ..new.clone() };
    let (r, prompt) = stream(resume, &flags, "not used").unwrap();
    assert_eq!(r.args, ["-p", "--input-format", "stream-json", "--resume", id, "--permission-mode", "plan"]);
    assert_eq!(prompt, None);
    let mut suggesting = r.clone();
    prompt_suggestions(&mut suggesting);
    prompt_suggestions(&mut suggesting);
    assert_eq!(suggesting.args.iter().filter(|a| *a == "--prompt-suggestions").count(), 1, "once");
    assert_eq!(suggesting.env.get("CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION").map(String::as_str), Some("true"));
    let mut terminal = new.clone();
    prompt_suggestions(&mut terminal);
    assert_eq!(terminal, new, "only a JSON-mode launch");
    let login = Launch { args: vec!["auth".into(), "login".into()], ..new.clone() };
    assert!(stream(login, &flags, id).is_err());
    assert!(stream(Launch { place: Place::Detached, ..new.clone() }, &flags, id).is_err());
}

#[test]
fn login_and_resume_of_an_account_kept_separate_make_no_links_and_copy_nothing() {
    let t = TempDir::new("launch-kept-separate");
    let roots = t.roots();
    std::fs::create_dir_all(roots.primary_cli_dir().join("projects")).unwrap();
    put(&roots.home.join(".claude.json"), r#"{"mcpServers":{"one":{}}}"#);
    let mut config = crate::config::load(&roots);
    let own = crate::accounts::add_sharing(&roots, &mut config, "Own", false).unwrap();
    let linked = || crate::share::status(&roots, &own).into_iter().any(|s| s.state == crate::share::LinkState::Linked);
    login(&roots, &config, &own.slug).unwrap();
    assert!(!linked());
    assert!(!own.cli_dir.join(".claude.json").exists(), "no MCP servers copied in");
    crate::util::testing::log_in(&roots, &own);
    let mut s = session(&t.0);
    s.file = own.cli_dir.join("projects/project").join(format!("{ID}.jsonl"));
    put(&s.file, "own data");
    resume(&roots, &config, &s, &own.slug, App::Cli, &[]).unwrap();
    fork(&roots, &config, &s, &own.slug, "00000000-0000-4000-8000-0000000000ff").unwrap();
    assert!(!linked());
}

#[test]
fn every_session_launch_keeps_background_shells_when_the_setting_is_on() {
    let t = TempDir::new("lau-keep-shells");
    let (roots, mut config) = setup(&t);
    let folder = t.0.join("kweb-mail");
    std::fs::create_dir_all(&folder).unwrap();
    let s = session(&folder);
    let (name, value) = KEEP_BG_SHELLS;
    assert_eq!(name, "CLAUDE_CODE_DISABLE_BG_SHELL_PRESSURE_REAP");
    assert!(config.keep_background_shells, "on by default");
    for account in ["main", "work"] {
        let launches = [
            new_session(&roots, &config, account, App::Cli, &folder).unwrap(),
            resume(&roots, &config, &s, account, App::Cli, &[]).unwrap(),
            fork(&roots, &config, &s, account, COPY).unwrap(),
            branch(&roots, &config, &s, account, COPY).unwrap(),
        ];
        for l in &launches {
            assert_eq!(l.env.get(name).map(String::as_str), Some(value), "{account} {:?}", l.args);
        }
        // A JSON-mode tab is the same launch turned into a stream.
        let (json, _) = stream(launches[0].clone(), &[], ID).unwrap();
        assert_eq!(json.env.get(name).map(String::as_str), Some(value));
    }
    let desktop = resume(&roots, &config, &s, "main", App::Desktop, &[]).unwrap();
    assert_eq!(desktop.env.get(name).map(String::as_str), Some(value));
    config.keep_background_shells = false;
    for account in ["main", "work"] {
        let off = [
            new_session(&roots, &config, account, App::Cli, &folder).unwrap(),
            fork(&roots, &config, &s, account, COPY).unwrap(),
            branch(&roots, &config, &s, account, COPY).unwrap(),
            resume(&roots, &config, &s, account, App::Cli, &[]).unwrap(),
        ];
        assert!(off.iter().all(|l| !l.env.contains_key(name)), "{account}: nothing is set when off");
    }
}

#[test]
fn owner_launch_refuses_when_account_uuid_no_longer_matches_expected_owner() {
    let t = TempDir::new("lau-owner-match");
    let (roots, config) = setup(&t);
    let folder = t.0.join("project");
    std::fs::create_dir_all(&folder).unwrap();
    let s = session(&folder);
    let work = &config.accounts[1];
    put(&crate::accounts::claude_json(&roots, work), r#"{"oauthAccount":{"accountUuid":"u-other"}}"#);

    let err = resume_for_owner(&roots, &config, &s, "work", App::Cli, &[], Some("u-work")).unwrap_err();
    assert!(matches!(err, Refusal::Invalid(ref msg) if msg.contains("Work") && msg.contains("no longer signed in")));

    let err = fork_for_owner(&roots, &config, &s, "work", COPY, Some("u-work")).unwrap_err();
    assert!(matches!(err, Refusal::Invalid(ref msg) if msg.contains("Work") && msg.contains("no longer signed in")));

    // Matching uuid or explicit (no expected_owner) launch succeeds.
    resume_for_owner(&roots, &config, &s, "work", App::Cli, &[], Some("u-other")).unwrap();
    fork_for_owner(&roots, &config, &s, "work", COPY, Some("u-other")).unwrap();
    resume_for_owner(&roots, &config, &s, "work", App::Cli, &[], None).unwrap();
    fork_for_owner(&roots, &config, &s, "work", COPY, None).unwrap();
}
