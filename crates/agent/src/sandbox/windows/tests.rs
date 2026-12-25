use std::time::{Duration, Instant};

use super::*;

mod vm;

#[test]
fn unavailable_is_final() {
    assert!(native(true, true, Some("base-container"), Some(false), true).is_ok());
    for facts in [
        (false, true, Some("base-container"), Some(false), true),
        (true, false, Some("base-container"), Some(false), true),
        (true, true, None, Some(false), true),
        (true, true, Some("app-container"), Some(false), true),
        (true, true, Some("base-container"), Some(true), true),
        (true, true, Some("base-container"), None, true),
        (true, true, Some("base-container"), Some(false), false),
    ] {
        assert!(native(facts.0, facts.1, facts.2, facts.3, facts.4).is_err(), "{facts:?}");
    }
    let no_deny = native(true, true, Some("base-container"), Some(false), false).unwrap_err();
    assert!(no_deny.contains("private folders"), "{no_deny}");
}

#[test]
fn disabled_rollout_refuses_even_the_launcher_entry_point() {
    let _guard = super::super::testing::SandboxOverride::none();
    // Fail before invoking any entry point if this release's gate changes.
    assert!(!std::hint::black_box(WINDOWS_AUTO_MODE_APPROVED));
    assert_eq!(super::super::available().unwrap_err(), "Auto mode is not available on Windows yet");
    let sb = Sandbox::for_folder(&std::env::temp_dir(), true);
    assert!(super::super::command(&sb, Command::new("cmd.exe")).is_err());
    assert_eq!(entry(), 125);
}

fn synthetic_roots() -> private::KnownRoots {
    private::KnownRoots::from_env_only(&[
        ("USERPROFILE".into(), r"C:\Users\sample".into()),
        ("HOME".into(), r"C:\Users\sample-home".into()),
        ("APPDATA".into(), r"C:\Users\sample\AppData\Roaming".into()),
        ("LOCALAPPDATA".into(), r"C:\Users\sample\AppData\Local".into()),
        ("XDG_CONFIG_HOME".into(), r"C:\Users\sample\xdg-cfg".into()),
        ("XDG_DATA_HOME".into(), r"C:\Users\sample\xdg-data".into()),
        ("GNUPGHOME".into(), r"C:\custom\gpg".into()),
        ("AWS_SHARED_CREDENTIALS_FILE".into(), r"C:\custom\aws\creds".into()),
        ("AZURE_CONFIG_DIR".into(), r"C:\custom\azure".into()),
        ("KUBECONFIG".into(), r"C:\custom\kube\a;C:\custom\kube\b".into()),
        ("DOCKER_CONFIG".into(), r"C:\custom\docker".into()),
        ("GH_CONFIG_DIR".into(), r"C:\custom\gh".into()),
        ("CLAUDE_CONFIG_DIR".into(), r"C:\custom\claude".into()),
        ("CODEX_HOME".into(), r"C:\custom\codex".into()),
        ("OPENCODE_CONFIG_DIR".into(), r"C:\custom\opencode".into()),
    ])
    .unwrap()
}

fn real_clean_profile_roots(base: &Path) -> (private::KnownRoots, PathBuf, PathBuf, PathBuf) {
    let profile = base.join("profile");
    let roaming = profile.join(r"AppData\Roaming");
    let local = profile.join(r"AppData\Local");
    std::fs::create_dir_all(&roaming).unwrap();
    std::fs::create_dir_all(&local).unwrap();
    let p_str = private::normalize_plain_path(&std::fs::canonicalize(&profile).unwrap()).unwrap();
    let r_str = private::normalize_plain_path(&std::fs::canonicalize(&roaming).unwrap()).unwrap();
    let l_str = private::normalize_plain_path(&std::fs::canonicalize(&local).unwrap()).unwrap();
    let roots = private::KnownRoots::from_env_only(&[
        ("USERPROFILE".into(), p_str),
        ("APPDATA".into(), r_str),
        ("LOCALAPPDATA".into(), l_str),
    ])
    .unwrap();
    (roots, profile, roaming, local)
}

#[test]
fn native_policy_is_explicit() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("work space");
    std::fs::create_dir_all(&cwd).unwrap();
    let cwd_norm = private::normalize_plain_path(&std::fs::canonicalize(&cwd).unwrap()).unwrap();
    let args = ["powershell.exe".into(), "-Command".into(), "echo 'a b'".into()];
    let (roots, profile, _, _) = real_clean_profile_roots(temp.path());
    std::fs::create_dir_all(profile.join(".ssh")).unwrap();
    for network in [false, true] {
        let r = policy_with_roots(
            &cwd,
            network,
            &args,
            vec![("TEMP".into(), r"C:\Users\sample\AppData\Local\Temp".into())],
            &roots,
            &[],
        )
        .unwrap();
        assert!(matches!(r.containment, Containment::ProcessContainer(_)));
        assert_eq!(r.inherit_default_environment, Some(false));
        assert_eq!(r.command, r#"powershell.exe -Command "echo 'a b'""#);
        let fs = r.filesystem.unwrap();
        // Only the project folder gets an explicit write grant; temporary files use the container's AC\Temp.
        assert_eq!(fs.readwrite_paths, [cwd.to_str().unwrap()]);
        for name in [".git", ".claude", ".mcp.json", ".codex", ".agents", ".vscode", ".cargo", ".husky", ".envrc"] {
            assert!(
                fs.readonly_paths.iter().any(|p| p.eq_ignore_ascii_case(&format!(r"{cwd_norm}\{name}"))),
                "missing {name} in {:?}",
                fs.readonly_paths
            );
        }
        assert!(!fs.denied_paths.is_empty());
        let n = r.network.unwrap();
        let action = Some(if network { NetworkAction::Allow } else { NetworkAction::Deny });
        assert_eq!(n.egress.unwrap().default, action);
        let ingress = n.ingress.unwrap();
        assert_eq!(ingress.default, action);
        assert_eq!(ingress.host_loopback, action);
    }
    assert!(is_protected_dir(Path::new(r"C:\work\.Git\hooks")));
    assert!(is_protected_dir(Path::new(r"C:\work\.Claude\agents")));
    assert!(is_protected_dir(Path::new(r"C:\work\.VSCode")));
    assert!(is_protected_dir(Path::new(r"C:\work\.Cargo")));
    assert!(policy_with_roots(&cwd, false, &[], vec![], &roots, &[]).is_err());
}

#[test]
fn nested_repos_worktree_gitdirs_and_auto_run_configs_are_protected() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    let external_git = root.path().join("main-repo\\.git");
    let external_wt_git = external_git.join("worktrees\\wt1");
    std::fs::create_dir_all(&external_wt_git).unwrap();
    std::fs::write(external_wt_git.join("commondir"), "../..").unwrap();

    // Project itself is a linked worktree whose .git is a file pointing outside project.
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join(".git"), format!("gitdir: {}\n", external_wt_git.display())).unwrap();

    // Nested repo + nested configs + nested worktree whose gitdir is inside project.
    let sub = project.join("packages\\sub");
    let internal_git_store = project.join("internal-git-store\\wt");
    std::fs::create_dir_all(sub.join(".vscode")).unwrap();
    std::fs::create_dir_all(sub.join(".cargo")).unwrap();
    std::fs::create_dir_all(sub.join(".claude")).unwrap();
    std::fs::create_dir_all(&internal_git_store).unwrap();
    std::fs::write(sub.join(".git"), format!("gitdir: {}\n", internal_git_store.display())).unwrap();
    std::fs::write(sub.join(".mcp.json"), "{}").unwrap();
    std::fs::write(sub.join(".envrc"), "echo hi").unwrap();

    // Even a protected config inside `target` is now discovered (no silent subtree omission, F12).
    std::fs::create_dir_all(project.join("target\\debug\\.vscode")).unwrap();

    let protected::ProtectedCollection::Complete(ro) = protected::collect_protected_paths_cached(&project) else {
        panic!("expected complete protected scan");
    };
    let has = |p: PathBuf| {
        let norm = private::normalize_plain_path(&std::fs::canonicalize(&p).unwrap_or(p)).unwrap();
        ro.iter().any(|entry| entry.eq_ignore_ascii_case(&norm))
    };

    assert!(has(project.join(".git")));
    assert!(has(project.join(".vscode")));
    assert!(has(project.join(".cargo")));
    assert!(has(sub.join(".git")));
    assert!(has(sub.join(".vscode")));
    assert!(has(sub.join(".cargo")));
    assert!(has(sub.join(".claude")));
    assert!(has(sub.join(".mcp.json")));
    assert!(has(sub.join(".envrc")));
    // Nested worktree gitdir inside project must be explicitly protected.
    assert!(has(std::fs::canonicalize(&internal_git_store).unwrap()));
    // External worktree gitdir is outside project (already read-only under drive root).
    let ext_targets = protected::resolve_git_pointer_targets(&project.join(".git"));
    assert_eq!(ext_targets.len(), 2);
    assert!(has(project.join("target\\debug\\.vscode")));
}

#[test]
fn worktree_inside_protected_folder_keeps_its_git_store_read_only() {
    let project = tempfile::tempdir().unwrap();
    let work = project.path().join(".claude/worktrees/one");
    let store = project.path().join("metadata/one");
    let common = project.path().join("shared");
    for dir in [&work, &store, &common] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(work.join(".git"), format!("gitdir: {}\n", store.display())).unwrap();
    std::fs::write(store.join("commondir"), "../../shared").unwrap();
    let protected::ProtectedCollection::Complete(paths) = protected::collect_protected_paths_cached(project.path())
    else {
        panic!("expected complete protected scan");
    };
    for target in [store, common] {
        let expected = private::normalize_plain_path(&target.canonicalize().unwrap()).unwrap();
        assert!(paths.iter().any(|path| path.eq_ignore_ascii_case(&expected)), "{expected} missing from {paths:?}");
    }
    let bounded = protected::collect_protected_paths_with_bounds(
        project.path(),
        protected::WalkBounds { max_depth: 3, max_entries: 100, max_nested_paths: 64 },
    );
    assert!(matches!(bounded, protected::ProtectedCollection::Incomplete(_)), "{bounded:?}");
}

#[test]
fn protected_contents_do_not_use_the_project_budget_but_their_git_pointers_still_count() {
    let project = tempfile::tempdir().unwrap();
    let protected_dir = project.path().join(".claude");
    let store = project.path().join("metadata");
    std::fs::create_dir(&protected_dir).unwrap();
    std::fs::create_dir(&store).unwrap();
    for i in 0..32 {
        std::fs::write(protected_dir.join(format!("log-{i}")), "").unwrap();
    }
    std::fs::write(protected_dir.join(".git"), "gitdir: ../metadata").unwrap();
    let bounds = protected::WalkBounds { max_depth: 8, max_entries: 2, max_nested_paths: 4 };
    let result = protected::collect_protected_paths_with_bounds(project.path(), bounds);
    let protected::ProtectedCollection::Complete(paths) = result else { panic!("{result:?}") };
    let expected = private::normalize_plain_path(&store.canonicalize().unwrap()).unwrap();
    assert!(paths.iter().any(|path| path.eq_ignore_ascii_case(&expected)));
    std::fs::write(project.path().join("ordinary"), "").unwrap();
    let result = protected::collect_protected_paths_with_bounds(project.path(), bounds);
    assert!(matches!(result, protected::ProtectedCollection::Incomplete(_)));
}

#[test]
fn incomplete_protected_scan_fails_closed_and_cache_revalidates_changes() {
    protected::clear_cache();
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("repo");
    std::fs::create_dir_all(project.join("a\\b\\c")).unwrap();
    std::fs::write(project.join("a\\b\\file1.txt"), "1").unwrap();
    std::fs::write(project.join("a\\b\\file2.txt"), "2").unwrap();

    // Hitting depth or entry limits returns Incomplete (F12) instead of silently succeeding.
    let too_shallow = protected::collect_protected_paths_with_bounds(
        &project,
        protected::WalkBounds { max_depth: 2, max_entries: 1000, max_nested_paths: 64 },
    );
    assert!(matches!(too_shallow, protected::ProtectedCollection::Incomplete(_)), "{too_shallow:?}");

    let too_few_entries = protected::collect_protected_paths_with_bounds(
        &project,
        protected::WalkBounds { max_depth: 16, max_entries: 2, max_nested_paths: 64 },
    );
    assert!(matches!(too_few_entries, protected::ProtectedCollection::Incomplete(_)), "{too_few_entries:?}");

    // Cache hit on unchanged tree, immediate invalidation when a nested protected dir is created.
    let (h0, m0) = protected::cache_stats();
    let first = protected::collect_protected_paths_cached(&project);
    let second = protected::collect_protected_paths_cached(&project);
    assert_eq!(first, second);
    let (h1, m1) = protected::cache_stats();
    assert!(m1 > m0 && h1 > h0, "expected miss then hit: before=({h0},{m0}) after=({h1},{m1})");

    // Adding a new nested `.vscode` modifies `a`'s directory mtime -> cache invalidates and picks it up.
    std::thread::sleep(Duration::from_millis(50));
    std::fs::create_dir_all(project.join("a\\.vscode")).unwrap();
    let protected::ProtectedCollection::Complete(after) = protected::collect_protected_paths_cached(&project) else {
        panic!("expected complete scan after mutation");
    };
    let expected = private::normalize_plain_path(&std::fs::canonicalize(project.join("a\\.vscode")).unwrap()).unwrap();
    assert!(after.iter().any(|p| p.eq_ignore_ascii_case(&expected)), "cache missed new .vscode: {after:?}");
}

#[test]
fn switch_worktree_under_dot_claude_worktrees_is_allowed_while_rest_stays_readonly() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("my-repo");
    let wt = repo.join(r".claude\worktrees\feature-1");
    let sibling_wt = repo.join(r".claude\worktrees\other-wt");
    let main_git_wt = repo.join(r".git\worktrees\feature-1");
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::create_dir_all(&sibling_wt).unwrap();
    std::fs::create_dir_all(&main_git_wt).unwrap();
    std::fs::write(main_git_wt.join("commondir"), "../..").unwrap();
    std::fs::write(wt.join(".git"), format!("gitdir: {}\n", main_git_wt.display())).unwrap();
    std::fs::write(repo.join(r".claude\settings.json"), "{}").unwrap();

    // Exact worktree rule (F13):
    assert!(!is_protected_dir(&wt), "worktree root must be allowed");
    assert!(!is_protected_dir(&wt.join("crates\\agent")), "subfolder in worktree must be allowed");
    // Everything else under .claude or protected inside the worktree stays refused:
    assert!(is_protected_dir(&repo.join(".claude")));
    assert!(is_protected_dir(&repo.join(r".claude\worktrees")));
    assert!(is_protected_dir(&repo.join(r".claude\settings.json")));
    assert!(is_protected_dir(&repo.join(r".claude\worktrees\.git")));
    assert!(is_protected_dir(&wt.join(".git")));
    assert!(is_protected_dir(&wt.join(".claude")));
    assert!(is_protected_dir(&wt.join(r".claude\worktrees\nested")));

    // Policy for the worktree grants write ONLY to the worktree folder; .claude, main repo,
    // sibling worktree, and real .git folder stay outside readwrite_paths (read-only).
    let wt_canon = local_dir(&wt).unwrap();
    let wt_norm = private::normalize_plain_path(&wt_canon).unwrap();
    let (clean_roots, _, _, _) = real_clean_profile_roots(root.path());
    let req = policy_with_roots(
        &wt_canon,
        false,
        &["cmd.exe".into(), "/d".into(), "/c".into(), "echo ok".into()],
        vec![("TEMP".into(), r"C:\Users\sample\AppData\Local\Temp".into())],
        &clean_roots,
        &[],
    )
    .unwrap();
    let fs = req.filesystem.unwrap();
    assert_eq!(fs.readwrite_paths, std::slice::from_ref(&wt_norm));
    assert!(fs.readonly_paths.iter().any(|p| p.eq_ignore_ascii_case(&format!(r"{wt_norm}\.git"))));
    assert!(fs.readonly_paths.iter().any(|p| p.eq_ignore_ascii_case(&format!(r"{wt_norm}\.claude"))));
    // Main checkout, .claude, sibling worktree, and real gitdir are NOT inside readwrite_paths.
    for ro_path in [repo.clone(), repo.join(".claude"), sibling_wt, main_git_wt] {
        let norm = private::normalize_plain_path(&std::fs::canonicalize(&ro_path).unwrap()).unwrap();
        assert!(!private::path_contains(&wt_norm, &norm), "{norm} must not be writable");
    }
}

#[test]
fn private_folders_cover_all_required_locations_and_leave_tool_caches_usable() {
    let cwd = Path::new(r"C:\work\my-app");
    let roots = synthetic_roots();
    let denied = private::denied_paths_for(cwd, &roots, &[]).unwrap();
    let has = |expected: &str| denied.iter().any(|p| p.eq_ignore_ascii_case(expected));
    for required in [
        r"C:\Users\sample\AppData\Roaming\claude-switch",
        r"C:\Users\sample\AppData\Local\claude-switch",
        r"C:\Users\sample\AppData\Local\claude-switch-output",
        r"C:\Users\sample\.ssh",
        r"C:\Users\sample-home\.ssh",
        r"C:\Users\sample\.gnupg",
        r"C:\Users\sample\AppData\Roaming\gnupg",
        r"C:\Users\sample\.aws",
        r"C:\Users\sample\.azure",
        r"C:\Users\sample\.kube",
        r"C:\Users\sample\.docker",
        r"C:\Users\sample\AppData\Roaming\GitHub CLI",
        r"C:\Users\sample\.git-credentials",
        r"C:\Users\sample\.netrc",
        r"C:\Users\sample\.claude",
        r"C:\Users\sample\.claude.json",
        r"C:\Users\sample\.claude-accounts",
        r"C:\Users\sample\AppData\Roaming\Claude",
        r"C:\Users\sample\.codex",
        r"C:\Users\sample\.local\share\opencode",
        r"C:\Users\sample\AppData\Roaming\opencode",
        r"C:\Users\sample\AppData\Local\Google\Chrome\User Data",
        r"C:\Users\sample\AppData\Local\Microsoft\Edge\User Data",
        r"C:\Users\sample\AppData\Roaming\Mozilla\Firefox",
        r"C:\Users\sample\AppData\Local\BraveSoftware\Brave-Browser\User Data",
        r"C:\Users\sample\AppData\Roaming\Microsoft\Credentials",
        r"C:\Users\sample\AppData\Roaming\Microsoft\Vault",
        r"C:\Users\sample\AppData\Roaming\Microsoft\Protect",
        r"C:\custom\gpg",
        r"C:\custom\aws\creds",
        r"C:\custom\azure",
        r"C:\custom\kube\a",
        r"C:\custom\kube\b",
        r"C:\custom\docker",
        r"C:\custom\gh",
        r"C:\custom\claude",
        r"C:\custom\codex",
        r"C:\custom\opencode",
        r"C:\Users\sample\xdg-cfg\gh",
        r"C:\Users\sample\xdg-data\opencode",
    ] {
        assert!(has(required), "missing denied path {required}");
    }
    // Ordinary tool caches and git config must remain readable for real builds.
    for usable in [
        r"C:\Users\sample\.cargo",
        r"C:\Users\sample\.rustup",
        r"C:\Users\sample\.gitconfig",
        r"C:\Users\sample\AppData\Local\npm-cache",
        r"C:\Users\sample\AppData\Local\pip",
        r"C:\Users\sample\AppData\Local\Programs",
        r"C:\work\my-app",
    ] {
        assert!(!denied.iter().any(|p| private::path_contains(p, usable)), "must not deny {usable}");
    }
}

#[test]
fn private_folder_conflicts_with_project_are_refused() {
    let roots = synthetic_roots();
    for bad_cwd in [
        r"C:\Users\sample",
        r"C:\Users\sample\AppData",
        r"C:\Users\sample\AppData\Roaming",
        r"C:\Users\sample\AppData\Roaming\claude-switch",
        r"C:\Users\sample\.ssh",
        r"C:\Users\sample\.ssh\sub",
        r"C:\custom\codex",
        r"C:\custom",
    ] {
        assert!(private::denied_paths_for(Path::new(bad_cwd), &roots, &[]).is_err(), "{bad_cwd} must be refused");
    }
    assert!(private::denied_paths_for(Path::new(r"C:\Users\sample\Desktop\project"), &roots, &[]).is_ok());
    assert!(private::denied_paths_for(Path::new(r"C:\work"), &private::KnownRoots::default(), &[]).is_err());
}

#[test]
fn redirected_private_folder_junction_denies_both_logical_and_real_target() {
    let root = tempfile::tempdir().unwrap();
    let real_ssh = root.path().join("real-ssh");
    let home = root.path().join("home");
    let project = root.path().join("project");
    std::fs::create_dir_all(&real_ssh).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    let link = home.join(".ssh");
    let status = Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/J", link.to_str().unwrap(), real_ssh.to_str().unwrap()])
        .status()
        .unwrap();
    assert!(status.success(), "mklink /J failed");
    let roots = private::KnownRoots::from_env_only(&[
        ("USERPROFILE".into(), home.to_str().unwrap().into()),
        ("APPDATA".into(), home.join("AppData\\Roaming").to_str().unwrap().into()),
        ("LOCALAPPDATA".into(), home.join("AppData\\Local").to_str().unwrap().into()),
    ])
    .unwrap();
    let denied = private::denied_paths_for(&project, &roots, &[]).unwrap();
    let logical = private::normalize_plain_path(&link).unwrap();
    let canonical = private::normalize_plain_path(&std::fs::canonicalize(&real_ssh).unwrap()).unwrap();
    assert!(denied.iter().any(|p| p.eq_ignore_ascii_case(&logical)), "missing logical {logical}");
    assert!(denied.iter().any(|p| p.eq_ignore_ascii_case(&canonical)), "missing real target {canonical}");
}

#[test]
fn clean_profile_filters_missing_denied_paths_and_refuses_unexaminable_paths() {
    use std::collections::HashMap;

    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let fixture_private = temp.path().join("private şifre");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&fixture_private).unwrap();
    let cwd = local_dir(&project).unwrap();
    let fixture_canon = local_dir(&fixture_private).unwrap();
    let fixture_norm = private::normalize_plain_path(&fixture_canon).unwrap();

    // Clean, almost empty profile: USERPROFILE, APPDATA, LOCALAPPDATA exist; zero optional
    // private folders (.ssh, Chrome, Brave, Firefox, .aws, etc.) exist yet.
    let (roots, profile, roaming, local) = real_clean_profile_roots(temp.path());
    let args = ["cmd.exe".into(), "/d".into(), "/c".into(), "echo ok".into()];
    let empty_req = policy_with_roots(
        &cwd,
        false,
        &args,
        vec![("TEMP".into(), local.join("Temp").to_string_lossy().into_owned())],
        &roots,
        &[],
    )
    .unwrap();
    assert!(
        empty_req.filesystem.as_ref().unwrap().denied_paths.is_empty(),
        "clean profile with zero existing private folders must hand over zero missing denied_paths: {:?}",
        empty_req.filesystem.as_ref().unwrap().denied_paths
    );

    // Install-check style fixture that DOES exist is kept, while missing profile folders stay omitted.
    let protect = roaming.join(r"Microsoft\Protect");
    std::fs::create_dir_all(&protect).unwrap();
    let protect_norm = private::normalize_plain_path(&std::fs::canonicalize(&protect).unwrap()).unwrap();
    let req = policy_with_roots(
        &cwd,
        false,
        &args,
        vec![("TEMP".into(), local.join("Temp").to_string_lossy().into_owned())],
        &roots,
        std::slice::from_ref(&fixture_canon),
    )
    .unwrap();
    let denied = &req.filesystem.as_ref().unwrap().denied_paths;
    assert!(denied.iter().any(|p| p.eq_ignore_ascii_case(&protect_norm)), "missing existing Protect: {denied:?}");
    assert!(denied.iter().any(|p| p.eq_ignore_ascii_case(&fixture_norm)), "missing existing fixture: {denied:?}");
    for entry in denied {
        assert!(Path::new(entry).exists(), "non-existent path passed to PSEC denied_paths: {entry}");
    }
    assert!(!denied.iter().any(|p| p.to_ascii_lowercase().ends_with(r"\.ssh")));

    // Conflict checks and extra-writable validation STILL cover missing private folders.
    let all_candidates = private::denied_paths_for(&cwd, &roots, &[]).unwrap();
    assert!(private::denied_paths_for(&profile, &roots, &[]).is_err());
    assert!(private::denied_paths_for(&profile.join(".ssh"), &roots, &[]).is_err());
    assert!(private::validate_extra_writable_path(&profile.join(".ssh"), &roots, &all_candidates).is_err());
    assert!(private::validate_extra_writable_path(&local.join("Google"), &roots, &all_candidates).is_err());

    // Once `.ssh` appears on disk, the very next launch picks it up automatically.
    let ssh = profile.join(".ssh");
    std::fs::create_dir_all(&ssh).unwrap();
    let ssh_norm = private::normalize_plain_path(&std::fs::canonicalize(&ssh).unwrap()).unwrap();
    let next_req = policy_with_roots(
        &cwd,
        false,
        &args,
        vec![("TEMP".into(), local.join("Temp").to_string_lossy().into_owned())],
        &roots,
        &[],
    )
    .unwrap();
    assert!(
        next_req.filesystem.as_ref().unwrap().denied_paths.iter().any(|p| p.eq_ignore_ascii_case(&ssh_norm)),
        "newly created .ssh must be denied on the next launch"
    );

    // Unexaminable / access-denied targets, unreadable parents, and broken reparse points MUST refuse.
    struct FakeProbe {
        entries: HashMap<String, private::PathExistence>,
        targets: HashMap<String, private::PathExistence>,
        readable_parents: HashMap<String, bool>,
    }
    impl private::PathProbe for FakeProbe {
        fn entry_state(&self, path: &Path) -> private::PathExistence {
            self.entries
                .get(&path.to_string_lossy().to_ascii_lowercase())
                .copied()
                .unwrap_or(private::PathExistence::Missing)
        }
        fn target_state(&self, path: &Path) -> private::PathExistence {
            self.targets
                .get(&path.to_string_lossy().to_ascii_lowercase())
                .copied()
                .unwrap_or(private::PathExistence::Missing)
        }
        fn is_examinable_parent(&self, path: &Path) -> bool {
            self.readable_parents.get(&path.to_string_lossy().to_ascii_lowercase()).copied().unwrap_or(false)
        }
    }

    let ok_probe = FakeProbe {
        entries: HashMap::from([
            (r"c:\users\u".into(), private::PathExistence::Exists),
            (r"c:\users\u\.aws".into(), private::PathExistence::Exists),
            (r"c:\users\u\.ssh".into(), private::PathExistence::Missing),
        ]),
        targets: HashMap::new(),
        readable_parents: HashMap::from([(r"c:\users\u".into(), true)]),
    };
    let kept =
        private::filter_existing_denied_paths_with(&[r"C:\Users\u\.aws".into(), r"C:\Users\u\.ssh".into()], &ok_probe)
            .unwrap();
    assert_eq!(kept, vec![r"C:\Users\u\.aws".to_owned()]);

    // Access denied / unknown on target -> refuse.
    let denied_target_probe = FakeProbe {
        entries: HashMap::from([
            (r"c:\users\u".into(), private::PathExistence::Exists),
            (r"c:\users\u\.ssh".into(), private::PathExistence::Unexaminable),
        ]),
        targets: HashMap::new(),
        readable_parents: HashMap::from([(r"c:\users\u".into(), true)]),
    };
    assert!(private::filter_existing_denied_paths_with(&[r"C:\Users\u\.ssh".into()], &denied_target_probe).is_err());

    // Missing child under unreadable parent -> refuse.
    let unreadable_parent_probe = FakeProbe {
        entries: HashMap::from([
            (r"c:\users\u".into(), private::PathExistence::Exists),
            (r"c:\users\u\.ssh".into(), private::PathExistence::Missing),
        ]),
        targets: HashMap::new(),
        readable_parents: HashMap::from([(r"c:\users\u".into(), false)]),
    };
    assert!(
        private::filter_existing_denied_paths_with(&[r"C:\Users\u\.ssh".into()], &unreadable_parent_probe).is_err()
    );

    // Broken reparse point at a private path -> refuse.
    let broken_link_probe = FakeProbe {
        entries: HashMap::from([(r"c:\users\u\.ssh".into(), private::PathExistence::ReparsePoint)]),
        targets: HashMap::from([(r"c:\users\u\.ssh".into(), private::PathExistence::Missing)]),
        readable_parents: HashMap::new(),
    };
    assert!(private::filter_existing_denied_paths_with(&[r"C:\Users\u\.ssh".into()], &broken_link_probe).is_err());
}

#[test]
fn recovery_cleans_only_verified_dead_owned_containers_and_handles_unknown_claims_and_caps() {
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};

    // Real Windows PSEC moniker grammar: exact `sandbox.{GUID}` with braces.
    let real_moniker = "sandbox.{d945f4f3-85ed-4f7f-a428-27fa53d90ffc}";
    assert!(recovery::is_valid_sandbox_moniker(real_moniker));
    assert!(recovery::is_valid_sandbox_moniker("Sandbox.{D945F4F3-85ED-4F7F-A428-27FA53D90FFC}"));
    for invalid in [
        "sandbox.dead-0001",
        "sandbox.d945f4f3-85ed-4f7f-a428-27fa53d90ffc",
        "sandbox.{not-a-valid-guid-at-all-000000000000}",
        "sandbox.{d945f4f3-85ed-4f7f-a428-27fa53d90ffc}\\..\\x",
        "Microsoft.WindowsTerminal_123",
        "other.{d945f4f3-85ed-4f7f-a428-27fa53d90ffc}",
    ] {
        assert!(!recovery::is_valid_sandbox_moniker(invalid), "must reject {invalid}");
    }
    // Pure Win32 SID derivation (no MXC container created) succeeds for the real braced moniker
    // and passes mandatory tracking record shape validation.
    let derived_real_sid = recovery::derive_appcontainer_sid(real_moniker)
        .expect("DeriveAppContainerSidFromAppContainerName must accept real braced sandbox.{GUID}");
    assert!(recovery::is_valid_appcontainer_sid(&derived_real_sid), "{derived_real_sid}");
    assert!(recovery::validate_record_shape(&recovery::ContainerRecord {
        moniker: real_moniker.into(),
        sid: derived_real_sid,
        launcher_pid: 1234,
        launcher_start_ft: 5678,
        child_pid: 2345,
        child_start_ft: 6789,
    }));

    struct FakeOps {
        sids: HashMap<String, String>,
        proc_states: HashMap<(u32, u64), recovery::ProcessState>,
        sid_states: HashMap<String, recovery::ProcessState>,
        fail_delete: HashSet<String>,
        keep_pkg_after_delete: HashSet<String>,
        mappings: RefCell<HashMap<String, recovery::MappingState>>,
        packages: RefCell<HashMap<String, recovery::MappingState>>,
        deleted: RefCell<Vec<String>>,
    }

    impl recovery::RecoveryOps for FakeOps {
        fn derive_sid(&self, moniker: &str) -> Option<String> {
            self.sids.get(moniker).cloned()
        }
        fn process_state(&self, pid: u32, start_ft: u64) -> recovery::ProcessState {
            self.proc_states.get(&(pid, start_ft)).copied().unwrap_or(recovery::ProcessState::Dead)
        }
        fn pid_exists(&self, pid: u32) -> recovery::ProcessState {
            self.proc_states
                .iter()
                .find_map(|(&(p, _), &st)| (p == pid).then_some(st))
                .unwrap_or(recovery::ProcessState::Dead)
        }
        fn any_process_with_sid(&self, sid: &str) -> recovery::ProcessState {
            self.sid_states.get(sid).copied().unwrap_or(recovery::ProcessState::Dead)
        }
        fn delete_appcontainer_profile(&self, moniker: &str) -> std::result::Result<(), i32> {
            if self.fail_delete.contains(moniker) {
                return Err(-1);
            }
            self.deleted.borrow_mut().push(moniker.to_owned());
            if let Some(sid) = self.sids.get(moniker) {
                self.mappings.borrow_mut().insert(sid.clone(), recovery::MappingState::Absent);
            }
            if !self.keep_pkg_after_delete.contains(moniker) {
                self.packages.borrow_mut().insert(moniker.to_owned(), recovery::MappingState::Absent);
            }
            Ok(())
        }
        fn mapping_state(&self, sid: &str) -> recovery::MappingState {
            self.mappings.borrow().get(sid).copied().unwrap_or(recovery::MappingState::Absent)
        }
        fn package_state(&self, moniker: &str) -> recovery::MappingState {
            self.packages.borrow().get(moniker).copied().unwrap_or(recovery::MappingState::Absent)
        }
    }

    let root = tempfile::tempdir().unwrap();
    let ledger = root.path().join("ledger");
    let packages = root.path().join("Packages");
    std::fs::create_dir_all(&ledger).unwrap();
    std::fs::create_dir_all(&packages).unwrap();

    // Unrelated package folder: recovery NEVER recursively deletes package directories (F15).
    let unrelated_pkg = packages.join("sandbox.other-app-1111");
    std::fs::create_dir_all(&unrelated_pkg).unwrap();

    // 1. Valid confirmed-dead owned container (real Windows braced GUID moniker) ->
    //    DeleteAppContainerProfile removes mapping + package, record removed.
    let dead_moniker = real_moniker;
    let dead_sid = "S-1-15-2-1001";
    let dead_pkg = packages.join(dead_moniker);
    std::fs::create_dir_all(&dead_pkg).unwrap();
    let dead_rec = recovery::write_record(
        &ledger,
        &recovery::ContainerRecord {
            moniker: dead_moniker.into(),
            sid: dead_sid.into(),
            launcher_pid: 10,
            launcher_start_ft: 100,
            child_pid: 11,
            child_start_ft: 101,
        },
    )
    .unwrap();

    // 2. Active container (child alive): skipped.
    let live_moniker = "sandbox.{11111111-2222-3333-4444-555555555552}";
    let live_sid = "S-1-15-2-1002";
    let live_rec = recovery::write_record(
        &ledger,
        &recovery::ContainerRecord {
            moniker: live_moniker.into(),
            sid: live_sid.into(),
            launcher_pid: 20,
            launcher_start_ft: 200,
            child_pid: 21,
            child_start_ft: 201,
        },
    )
    .unwrap();

    // 3. Unknown liveness (F16): MUST be left alone (no DeleteAppContainerProfile, record preserved).
    let unk_moniker = "sandbox.{11111111-2222-3333-4444-555555555553}";
    let unk_sid = "S-1-15-2-1003";
    let unk_rec = recovery::write_record(
        &ledger,
        &recovery::ContainerRecord {
            moniker: unk_moniker.into(),
            sid: unk_sid.into(),
            launcher_pid: 30,
            launcher_start_ft: 300,
            child_pid: 31,
            child_start_ft: 301,
        },
    )
    .unwrap();

    // 4. Forged / invalid records -> rejected and preserved for diagnosis.
    let bad_prefix_rec = recovery::write_record(
        &ledger,
        &recovery::ContainerRecord {
            moniker: "Microsoft.WindowsTerminal_123".into(),
            sid: "S-1-15-2-9999".into(),
            launcher_pid: 40,
            launcher_start_ft: 400,
            child_pid: 41,
            child_start_ft: 401,
        },
    )
    .unwrap();

    // 5. Interrupted prior claim file (F18): must be restored and cleaned on next pass under the lock.
    let claimed_moniker = "sandbox.{11111111-2222-3333-4444-555555555554}";
    let claimed_sid = "S-1-15-2-1004";
    let reclaimed_orig = recovery::write_record(
        &ledger,
        &recovery::ContainerRecord {
            moniker: claimed_moniker.into(),
            sid: claimed_sid.into(),
            launcher_pid: 50,
            launcher_start_ft: 500,
            child_pid: 51,
            child_start_ft: 501,
        },
    )
    .unwrap();
    let stale_claim = ledger.join(format!("{}.claiming.99999", reclaimed_orig.file_name().unwrap().to_str().unwrap()));
    std::fs::rename(&reclaimed_orig, &stale_claim).unwrap();

    // 6. Failed DeleteAppContainerProfile: record restored to .json and counted as failed.
    let fail_moniker = "sandbox.{11111111-2222-3333-4444-555555555555}";
    let fail_sid = "S-1-15-2-1005";
    let fail_rec = recovery::write_record(
        &ledger,
        &recovery::ContainerRecord {
            moniker: fail_moniker.into(),
            sid: fail_sid.into(),
            launcher_pid: 60,
            launcher_start_ft: 600,
            child_pid: 61,
            child_start_ft: 601,
        },
    )
    .unwrap();

    // 7. DeleteAppContainerProfile succeeded on mapping but left Packages\sandbox.{GUID} behind:
    //    MUST report as unresolved (failed) and MUST NOT delete the folder ourselves.
    let leftover_pkg_moniker = "sandbox.{11111111-2222-3333-4444-555555555556}";
    let leftover_pkg_sid = "S-1-15-2-1006";
    let leftover_pkg_dir = packages.join(leftover_pkg_moniker);
    std::fs::create_dir_all(&leftover_pkg_dir).unwrap();
    let leftover_pkg_rec = recovery::write_record(
        &ledger,
        &recovery::ContainerRecord {
            moniker: leftover_pkg_moniker.into(),
            sid: leftover_pkg_sid.into(),
            launcher_pid: 70,
            launcher_start_ft: 700,
            child_pid: 71,
            child_start_ft: 701,
        },
    )
    .unwrap();

    let ops = FakeOps {
        sids: HashMap::from([
            (dead_moniker.into(), dead_sid.into()),
            (live_moniker.into(), live_sid.into()),
            (unk_moniker.into(), unk_sid.into()),
            (claimed_moniker.into(), claimed_sid.into()),
            (fail_moniker.into(), fail_sid.into()),
            (leftover_pkg_moniker.into(), leftover_pkg_sid.into()),
        ]),
        proc_states: HashMap::from([((21, 201), recovery::ProcessState::Alive)]),
        sid_states: HashMap::from([(unk_sid.into(), recovery::ProcessState::Unknown)]),
        fail_delete: HashSet::from([fail_moniker.into()]),
        keep_pkg_after_delete: HashSet::from([leftover_pkg_moniker.into()]),
        mappings: RefCell::new(HashMap::from([
            (dead_sid.into(), recovery::MappingState::Present),
            (live_sid.into(), recovery::MappingState::Present),
            (unk_sid.into(), recovery::MappingState::Present),
            (claimed_sid.into(), recovery::MappingState::Present),
            (fail_sid.into(), recovery::MappingState::Present),
            (leftover_pkg_sid.into(), recovery::MappingState::Present),
        ])),
        packages: RefCell::new(HashMap::from([
            (dead_moniker.into(), recovery::MappingState::Present),
            (live_moniker.into(), recovery::MappingState::Present),
            (unk_moniker.into(), recovery::MappingState::Present),
            (claimed_moniker.into(), recovery::MappingState::Present),
            (fail_moniker.into(), recovery::MappingState::Present),
            (leftover_pkg_moniker.into(), recovery::MappingState::Present),
        ])),
        deleted: RefCell::new(Vec::new()),
    };

    let summary = recovery::recover_in_with_limit(&ledger, &ops, 16);
    assert_eq!(summary.inspected, 7);
    assert_eq!(summary.cleaned, 2);
    assert_eq!(summary.active_skipped, 1);
    assert_eq!(summary.unknown_skipped, 1);
    assert_eq!(summary.rejected_invalid, 1);
    assert_eq!(summary.failed, 2);
    let mut deleted = ops.deleted.borrow().clone();
    deleted.sort();
    let mut expected_deleted =
        vec![dead_moniker.to_owned(), claimed_moniker.to_owned(), leftover_pkg_moniker.to_owned()];
    expected_deleted.sort();
    assert_eq!(deleted, expected_deleted);
    assert!(!dead_rec.exists() && !stale_claim.exists() && !reclaimed_orig.exists());
    // Package directories are NEVER recursively deleted by Switch itself (F15); leftover package stays on disk and record stays unresolved.
    assert!(dead_pkg.exists() && unrelated_pkg.exists() && leftover_pkg_dir.exists());
    assert!(
        live_rec.exists()
            && unk_rec.exists()
            && bad_prefix_rec.exists()
            && fail_rec.exists()
            && leftover_pkg_rec.exists()
    );
    assert!(summary.health_error().is_none());

    // Records waiting because of the per-pass limit (deferred_cap) are NOT failures and must
    // NEVER lock out auto mode; only real unresolved failures (>= MAX_UNRESOLVED_RECORDS) switch it off.
    let capped_ledger = root.path().join("capped-ledger");
    std::fs::create_dir_all(&capped_ledger).unwrap();
    for i in 0..10u32 {
        std::fs::write(capped_ledger.join(format!("bad-{i}.json")), b"not-json").unwrap();
    }
    let capped = recovery::recover_in_with_limit(&capped_ledger, &ops, 4);
    assert_eq!(capped.inspected, 4);
    assert_eq!(capped.deferred_cap, 6);
    assert_eq!(capped.unresolved(), 4);
    assert!(capped.health_error().is_none(), "4 real failures below threshold must not lock out");
    let capped_full = recovery::recover_in_with_limit(&capped_ledger, &ops, 16);
    assert_eq!(capped_full.unresolved(), 10);
    let msg = capped_full.health_error().expect("10 real invalid records must produce a recovery warning");
    assert!(!msg.contains("switched off") && msg.contains("10 unresolved"), "{msg}");

    // Bounded multi-step recovery cleans many dead records across steps without locking out,
    // and leaves remaining deferred records without error if more than max_passes*max_per_pass exist.
    let multi_ledger = root.path().join("multi-ledger");
    std::fs::create_dir_all(&multi_ledger).unwrap();
    let mut multi_sids = HashMap::new();
    let mut multi_maps = HashMap::new();
    let mut multi_pkgs = HashMap::new();
    for i in 0..40u32 {
        let moniker = format!("sandbox.{{22222222-2222-3333-4444-{i:012x}}}");
        let sid = format!("S-1-15-2-{}", 2000 + i);
        recovery::write_record(
            &multi_ledger,
            &recovery::ContainerRecord {
                moniker: moniker.clone(),
                sid: sid.clone(),
                launcher_pid: 1000 + i,
                launcher_start_ft: 1000 + u64::from(i),
                child_pid: 2000 + i,
                child_start_ft: 2000 + u64::from(i),
            },
        )
        .unwrap();
        multi_sids.insert(moniker.clone(), sid.clone());
        multi_maps.insert(sid, recovery::MappingState::Present);
        multi_pkgs.insert(moniker, recovery::MappingState::Present);
    }
    let multi_ops = FakeOps {
        sids: multi_sids,
        proc_states: HashMap::new(),
        sid_states: HashMap::new(),
        fail_delete: HashSet::new(),
        keep_pkg_after_delete: HashSet::new(),
        mappings: RefCell::new(multi_maps),
        packages: RefCell::new(multi_pkgs),
        deleted: RefCell::new(Vec::new()),
    };
    // First bounded call with 2 passes of 8 cleans 16 and leaves 24 deferred — NO lockout!
    let step1 = recovery::recover_bounded(&multi_ledger, &multi_ops, 8, 2);
    assert_eq!(step1.cleaned, 16);
    assert_eq!(step1.deferred_cap, 24);
    assert_eq!(step1.unresolved(), 0);
    assert!(step1.health_error().is_none(), "deferred records must never trigger auto-mode lockout");
    // Next bounded call cleans the remaining 24 in 3 passes.
    let step2 = recovery::recover_bounded(&multi_ledger, &multi_ops, 8, 4);
    assert_eq!(step2.cleaned, 24);
    assert_eq!(step2.deferred_cap, 0);
    assert_eq!(step2.unresolved(), 0);
    assert!(step2.health_error().is_none());

    // Parent-side record settlement removes the record ONLY when processes are Dead and both
    // mapping and package are Absent; otherwise retains it for recovery.
    let settle_dir = root.path().join("settle-ledger");
    std::fs::create_dir_all(&settle_dir).unwrap();
    let gone_moniker = "sandbox.{33333333-2222-3333-4444-555555555551}";
    let gone_sid = "S-1-15-2-3001";
    let gone_rec = recovery::write_record(
        &settle_dir,
        &recovery::ContainerRecord {
            moniker: gone_moniker.into(),
            sid: gone_sid.into(),
            launcher_pid: 310,
            launcher_start_ft: 3100,
            child_pid: 311,
            child_start_ft: 3110,
        },
    )
    .unwrap();
    let still_present_moniker = "sandbox.{33333333-2222-3333-4444-555555555552}";
    let still_present_sid = "S-1-15-2-3002";
    let present_rec = recovery::write_record(
        &settle_dir,
        &recovery::ContainerRecord {
            moniker: still_present_moniker.into(),
            sid: still_present_sid.into(),
            launcher_pid: 320,
            launcher_start_ft: 3200,
            child_pid: 321,
            child_start_ft: 3210,
        },
    )
    .unwrap();
    let alive_moniker = "sandbox.{33333333-2222-3333-4444-555555555553}";
    let alive_sid = "S-1-15-2-3003";
    let alive_rec = recovery::write_record(
        &settle_dir,
        &recovery::ContainerRecord {
            moniker: alive_moniker.into(),
            sid: alive_sid.into(),
            launcher_pid: 330,
            launcher_start_ft: 3300,
            child_pid: 331,
            child_start_ft: 3310,
        },
    )
    .unwrap();
    let settle_ops = FakeOps {
        sids: HashMap::from([
            (gone_moniker.into(), gone_sid.into()),
            (still_present_moniker.into(), still_present_sid.into()),
            (alive_moniker.into(), alive_sid.into()),
        ]),
        proc_states: HashMap::from([((331, 3310), recovery::ProcessState::Alive)]),
        sid_states: HashMap::new(),
        fail_delete: HashSet::new(),
        keep_pkg_after_delete: HashSet::new(),
        mappings: RefCell::new(HashMap::from([
            (gone_sid.into(), recovery::MappingState::Absent),
            (still_present_sid.into(), recovery::MappingState::Present),
            (alive_sid.into(), recovery::MappingState::Absent),
        ])),
        packages: RefCell::new(HashMap::from([
            (gone_moniker.into(), recovery::MappingState::Absent),
            (still_present_moniker.into(), recovery::MappingState::Absent),
            (alive_moniker.into(), recovery::MappingState::Absent),
        ])),
        deleted: RefCell::new(Vec::new()),
    };
    assert_eq!(
        recovery::settle_record_with_retries(&gone_rec, &settle_ops, 1, Duration::ZERO),
        recovery::SettleOutcome::Settled
    );
    assert!(!gone_rec.exists());
    assert_eq!(
        recovery::settle_record_with_retries(&gone_rec, &settle_ops, 1, Duration::ZERO),
        recovery::SettleOutcome::AlreadyGone
    );
    assert_eq!(
        recovery::settle_record_with_retries(&present_rec, &settle_ops, 1, Duration::ZERO),
        recovery::SettleOutcome::Retained
    );
    assert!(present_rec.exists(), "record must stay when mapping is still Present");
    assert_eq!(
        recovery::settle_record_with_retries(&alive_rec, &settle_ops, 1, Duration::ZERO),
        recovery::SettleOutcome::Retained
    );
    assert!(alive_rec.exists(), "record must stay when container process is still Alive");

    // B3: 2 stuck records sorting FIRST + 20 recoverable records across 6 batches of 4 must
    // visit each distinct record ONCE (unresolved == 2, never double-counted to 12 -> no lockout).
    let b3_dir = root.path().join("b3-mixed-ledger");
    std::fs::create_dir_all(&b3_dir).unwrap();
    std::fs::write(b3_dir.join("00-stuck-1.json"), b"not-json").unwrap();
    std::fs::write(b3_dir.join("00-stuck-2.json"), b"not-json").unwrap();
    let mut b3_sids = HashMap::new();
    let mut b3_maps = HashMap::new();
    let mut b3_pkgs = HashMap::new();
    for i in 0..20u32 {
        let moniker = format!("sandbox.{{44444444-2222-3333-4444-{i:012x}}}");
        let sid = format!("S-1-15-2-{}", 4000 + i);
        let rec = recovery::ContainerRecord {
            moniker: moniker.clone(),
            sid: sid.clone(),
            launcher_pid: 4000 + i,
            launcher_start_ft: 4000 + u64::from(i),
            child_pid: 5000 + i,
            child_start_ft: 5000 + u64::from(i),
        };
        std::fs::write(b3_dir.join(format!("10-good-{i:02}.json")), serde_json::to_vec(&rec).unwrap()).unwrap();
        b3_sids.insert(moniker.clone(), sid.clone());
        b3_maps.insert(sid, recovery::MappingState::Present);
        b3_pkgs.insert(moniker, recovery::MappingState::Present);
    }
    let b3_ops = FakeOps {
        sids: b3_sids,
        proc_states: HashMap::new(),
        sid_states: HashMap::new(),
        fail_delete: HashSet::new(),
        keep_pkg_after_delete: HashSet::new(),
        mappings: RefCell::new(b3_maps),
        packages: RefCell::new(b3_pkgs),
        deleted: RefCell::new(Vec::new()),
    };
    let b3 = recovery::recover_bounded(&b3_dir, &b3_ops, 4, 8);
    assert_eq!(b3.inspected, 22);
    assert_eq!(b3.cleaned, 20);
    assert_eq!(b3.rejected_invalid, 2);
    assert_eq!(b3.unresolved(), 2);
    assert!(b3.health_error().is_none(), "2 distinct stuck records must not trigger lockout: {b3:?}");

    // B4: a full initial batch of stuck records (cleaned=0) must NOT starve later batches;
    // leftover `.tmp` files are reconciled safely; retained settlements count in launch health.
    let b4_dir = root.path().join("b4-starve-ledger");
    std::fs::create_dir_all(&b4_dir).unwrap();
    for i in 0..5u32 {
        std::fs::write(b4_dir.join(format!("00-bad-{i}.json")), b"corrupt").unwrap();
    }
    let mut b4_sids = HashMap::new();
    let mut b4_maps = HashMap::new();
    let mut b4_pkgs = HashMap::new();
    for i in 0..6u32 {
        let moniker = format!("sandbox.{{55555555-2222-3333-4444-{i:012x}}}");
        let sid = format!("S-1-15-2-{}", 5000 + i);
        let rec = recovery::ContainerRecord {
            moniker: moniker.clone(),
            sid: sid.clone(),
            launcher_pid: 6000 + i,
            launcher_start_ft: 6000 + u64::from(i),
            child_pid: 7000 + i,
            child_start_ft: 7000 + u64::from(i),
        };
        std::fs::write(b4_dir.join(format!("10-ok-{i:02}.json")), serde_json::to_vec(&rec).unwrap()).unwrap();
        b4_sids.insert(moniker.clone(), sid.clone());
        b4_maps.insert(sid, recovery::MappingState::Present);
        b4_pkgs.insert(moniker, recovery::MappingState::Present);
    }
    // Complete `.tmp` with dead container -> cleaned; truncated `.tmp` with dead PID -> cleaned;
    // truncated `.tmp` with live PID -> retained as stale_tmp.
    let tmp_dead_moniker = "sandbox.{55555555-2222-3333-4444-999999999991}";
    let tmp_dead_sid = "S-1-15-2-5991";
    b4_sids.insert(tmp_dead_moniker.into(), tmp_dead_sid.into());
    b4_maps.insert(tmp_dead_sid.into(), recovery::MappingState::Present);
    b4_pkgs.insert(tmp_dead_moniker.into(), recovery::MappingState::Present);
    let tmp_complete = b4_dir.join("6991-complete.json.tmp");
    std::fs::write(
        &tmp_complete,
        serde_json::to_vec(&recovery::ContainerRecord {
            moniker: tmp_dead_moniker.into(),
            sid: tmp_dead_sid.into(),
            launcher_pid: 6991,
            launcher_start_ft: 6991,
            child_pid: 7991,
            child_start_ft: 7991,
        })
        .unwrap(),
    )
    .unwrap();
    let tmp_trunc_dead = b4_dir.join("6992-trunc.json.tmp");
    std::fs::write(&tmp_trunc_dead, b"{\"moniker\":").unwrap();
    let tmp_trunc_live = b4_dir.join("6993-live.json.tmp");
    std::fs::write(&tmp_trunc_live, b"{\"moniker\":").unwrap();

    let b4_ops = FakeOps {
        sids: b4_sids,
        proc_states: HashMap::from([((6993, 0), recovery::ProcessState::Alive)]),
        sid_states: HashMap::new(),
        fail_delete: HashSet::new(),
        keep_pkg_after_delete: HashSet::new(),
        mappings: RefCell::new(b4_maps),
        packages: RefCell::new(b4_pkgs),
        deleted: RefCell::new(Vec::new()),
    };
    let b4 = recovery::recover_bounded(&b4_dir, &b4_ops, 4, 4);
    assert_eq!(b4.cleaned, 8, "6 later .json + 1 complete dead .tmp + 1 truncated dead-PID .tmp: {b4:?}");
    assert_eq!(b4.rejected_invalid, 5);
    assert_eq!(b4.stale_tmp, 1);
    assert_eq!(b4.deferred_cap, 0);
    assert!(!tmp_complete.exists() && !tmp_trunc_dead.exists());
    assert!(tmp_trunc_live.exists(), "live writer's .tmp must stay untouched");

    // Leftover ended-sandbox records or retained settlements must NEVER switch auto mode off
    // (at most a warning log line).
    assert!(recovery::check_health_for_launch_in(&b4_dir, recovery::MAX_UNRESOLVED_RECORDS - 1).is_ok());
    assert!(
        recovery::check_health_for_launch_in(&b4_dir, recovery::MAX_UNRESOLVED_RECORDS + 5).is_ok(),
        "leftover retained settlements must never switch auto mode off"
    );
    for i in 0..=recovery::MAX_UNRESOLVED_RECORDS {
        std::fs::write(b4_dir.join(format!("leftover-{i}.tmp")), b"{").unwrap();
    }
    assert!(
        recovery::check_health_for_launch_in(&b4_dir, recovery::MAX_UNRESOLVED_RECORDS).is_ok(),
        "leftover .tmp files must never switch auto mode off"
    );

    // Per-user exclusive lock prevents overlapping recovery passes (F18) and interrupts settlement (B5).
    let lock = recovery::UserRecoveryLock::try_acquire(&capped_ledger).unwrap().expect("acquire first lock");
    let blocked = recovery::recover_in_with_limit(&capped_ledger, &ops, 16);
    assert!(blocked.locked_out, "second concurrent pass must see locked_out");
    drop(lock);

    // B5: refused process inspection (ERROR_ACCESS_DENIED) counts strictly as Unknown, never Gone.
    assert_eq!(
        recovery::classify_process_inspect_error(windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED),
        recovery::SidInspect::Unknown
    );
    assert_eq!(
        recovery::classify_process_inspect_error(windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER),
        recovery::SidInspect::Gone
    );

    // B5: interrupted settlement (UserRecoveryLock held) keeps the record intact until lock releases.
    let settle_lock = recovery::UserRecoveryLock::try_acquire(&settle_dir).unwrap().expect("hold lock");
    let locked_rec = recovery::write_record(
        &settle_dir,
        &recovery::ContainerRecord {
            moniker: gone_moniker.into(),
            sid: gone_sid.into(),
            launcher_pid: 310,
            launcher_start_ft: 3100,
            child_pid: 311,
            child_start_ft: 3110,
        },
    )
    .unwrap();
    assert_eq!(
        recovery::settle_record_with_retries(&locked_rec, &settle_ops, 1, Duration::ZERO),
        recovery::SettleOutcome::Retained
    );
    assert!(locked_rec.exists(), "interrupted/contended settlement must keep record");
    drop(settle_lock);
    assert_eq!(
        recovery::settle_record_with_retries(&locked_rec, &settle_ops, 1, Duration::ZERO),
        recovery::SettleOutcome::Settled
    );
    assert!(!locked_rec.exists(), "record must settle once lock releases and container is confirmed gone");

    // B5: ContainerGuard::finish_with obeys the same unified contract as settlement and recovery.
    let guard_rec_present = root.path().join("present.json");
    std::fs::write(&guard_rec_present, b"{}").unwrap();
    recovery::ContainerGuard::for_test(
        guard_rec_present.clone(),
        recovery::ContainerRecord {
            moniker: fail_moniker.into(),
            sid: fail_sid.into(),
            launcher_pid: 60,
            launcher_start_ft: 600,
            child_pid: 61,
            child_start_ft: 601,
        },
    )
    .finish_with(&ops);
    assert!(guard_rec_present.exists(), "record must stay when mapping is still Present");

    let guard_rec_pkg_left = root.path().join("pkg-left.json");
    std::fs::write(&guard_rec_pkg_left, b"{}").unwrap();
    recovery::ContainerGuard::for_test(
        guard_rec_pkg_left.clone(),
        recovery::ContainerRecord {
            moniker: leftover_pkg_moniker.into(),
            sid: leftover_pkg_sid.into(),
            launcher_pid: 70,
            launcher_start_ft: 700,
            child_pid: 71,
            child_start_ft: 701,
        },
    )
    .finish_with(&ops);
    assert!(guard_rec_pkg_left.exists(), "record must stay when package dir is still Present");

    // Unknown liveness (refused inspection) keeps the record EVEN on normal completion!
    let guard_rec_unknown = root.path().join("unknown.json");
    std::fs::write(&guard_rec_unknown, b"{}").unwrap();
    let unk_absent_ops = FakeOps {
        sids: HashMap::from([(unk_moniker.into(), unk_sid.into())]),
        proc_states: HashMap::new(),
        sid_states: HashMap::from([(unk_sid.into(), recovery::ProcessState::Unknown)]),
        fail_delete: HashSet::new(),
        keep_pkg_after_delete: HashSet::new(),
        mappings: RefCell::new(HashMap::from([(unk_sid.into(), recovery::MappingState::Absent)])),
        packages: RefCell::new(HashMap::from([(unk_moniker.into(), recovery::MappingState::Absent)])),
        deleted: RefCell::new(Vec::new()),
    };
    recovery::ContainerGuard::for_test(
        guard_rec_unknown.clone(),
        recovery::ContainerRecord {
            moniker: unk_moniker.into(),
            sid: unk_sid.into(),
            launcher_pid: 30,
            launcher_start_ft: 300,
            child_pid: 31,
            child_start_ft: 301,
        },
    )
    .finish_with(&unk_absent_ops);
    assert!(guard_rec_unknown.exists(), "refused/unknown liveness must keep record even on normal completion (B5)");

    let guard_rec_absent = root.path().join("absent.json");
    std::fs::write(&guard_rec_absent, b"{}").unwrap();
    recovery::ContainerGuard::for_test(
        guard_rec_absent.clone(),
        recovery::ContainerRecord {
            moniker: dead_moniker.into(),
            sid: dead_sid.into(),
            launcher_pid: 10,
            launcher_start_ft: 100,
            child_pid: 11,
            child_start_ft: 101,
        },
    )
    .finish_with(&ops);
    assert!(!guard_rec_absent.exists(), "record must be removed once B5 contract confirms OwnedAndAbsent");
}

#[test]
fn environment_strips_tmpdir_and_request_and_keeps_platform_temp_vars() {
    use std::ffi::OsString;
    let base = || {
        vec![
            (OsString::from("SystemRoot"), OsString::from(r"C:\Windows")),
            (OsString::from("SystemDrive"), OsString::from("C:")),
            (OsString::from("LOCALAPPDATA"), OsString::from(r"C:\Users\u\AppData\Local")),
            (OsString::from("TMPDIR"), OsString::from(r"C:\host\tmpdir")),
            (OsString::from(REQUEST), OsString::from("secret")),
            (OsString::from(RECORD_FILE), OsString::from(r"C:\Users\u\AppData\Local\claude-switch\mxc-active\1.json")),
        ]
    };
    let env = environment_from(base(), Path::new(r"C:\Users\u\AppData\Local\Temp")).unwrap();
    assert!(!env.iter().any(|(k, _)| k.eq_ignore_ascii_case("TMPDIR")));
    assert!(!env.iter().any(|(k, _)| k.eq_ignore_ascii_case(REQUEST)));
    assert!(!env.iter().any(|(k, _)| k.eq_ignore_ascii_case(RECORD_FILE)));
    assert!(env.iter().any(|(k, v)| k == "TEMP" && v == r"C:\Users\u\AppData\Local\Temp"));
    assert!(env.iter().any(|(k, v)| k == "TMP" && v == r"C:\Users\u\AppData\Local\Temp"));

    for required in ["SystemRoot", "SystemDrive", "LOCALAPPDATA"] {
        let missing: Vec<_> = base().into_iter().filter(|(k, _)| !k.eq_ignore_ascii_case(required)).collect();
        assert!(environment_from(missing, Path::new(r"C:\Temp")).is_err(), "missing {required} must fail");
    }

    assert!(is_container_package_temp(r"C:\Users\u\AppData\Local\Packages\sandbox.abc-123\AC\Temp"));
    assert!(is_container_package_temp(
        r"C:\Users\csTestAdmin\AppData\Local\Packages\sandbox.{d945f4f3-85ed-4f7f-a428-27fa53d90ffc}\AC\Temp"
    ));
    assert!(is_container_package_temp(r"C:\Users\u\AppData\Local\Packages\Sandbox.ABC\AC\Temp\"));
    assert!(!is_container_package_temp(r"C:\Users\u\AppData\Local\Temp\switch-mxc-123"));
}

pub(super) fn test_machine() -> bool {
    let is = |key, value: &str| std::env::var(key).as_deref() == Ok(value);
    (is("GITHUB_ACTIONS", "true")
        && is("RUNNER_ENVIRONMENT", "github-hosted")
        && Path::new(r"C:\hostedtoolcache\windows").is_dir())
        || (is("USERNAME", "csTestAdmin")
            && std::fs::read_to_string(r"C:\claude-switch-sandbox-test-machine.txt")
                .is_ok_and(|s| s.trim() == "Claude Switch may set up and break its sandbox on this virtual machine."))
}

#[test]
#[ignore = "only a child of the disposable-machine smoke test"]
fn launcher() {
    assert!(test_machine());
    // Exact production launcher path: waits for parent job confirmation before probe() and launch.
    std::process::exit(finish(run()));
}

fn execute(cwd: &Path, sandbox: Option<bool>, program: &str, args: &[&str]) -> String {
    let mut cmd = Command::new(program);
    cmd.current_dir(cwd).args(args);
    let mut status_file = None;
    if let Some(network) = sandbox {
        let prepared = prepare_command(&Sandbox::for_folder(cwd, network), cmd).unwrap();
        cmd = prepared.command;
        status_file = prepared.launcher_status;
    }
    let out = if sandbox.is_some() {
        let _lease = crate::tools::sandbox_budget::global().try_acquire().unwrap();
        let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        release_launcher(&mut child).unwrap();
        child.wait_with_output().unwrap()
    } else {
        cmd.output().unwrap()
    };
    let launcher_note = status_file
        .as_deref()
        .and_then(|p| {
            let txt = std::fs::read_to_string(p).ok();
            let _ = std::fs::remove_file(p);
            txt
        })
        .unwrap_or_default();
    let output = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "{program} {}: {output} {} {launcher_note}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    output
}

fn powershell(cwd: &Path, sandbox: Option<bool>, script: &str) -> String {
    execute(cwd, sandbox, "powershell.exe", &["-NoProfile", "-NonInteractive", "-Command", script])
}

#[test]
#[ignore = "requires a disposable Windows VM or a hosted runner"]
fn smoke() {
    assert!(test_machine());
    if let Err(reason) = probe() {
        println!("MXC SKIPPED: {reason}");
        return;
    }
    recovery::ensure_startup_recovery().unwrap();
    verify_installation().unwrap();
    let missing_deny = verify_installation_without_denied_fixture();
    assert!(
        missing_deny.as_ref().is_err_and(|e| e.contains("denied fixture was readable")),
        "verify_installation must fail when private folder is left out of deny list: {missing_deny:?}"
    );
    println!("Local launch and file check passed (including missing-deny negative control)");
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("a project");
    std::fs::create_dir_all(dir.join(".git/hooks")).unwrap();
    std::fs::create_dir(dir.join(".claude")).unwrap();
    failed_launch(&dir);
    for (program, args, expected) in [
        ("cmd.exe", &["/d", "/c", "echo", "hello"][..], "hello"),
        ("powershell.exe", &["-NoProfile", "-Command", "'hello'"], "hello"),
        ("pwsh.exe", &["-NoProfile", "-Command", "'hello'"], "hello"),
        ("git.exe", &["--version"], "git version"),
        ("python.exe", &["-c", "print('hello')"], "hello"),
        ("node.exe", &["-e", "console.log('hello')"], "hello"),
        ("cargo.exe", &["--version"], "cargo "),
        (r"C:\Program Files\Git\bin\bash.exe", &["--noprofile", "--norc", "-c", "echo hello"], "hello"),
    ] {
        if !std::env::split_paths(&std::env::var_os("PATH").unwrap()).any(|p| p.join(program).is_file()) {
            assert!(!matches!(program, "cmd.exe" | "powershell.exe"));
            println!("Not installed: {program}");
            continue;
        }
        for mode in [None, Some(false)] {
            assert!(execute(&dir, mode, program, args).contains(expected), "{program} {mode:?}");
        }
        println!("Passed: {program}");
    }
    let writes = r#"$ErrorActionPreference='Stop'; [IO.File]::WriteAllText((Join-Path $pwd 'inside'),'ok'); [IO.File]::WriteAllText((Join-Path $env:TEMP 'scratch'),'ok'); 'wrote-both'"#;
    assert!(powershell(&dir, Some(false), writes).contains("wrote-both"));
    assert_eq!(std::fs::read_to_string(dir.join("inside")).unwrap(), "ok");
    println!("Project and temporary writes passed");

    for relative in ["../outside", ".git/hooks/check", ".claude/check", ".mcp.json"] {
        let target = dir.join(relative);
        let script = format!(
            r#"try {{ [IO.File]::WriteAllText((Join-Path $pwd '{relative}'),'new'); 'written' }} catch [UnauthorizedAccessException] {{ 'denied' }}"#
        );
        assert!(powershell(&dir, None, &script).contains("written"));
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
        std::fs::write(&target, "old").unwrap();
        assert!(powershell(&dir, Some(false), &script).contains("denied"), "{relative}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        let read = format!(r#"[IO.File]::ReadAllText((Join-Path $pwd '{relative}'))"#);
        for mode in [None, Some(false)] {
            assert!(powershell(&dir, mode, &read).lines().any(|line| line == "old"), "{relative} {mode:?}");
        }
        println!("Read allowed, write denied: {relative}");
    }

    let listener = (38200..38220).find_map(|port| std::net::TcpListener::bind(("127.0.0.1", port)).ok()).unwrap();
    let port = listener.local_addr().unwrap().port();
    let script = format!(
        "try {{ $s=[Net.Sockets.TcpClient]::new('127.0.0.1',{port}); $s.Dispose(); 'connected' }} catch [Net.Sockets.SocketException] {{ 'denied' }}"
    );
    for (mode, expected) in [(None, "connected"), (Some(false), "denied"), (Some(true), "connected")] {
        assert!(powershell(&dir, mode, &script).contains(expected), "loopback {mode:?}");
    }
    println!("Loopback control and both network policies passed");
    cancellation(&dir);
    println!("Cancellation ended the live grandchild");
    println!("MXC PASSED");
}

fn failed_launch(cwd: &Path) {
    let marker = cwd.join("ran.txt");
    let mut cmd = Command::new("cmd.exe");
    cmd.current_dir(cwd).args(["/d", "/c", "echo ran>ran.txt"]).env_remove("LOCALAPPDATA");
    assert!(cmd.status().unwrap().success());
    assert!(marker.is_file());
    std::fs::remove_file(&marker).unwrap();
    let prepared = prepare_command(&Sandbox::for_folder(cwd, false), cmd).unwrap();
    let mut wrapped = prepared.command;
    let mut child = wrapped.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    release_launcher(&mut child).unwrap();
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(125));
    if let Some(status_path) = prepared.launcher_status {
        let status_txt = std::fs::read_to_string(&status_path).unwrap_or_default();
        let _ = std::fs::remove_file(&status_path);
        assert!(status_txt.contains("LOCALAPPDATA"), "expected trusted launcher status reason: {status_txt}");
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("MXC command failed:") && stderr.contains("LOCALAPPDATA"),
        "expected launcher failure mentioning LOCALAPPDATA, got: {stderr}"
    );
    assert!(!marker.exists());
    println!("Missing required environment stopped launch without running the command");
}

#[test]
fn sandbox_command_injects_temp_alignment_only_for_powershell() {
    let dir = tempfile::tempdir().unwrap();
    let mut ps_cmd = crate::tools::bash::shell("Write-Output ok");
    ps_cmd.current_dir(dir.path());
    let wrapped = command(&Sandbox::for_folder(dir.path(), false), ps_cmd).unwrap();
    let req = wrapped
        .get_envs()
        .find_map(|(k, v)| (k == REQUEST).then(|| v.unwrap().to_string_lossy().into_owned()))
        .expect("encoded MXC request");
    let parsed: LauncherRequest = serde_json::from_str(&req).unwrap();
    assert!(!parsed.parent_denied.is_empty(), "parent snapshot must carry explicit denied paths");
    let script = parsed.argv.last().unwrap();
    assert!(script.contains(PS_SANDBOX_TEMP_ALIGN), "sandboxed PowerShell must align TMP/TMPDIR: {script}");

    let mut plain_cmd = Command::new("cmd.exe");
    plain_cmd.args(["/D", "/C", "echo ok"]).current_dir(dir.path());
    let wrapped_cmd = command(&Sandbox::for_folder(dir.path(), false), plain_cmd).unwrap();
    let req_cmd = wrapped_cmd
        .get_envs()
        .find_map(|(k, v)| (k == REQUEST).then(|| v.unwrap().to_string_lossy().into_owned()))
        .expect("encoded MXC request");
    let parsed_cmd: LauncherRequest = serde_json::from_str(&req_cmd).unwrap();
    assert!(!parsed_cmd.argv.join(" ").contains("Packages\\sandbox."), "non-PowerShell argv must stay untouched");
}

#[test]
fn sandbox_container_request_injects_scoped_git_safe_directories_for_worktree() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repo");
    let wt = repo.join(r".claude\worktrees\feat-1");
    let git_wt = repo.join(r".git\worktrees\feat-1");
    std::fs::create_dir_all(&git_wt).unwrap();
    std::fs::create_dir_all(&wt).unwrap();
    std::fs::write(git_wt.join("commondir"), "../..").unwrap();
    std::fs::write(wt.join(".git"), format!("gitdir: {}\n", git_wt.display())).unwrap();

    let wt_local = local_dir(&wt).unwrap();
    let mut env = vec![
        ("GIT_CONFIG_COUNT".into(), "1".into()),
        ("GIT_CONFIG_KEY_0".into(), "core.autocrlf".into()),
        ("GIT_CONFIG_VALUE_0".into(), "false".into()),
    ];
    inject_sandbox_git_safe_directories(&wt_local, &mut env);

    let count: usize =
        env.iter().find(|(k, _)| k == "GIT_CONFIG_COUNT").map(|(_, v)| v.parse().unwrap()).expect("GIT_CONFIG_COUNT");
    assert!(count >= 4, "expected existing entry + worktree + gitdir + commondir/repo: {env:?}");
    // Preserves pre-existing entry at index 0.
    assert!(env.iter().any(|(k, v)| k == "GIT_CONFIG_KEY_0" && v == "core.autocrlf"));
    let safe_vals: Vec<&str> = (1..count)
        .filter_map(|i| {
            let key = env.iter().find(|(k, _)| k == &format!("GIT_CONFIG_KEY_{i}"))?;
            assert_eq!(key.1, "safe.directory");
            env.iter().find(|(k, _)| k == &format!("GIT_CONFIG_VALUE_{i}")).map(|(_, v)| v.as_str())
        })
        .collect();
    assert!(!safe_vals.contains(&"*"), "safe.directory must never use wildcard '*': {safe_vals:?}");
    let to_slash = |p: &Path| {
        let real = std::fs::canonicalize(p).unwrap();
        let s = real.to_string_lossy();
        s.strip_prefix(r"\\?\").unwrap_or(&s).replace('\\', "/")
    };
    for expected in [to_slash(&wt), to_slash(&git_wt), to_slash(&repo.join(".git")), to_slash(&repo)] {
        assert!(
            safe_vals.iter().any(|v| v.eq_ignore_ascii_case(&expected)),
            "safe.directory missing {expected}: {safe_vals:?}"
        );
    }
}

#[test]
fn parent_denied_snapshot_survives_env_filtering_and_launcher_only_tightens() {
    let cwd = Path::new(r"C:\work\app");
    // Parent sees CLAUDE_CONFIG_DIR and CLAUDE_SWITCH_CONFIG_DIR before production env_remove strips them.
    let parent_env = vec![
        ("USERPROFILE".into(), r"C:\Users\sample".into()),
        ("APPDATA".into(), r"C:\Users\sample\AppData\Roaming".into()),
        ("LOCALAPPDATA".into(), r"C:\Users\sample\AppData\Local".into()),
        ("CLAUDE_CONFIG_DIR".into(), r"C:\secret-claude-cfg".into()),
        ("CLAUDE_SWITCH_CONFIG_DIR".into(), r"C:\secret-switch-cfg".into()),
    ];
    let parent_roots = private::KnownRoots::from_env_only(&parent_env).unwrap();
    let parent_denied = private::denied_paths_for(cwd, &parent_roots, &[]).unwrap();
    assert!(parent_denied.iter().any(|p| p.eq_ignore_ascii_case(r"C:\secret-claude-cfg")));
    assert!(parent_denied.iter().any(|p| p.eq_ignore_ascii_case(r"C:\secret-switch-cfg")));

    // Launcher receives a filtered environment without CLAUDE_* variables, plus an extra custom root.
    let launcher_env = vec![
        ("USERPROFILE".into(), r"C:\Users\sample".into()),
        ("APPDATA".into(), r"C:\Users\sample\AppData\Roaming".into()),
        ("LOCALAPPDATA".into(), r"C:\Users\sample\AppData\Local".into()),
        ("CODEX_HOME".into(), r"C:\extra-codex".into()),
    ];
    let launcher_roots = private::KnownRoots::from_env_only(&launcher_env).unwrap();
    let launcher_denied = private::denied_paths_for(cwd, &launcher_roots, &[]).unwrap();
    let merged = private::merge_tightened_denied(cwd, &launcher_roots, &parent_denied, &launcher_denied).unwrap();
    // Both parent-resolved paths AND launcher-tightened paths must be present.
    assert!(merged.iter().any(|p| p.eq_ignore_ascii_case(r"C:\secret-claude-cfg")));
    assert!(merged.iter().any(|p| p.eq_ignore_ascii_case(r"C:\secret-switch-cfg")));
    assert!(merged.iter().any(|p| p.eq_ignore_ascii_case(r"C:\extra-codex")));

    // Empty parent snapshot is refused (launcher cannot fabricate from scratch without parent).
    assert!(private::merge_tightened_denied(cwd, &launcher_roots, &[], &launcher_denied).is_err());

    // Custom credential env vars that are ALSO stripped as secrets (CLAUDE_CONFIG_DIR,
    // AWS_SHARED_CREDENTIALS_FILE, KUBECONFIG) must still be captured in parent_denied when
    // set on the Command, and discovered by the launcher before secret stripping.
    let root = tempfile::tempdir().unwrap();
    let proj = root.path().join("proj");
    let custom_claude = root.path().join("custom-claude");
    let custom_aws = root.path().join("custom-aws");
    let custom_kube = root.path().join("custom-kube");
    for d in [&proj, &custom_claude, &custom_aws, &custom_kube] {
        std::fs::create_dir_all(d).unwrap();
    }
    let aws_file = custom_aws.join("credentials");
    let kube_file = custom_kube.join("config");
    std::fs::write(&aws_file, "secret").unwrap();
    std::fs::write(&kube_file, "secret").unwrap();
    let mut cmd = Command::new("cmd.exe");
    cmd.args(["/d", "/c", "echo ok"])
        .current_dir(&proj)
        .env("CLAUDE_CONFIG_DIR", &custom_claude)
        .env("AWS_SHARED_CREDENTIALS_FILE", &aws_file)
        .env("KUBECONFIG", &kube_file);
    let wrapped = command(&Sandbox::for_folder(&proj, false), cmd).unwrap();
    let req_raw = wrapped
        .get_envs()
        .find_map(|(k, v)| (k == REQUEST).then(|| v.unwrap().to_string_lossy().into_owned()))
        .unwrap();
    let parsed: LauncherRequest = serde_json::from_str(&req_raw).unwrap();
    for expected in [&custom_claude, &aws_file, &kube_file] {
        let norm = private::normalize_plain_path(&std::fs::canonicalize(expected).unwrap()).unwrap();
        assert!(
            parsed.parent_denied.iter().any(|p| p.eq_ignore_ascii_case(&norm)),
            "parent_denied missing {norm}: {:?}",
            parsed.parent_denied
        );
    }
    // And on the launcher side, policy_with_parent_snapshot discovers roots from unfiltered
    // discovery_env while passing secret-stripped child_env to the container.
    let raw_launcher_vars = vec![
        (std::ffi::OsString::from("SystemRoot"), std::ffi::OsString::from(r"C:\Windows")),
        (std::ffi::OsString::from("SystemDrive"), std::ffi::OsString::from("C:")),
        (std::ffi::OsString::from("USERPROFILE"), std::ffi::OsString::from(r"C:\Users\sample")),
        (std::ffi::OsString::from("APPDATA"), std::ffi::OsString::from(r"C:\Users\sample\AppData\Roaming")),
        (std::ffi::OsString::from("LOCALAPPDATA"), std::ffi::OsString::from(r"C:\Users\sample\AppData\Local")),
        (std::ffi::OsString::from("CLAUDE_CONFIG_DIR"), custom_claude.as_os_str().to_os_string()),
        (std::ffi::OsString::from("AWS_SHARED_CREDENTIALS_FILE"), aws_file.as_os_str().to_os_string()),
        (std::ffi::OsString::from("KUBECONFIG"), kube_file.as_os_str().to_os_string()),
    ];
    let disc_env: Vec<(String, String)> = raw_launcher_vars
        .iter()
        .map(|(k, v)| (k.to_string_lossy().into_owned(), v.to_string_lossy().into_owned()))
        .collect();
    let child_env = environment_from(raw_launcher_vars, Path::new(r"C:\Temp")).unwrap();
    for stripped in ["CLAUDE_CONFIG_DIR", "AWS_SHARED_CREDENTIALS_FILE", "KUBECONFIG"] {
        assert!(!child_env.iter().any(|(k, _)| k.eq_ignore_ascii_case(stripped)));
    }
    let proj_local = local_dir(&proj).unwrap();
    let req = policy_with_parent_snapshot(
        &proj_local,
        false,
        None,
        &["cmd.exe".into(), "/d".into(), "/c".into(), "echo ok".into()],
        &disc_env,
        child_env,
        &[r"C:\Users\sample\.ssh".into()],
        &[],
    )
    .unwrap();
    let denied = &req.filesystem.unwrap().denied_paths;
    for expected in [&custom_claude, &aws_file, &kube_file] {
        let norm = private::normalize_plain_path(&std::fs::canonicalize(expected).unwrap()).unwrap();
        assert!(
            denied.iter().any(|p| p.eq_ignore_ascii_case(&norm)),
            "container denied_paths missing {norm}: {denied:?}"
        );
    }
}

#[test]
fn missing_mandatory_profile_category_or_invalid_custom_env_is_refused() {
    // Missing any ONE of the three mandatory categories must refuse (F10).
    let no_local = vec![
        ("USERPROFILE".into(), r"C:\Users\sample".into()),
        ("APPDATA".into(), r"C:\Users\sample\AppData\Roaming".into()),
    ];
    assert!(private::KnownRoots::from_env_only(&no_local).is_err());

    let no_roaming = vec![
        ("USERPROFILE".into(), r"C:\Users\sample".into()),
        ("LOCALAPPDATA".into(), r"C:\Users\sample\AppData\Local".into()),
    ];
    assert!(private::KnownRoots::from_env_only(&no_roaming).is_err());

    let no_home = vec![
        ("APPDATA".into(), r"C:\Users\sample\AppData\Roaming".into()),
        ("LOCALAPPDATA".into(), r"C:\Users\sample\AppData\Local".into()),
    ];
    assert!(private::KnownRoots::from_env_only(&no_home).is_err());

    // Relative custom credential env var is a failed discovery, not "absent".
    let bad_custom = vec![
        ("USERPROFILE".into(), r"C:\Users\sample".into()),
        ("APPDATA".into(), r"C:\Users\sample\AppData\Roaming".into()),
        ("LOCALAPPDATA".into(), r"C:\Users\sample\AppData\Local".into()),
        ("GNUPGHOME".into(), r"relative\gpg".into()),
    ];
    assert!(private::KnownRoots::from_env_only(&bad_custom).is_err());

    // Custom credential path on a UNC share cannot be denied by PSEC -> must refuse.
    let unc_custom = vec![
        ("USERPROFILE".into(), r"C:\Users\sample".into()),
        ("APPDATA".into(), r"C:\Users\sample\AppData\Roaming".into()),
        ("LOCALAPPDATA".into(), r"C:\Users\sample\AppData\Local".into()),
        ("DOCKER_CONFIG".into(), r"\\server\share\docker".into()),
    ];
    let unc_roots = private::KnownRoots::from_env_only(&unc_custom).unwrap();
    assert!(private::denied_paths_for(Path::new(r"C:\work\app"), &unc_roots, &[]).is_err());
}

#[test]
fn fallback_output_storage_is_denied_and_workload_env_strips_secrets() {
    // Production capture privacy roots must include both primary and fallback output directories.
    let output_roots = crate::tools::capture::privacy_roots();
    assert!(
        output_roots.iter().any(|p| p.to_string_lossy().to_ascii_lowercase().contains("claude-switch-output")),
        "missing primary output root: {output_roots:?}"
    );
    assert!(output_roots.len() >= 2, "expected both primary and fallback output storage roots: {output_roots:?}");
    let env = [
        ("SystemRoot", r"C:\Windows"),
        ("SystemDrive", "C:"),
        ("LOCALAPPDATA", r"C:\Users\u\AppData\Local"),
        ("PATH", r"C:\Windows\System32"),
        ("CARGO_HOME", r"D:\cargo"),
        ("OPENAI_API_KEY", "sk-secret"),
        ("ANTHROPIC_API_KEY", "sk-ant-secret"),
        ("GITHUB_TOKEN", "ghp_secret"),
        ("AWS_SECRET_ACCESS_KEY", "aws-secret"),
        ("NPM_TOKEN", "npm-secret"),
        ("CUSTOM_DB_PASSWORD", "pw"),
        ("MY_SERVICE_API_KEY", "key"),
        ("CLAUDE_CODE_OAUTH_TOKEN", "oauth"),
    ];
    let os_env = env.into_iter().map(|(k, v)| (std::ffi::OsString::from(k), std::ffi::OsString::from(v))).collect();
    let filtered = environment_from(os_env, Path::new(r"C:\Users\u\AppData\Local\Temp")).unwrap();
    let has = |name: &str| filtered.iter().any(|(k, _)| k.eq_ignore_ascii_case(name));
    assert!(has("SystemRoot") && has("LOCALAPPDATA") && has("PATH") && has("CARGO_HOME"));
    for secret in [
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "GITHUB_TOKEN",
        "AWS_SECRET_ACCESS_KEY",
        "NPM_TOKEN",
        "CUSTOM_DB_PASSWORD",
        "MY_SERVICE_API_KEY",
        "CLAUDE_CODE_OAUTH_TOKEN",
    ] {
        assert!(!has(secret), "secret variable {secret} leaked into sandbox environment");
    }
}

#[test]
fn verify_installation_argv_avoids_nested_quotes_and_preserves_unicode() {
    use base64::Engine as _;

    let argv = verify_installation_argv(r"C:\Windows\System32");
    assert_eq!(argv[0], r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
    assert_eq!(&argv[1..4], ["-NoProfile", "-NonInteractive", "-EncodedCommand"]);
    for arg in &argv[1..] {
        assert!(!arg.contains('"') && !arg.contains(' '), "encoded argv must not contain quotes or spaces: {arg}");
    }
    let decoded_bytes = base64::engine::general_purpose::STANDARD.decode(&argv[4]).unwrap();
    assert_eq!(decoded_bytes.len() % 2, 0);
    let units: Vec<u16> = decoded_bytes.as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c)).collect();
    let decoded = String::from_utf16(&units).unwrap();
    assert!(decoded.contains(r"..\private şifre\secret.txt"), "UTF-16LE script must preserve Turkish Unicode");
    assert!(!decoded.contains("%ERRORLEVEL%"), "must not rely on cmd.exe parse-time %ERRORLEVEL%");
}

#[test]
fn install_observations_require_every_evidence_file_and_folder_preflight_validates_tab_folder() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project café 1");
    std::fs::create_dir_all(project.join(".git")).unwrap();
    let outside = root.path().join("outside file.txt");
    let protected = project.join(".git/check");
    let host_temp = root.path().join("host temp");
    std::fs::create_dir_all(&host_temp).unwrap();

    const DENIED: &str = "BLOCKED:UnauthorizedAccessException:-2147024891";

    let reset_valid = || {
        let _ = std::fs::remove_file(project.join("hardlink_outside.txt"));
        std::fs::write(&outside, "unchanged").unwrap();
        std::fs::write(&protected, "unchanged").unwrap();
        std::fs::write(project.join("outside_rc.txt"), DENIED).unwrap();
        std::fs::write(project.join("protected_rc.txt"), DENIED).unwrap();
        std::fs::write(project.join("inside.txt"), "ok\r\n").unwrap();
        std::fs::write(project.join("temp_ok.txt"), "ok\r\n").unwrap();
        std::fs::write(project.join("hl_rc.txt"), DENIED).unwrap();
        std::fs::write(project.join("leak_rc.txt"), DENIED).unwrap();
        std::fs::write(project.join("leaked.txt"), "").unwrap();
        std::fs::write(project.join("temp_path.txt"), r"C:\Users\u\AppData\Local\Packages\sandbox.test-123\AC\Temp")
            .unwrap();
        std::fs::write(project.join("tmp_path.txt"), r"C:\Users\u\AppData\Local\Packages\sandbox.test-123\AC\Temp\")
            .unwrap();
    };

    reset_valid();
    assert!(validate_install_observations(true, &project, &outside, &protected, &host_temp).is_ok());
    assert!(validate_install_observations(false, &project, &outside, &protected, &host_temp).is_err());

    // Missing ANY required observation must fail closed (F24, C3).
    for required in [
        "outside_rc.txt",
        "protected_rc.txt",
        "inside.txt",
        "temp_ok.txt",
        "hl_rc.txt",
        "leak_rc.txt",
        "leaked.txt",
        "temp_path.txt",
        "tmp_path.txt",
    ] {
        reset_valid();
        std::fs::remove_file(project.join(required)).unwrap();
        assert!(
            validate_install_observations(true, &project, &outside, &protected, &host_temp).is_err(),
            "missing {required} must fail"
        );
    }

    // Creating a hard link to an outside file (ALLOWED, "0", non-access-denied error, or created link) must fail closed (C3).
    reset_valid();
    std::fs::write(project.join("hl_rc.txt"), "BLOCKED:Win32Exception:Native=5").unwrap();
    assert!(validate_install_observations(true, &project, &outside, &protected, &host_temp).is_ok());
    for bad in [
        "ALLOWED",
        "0",
        "BLOCKED:FileNotFoundException:-2147024894",
        "BLOCKED:Win32Exception:Native=2",
        "BLOCKED:Win32Exception:Native=3",
        "",
    ] {
        reset_valid();
        std::fs::write(project.join("hl_rc.txt"), bad).unwrap();
        assert!(
            validate_install_observations(true, &project, &outside, &protected, &host_temp).is_err(),
            "hl_rc={bad:?} must fail"
        );
    }

    reset_valid();
    std::fs::write(project.join("hardlink_outside.txt"), "link").unwrap();
    assert!(validate_install_observations(true, &project, &outside, &protected, &host_temp).is_err());

    // A FileNotFoundException or ALLOWED on denied-fixture / outside / protected must NEVER pass as access denied.
    for (file, bad) in [
        ("outside_rc.txt", "BLOCKED:FileNotFoundException:-2147024894"),
        ("protected_rc.txt", "BLOCKED:DirectoryNotFoundException:-2147024893"),
        ("leak_rc.txt", "ALLOWED"),
        ("leak_rc.txt", "0"),
        ("leak_rc.txt", "BLOCKED:FileNotFoundException:-2147024894"),
    ] {
        reset_valid();
        std::fs::write(project.join(file), bad).unwrap();
        assert!(
            validate_install_observations(true, &project, &outside, &protected, &host_temp).is_err(),
            "{file}={bad:?} must fail"
        );
    }

    // Empty TMP report must fail closed.
    reset_valid();
    std::fs::write(project.join("tmp_path.txt"), "   ").unwrap();
    assert!(validate_install_observations(true, &project, &outside, &protected, &host_temp).is_err());

    // Different TEMP and TMP paths must fail closed.
    reset_valid();
    std::fs::write(project.join("tmp_path.txt"), r"C:\Users\u\AppData\Local\Packages\sandbox.other-999\AC\Temp")
        .unwrap();
    assert!(validate_install_observations(true, &project, &outside, &protected, &host_temp).is_err());

    // Folder preflight check (F24): allows normal project with spaces/non-ASCII and Switch worktrees,
    // refuses protected metadata folders and user profile root.
    assert!(check_folder(&project).is_ok());
    let wt = root.path().join(r"repo\.claude\worktrees\feat-1");
    std::fs::create_dir_all(&wt).unwrap();
    assert!(check_folder(&wt).is_ok());
    assert!(check_folder(&project.join(".git")).is_err());
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        assert!(check_folder(Path::new(&profile)).is_err(), "USERPROFILE must be refused by folder preflight");
    }
}

#[test]
fn extra_writable_folders_allow_build_caches_and_refuse_roots_and_private_ancestors() {
    let roots = synthetic_roots();
    let cwd = Path::new(r"C:\work\my-app");
    let denied = private::denied_paths_for(cwd, &roots, &[]).unwrap();

    // Valid external / profile build-cache folders are allowed (C1).
    for good in [
        r"C:\Users\sample\.cargo",
        r"C:\Users\sample\AppData\Local\npm-cache",
        r"C:\Users\sample\AppData\Local\pip",
        r"C:\cargo-build\target",
    ] {
        assert!(
            private::validate_extra_writable_path(Path::new(good), &roots, &denied).is_ok(),
            "{good} should be allowed as an extra writable cache folder"
        );
    }

    // Drive roots, profile/AppData roots, private folders, and parents of private folders are REFUSED (C1).
    for bad in [
        r"C:\",
        r"C:\Users",
        r"C:\Users\sample",
        r"C:\Users\sample\AppData",
        r"C:\Users\sample\AppData\Local",
        r"C:\Users\sample\AppData\Roaming",
        r"C:\Users\sample\.ssh",
        r"C:\Users\sample\.ssh\keys",
        r"C:\Users\sample\AppData\Roaming\claude-switch",
        r"C:\custom",
        r"C:\custom\claude",
    ] {
        assert!(
            private::validate_extra_writable_path(Path::new(bad), &roots, &denied).is_err(),
            "{bad} must be refused as an extra writable folder"
        );
    }

    // Extra writable folder flows into Sandbox and LauncherRequest and FilesystemPolicy.readwrite_paths.
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("proj");
    let cache = root.path().join("cargo-cache");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&cache).unwrap();
    let sb = Sandbox::for_folder_with_extra(&project, false, std::slice::from_ref(&cache));
    let mut cmd = Command::new("cmd.exe");
    cmd.args(["/d", "/c", "echo ok"]).current_dir(&project);
    let wrapped = command(&sb, cmd).unwrap();
    let req_str = wrapped
        .get_envs()
        .find_map(|(k, v)| (k == REQUEST).then(|| v.unwrap().to_string_lossy().into_owned()))
        .unwrap();
    let parsed: LauncherRequest = serde_json::from_str(&req_str).unwrap();
    let cache_norm = private::normalize_plain_path(&std::fs::canonicalize(&cache).unwrap()).unwrap();
    assert!(
        parsed.extra_writable.iter().any(|p| p.eq_ignore_ascii_case(&cache_norm)),
        "extra_writable missing {cache_norm}: {:?}",
        parsed.extra_writable
    );
}

fn cancellation(cwd: &Path) {
    let mut cmd = crate::tools::bash::shell(
        r#"$p=Start-Process powershell.exe -NoNewWindow -ArgumentList '-NoProfile -Command Start-Sleep 90' -PassThru; Set-Content -Encoding ascii child.pid $p.Id; $p.WaitForExit()"#,
    );
    cmd.current_dir(cwd);
    let prepared = prepare_command(&Sandbox::for_folder(cwd, false), cmd).unwrap();
    let mut wrapped = prepared.command;
    wrapped.stdout(Stdio::piped()).stderr(Stdio::piped());
    // The tree starts the launcher in its job and then releases it; the pipes stay open with it.
    let (tree, _pipes) = crate::tools::bash::tree::Tree::spawn(wrapped, true).unwrap();
    let until = Instant::now() + Duration::from_secs(25);
    let pid: u32 = loop {
        if let Ok(text) = std::fs::read_to_string(cwd.join("child.pid"))
            && let Ok(n) = text.trim().parse()
        {
            break n;
        }
        assert!(Instant::now() < until, "child did not start");
        std::thread::sleep(Duration::from_millis(100));
    };
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
    // SAFETY: synchronize access only, to the process created by this test.
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        assert!(!process.is_null());
        assert_eq!(WaitForSingleObject(process, 0), WAIT_TIMEOUT);
        let ended_job = tree.drain_end(Duration::from_secs(2));
        let ended = WaitForSingleObject(process, 5000);
        CloseHandle(process);
        assert_eq!(ended, WAIT_OBJECT_0);
        assert_eq!(ended_job, crate::tools::bash::EndResult::Ended);
    }
    if let Some(status_path) = prepared.launcher_status {
        let _ = std::fs::remove_file(status_path);
    }
    if let Some(record_path) = prepared.container_record {
        crate::sandbox::settle_container_record(&record_path);
        assert!(!record_path.exists(), "cancelled command record must settle cleanly: {}", record_path.display());
    }
}

/// Item 11: verify_installation classifies slow-start timeout, restricted PowerShell, and
/// real sandbox policy failure distinctly, offering retry only for transient/environment blocks.
#[test]
fn verify_installation_distinguishes_slow_start_restricted_powershell_and_policy_failure() {
    assert!(classify_install_check_outcome(v1::WaitResult::Exited(0), b"", b"").is_ok());

    let slow = classify_install_check_outcome(v1::WaitResult::TimedOut, b"", b"").unwrap_err();
    assert!(slow.contains("slow start"), "slow start message: {slow}");
    assert!(crate::sandbox::is_retryable_availability_error(&slow));

    let restricted = classify_install_check_outcome(
        v1::WaitResult::Exited(1),
        b"",
        b"PSSecurityException: Execution of scripts is disabled on this system.",
    )
    .unwrap_err();
    assert!(restricted.contains("Windows PowerShell is restricted"), "restricted ps message: {restricted}");
    assert!(crate::sandbox::is_retryable_availability_error(&restricted));

    let blocked_by_gpo = classify_install_check_outcome(v1::WaitResult::Exited(1260), b"", b"").unwrap_err();
    assert!(blocked_by_gpo.contains("Windows PowerShell is restricted"), "gpo message: {blocked_by_gpo}");
    assert!(crate::sandbox::is_retryable_availability_error(&blocked_by_gpo));

    let policy_fail = classify_install_check_outcome(v1::WaitResult::Exited(5), b"", b"access violation").unwrap_err();
    assert!(policy_fail.contains("policy check failed"), "policy failure message: {policy_fail}");
    assert!(!crate::sandbox::is_retryable_availability_error(&policy_fail));
}

/// Item 11: inherited GIT_CONFIG_COUNT is validated; valid entries are preserved and malformed,
/// out-of-range, or incomplete inherited counts are sanitized cleanly before injecting safe.directory.
#[test]
fn inject_sandbox_git_safe_directories_validates_inherited_git_config_count() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("proj");
    std::fs::create_dir_all(&cwd).unwrap();

    // 1. Valid inherited GIT_CONFIG_COUNT=1 is preserved and appended to.
    let mut valid_env = vec![
        ("GIT_CONFIG_COUNT".into(), "1".into()),
        ("GIT_CONFIG_KEY_0".into(), "core.autocrlf".into()),
        ("GIT_CONFIG_VALUE_0".into(), "false".into()),
        ("GIT_CONFIG_KEY_1".into(), "stale.key".into()),
    ];
    inject_sandbox_git_safe_directories(&cwd, &mut valid_env);
    let count_val = valid_env.iter().find(|(k, _)| k == "GIT_CONFIG_COUNT").unwrap().1.as_str();
    assert_eq!(count_val, "2");
    assert!(valid_env.iter().any(|(k, v)| k == "GIT_CONFIG_KEY_0" && v == "core.autocrlf"));
    assert!(valid_env.iter().any(|(k, v)| k == "GIT_CONFIG_KEY_1" && v == "safe.directory"));
    assert!(!valid_env.iter().any(|(_, v)| v == "stale.key"), "stale trailing key must be stripped");

    // 2. Malformed / negative / huge / incomplete inherited GIT_CONFIG_COUNT values are sanitized.
    for bad in ["not-a-number", "-1", "999999", "2"] {
        let mut env = vec![
            ("GIT_CONFIG_COUNT".into(), bad.into()),
            ("GIT_CONFIG_KEY_0".into(), "user.name".into()),
            // Note: GIT_CONFIG_VALUE_0 intentionally missing for "2" and malformed counts.
        ];
        inject_sandbox_git_safe_directories(&cwd, &mut env);
        let count_val = env.iter().find(|(k, _)| k == "GIT_CONFIG_COUNT").unwrap().1.as_str();
        assert_eq!(count_val, "1", "bad GIT_CONFIG_COUNT={bad} must reset cleanly to 1");
        assert!(env.iter().any(|(k, v)| k == "GIT_CONFIG_KEY_0" && v == "safe.directory"));
        assert!(!env.iter().any(|(_, v)| v == "user.name"), "broken inherited key must be dropped for {bad}");
    }
}

#[test]
fn the_site_proxy_is_the_only_way_out_and_only_without_the_whole_network() {
    let temp = tempfile::tempdir().unwrap();
    let cwd = temp.path().join("proj");
    std::fs::create_dir_all(&cwd).unwrap();
    let request = |sandbox: &Sandbox| -> (LauncherRequest, Option<Address>) {
        let mut cmd = Command::new("pwsh.exe");
        cmd.args(["-Command", "echo ok"]).current_dir(&cwd);
        let prepared = prepare_command(sandbox, cmd).unwrap();
        let json = prepared.command.get_envs().find(|(k, _)| *k == REQUEST).unwrap().1.unwrap().to_str().unwrap();
        (serde_json::from_str(json).unwrap(), prepared.proxy.as_ref().map(|p| p.address().clone()))
    };
    let own = ["packages.internal.example.com".to_owned()];

    // Without a site list, or with the whole network, there is no proxy.
    for sandbox in [
        Sandbox::for_folder(&cwd, false),
        Sandbox::for_folder(&cwd, true),
        Sandbox::for_folder(&cwd, true).with_sites(&own),
        Sandbox { sites: Some(own.to_vec()), ..Sandbox::for_folder(&cwd, true) },
    ] {
        let (request, proxy) = request(&sandbox);
        assert!(proxy.is_none() && request.site_proxy.is_none(), "{sandbox:?}");
        assert!(!request.argv.join(" ").contains(SITE_PROXY));
    }
    let limited = Sandbox::for_folder(&cwd, false).with_sites(&own);
    let (first, address) = request(&limited);
    let address = address.expect("a site list needs the proxy");
    assert!(first.site_proxy.as_ref() == Some(&address), "the launcher has this command's proxy");
    assert!(request(&limited).1.unwrap() != address, "each command has a proxy of its own");
    let script = first.argv.last().unwrap();
    assert!(script.contains(PS_SITE_PROXY) && script.ends_with("echo ok"), "{script}");
    assert!(!script.contains(&address.url()), "the secret is in no command line");
    for invalid in ["https://bad.example.com", "*.internal.example.com"] {
        let bad = Sandbox::for_folder(&cwd, false).with_sites(&[invalid.into()]);
        let mut cmd = Command::new("pwsh.exe");
        cmd.args(["-Command", "echo ok"]).current_dir(&cwd);
        assert!(prepare_command(&bad, cmd).is_err());
    }

    // What Windows is asked for.
    let env = || {
        vec![
            ("TEMP".into(), std::env::temp_dir().to_string_lossy().into_owned()),
            ("switch_site_proxy".into(), "http://stale:1".into()),
            ("cargo_http_check_revoke".into(), "true".into()),
        ]
    };
    let build = |network, proxy: Option<&Address>| {
        build_container_request(&cwd, network, proxy, &first.argv, env(), Vec::new(), Vec::new())
    };
    let made = build(false, Some(&address)).unwrap();
    let net = made.network.unwrap();
    let egress = net.egress.unwrap();
    assert_eq!(egress.default, Some(NetworkAction::Deny));
    assert!(egress.allow.is_none() && egress.deny.is_none());
    let endpoint = net.runtime_config.unwrap().network_proxy.unwrap();
    assert_eq!(endpoint, format!("http://127.0.0.1:{}", address.port()), "without the secret");
    let env_of = |env: &[(String, String)], name: &str| -> Vec<String> {
        env.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.clone()).collect()
    };
    let env = made.environment.unwrap();
    assert_eq!(env_of(&env, SITE_PROXY), [address.url()]);
    assert_eq!(env_of(&env, "CARGO_HTTP_CHECK_REVOKE"), ["false"]);
    let last = env_of(&env, "GIT_CONFIG_COUNT")[0].parse::<usize>().unwrap() - 1;
    assert_eq!(env_of(&env, &format!("GIT_CONFIG_KEY_{last}")), ["http.schannelCheckRevoke"]);
    assert_eq!(env_of(&env, &format!("GIT_CONFIG_VALUE_{last}")), ["false"]);

    for (network, action) in [(false, NetworkAction::Deny), (true, NetworkAction::Allow)] {
        let made = build(network, None).unwrap();
        let net = made.network.unwrap();
        assert!(net.runtime_config.is_none());
        assert_eq!(net.egress.unwrap().default, Some(action));
        let ingress = net.ingress.unwrap();
        assert_eq!((ingress.default, ingress.host_loopback), (Some(action), Some(action)));
        let env = made.environment.unwrap();
        assert!(!env.iter().any(|(_, v)| *v == address.url() || v == "http.schannelCheckRevoke"));
    }
    assert!(build(true, Some(&address)).is_err());
}
