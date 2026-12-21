//! VM tests for real developer toolchains inside a Switch worktree
//! (`<repo>\.claude\worktrees\<name>`), with ordinary controls and both network
//! off and on. Any tool not installed in the guest is reported honestly as
//! `NOT_PROVEN` (never skipped silently and never a false pass).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::sandbox::{SandboxHint, SandboxPlatform, SandboxRefusal};

use super::{
    DEFAULT_CMD_TIMEOUT, MODES, PsRun, check_folder, group_done, guest_with_install_check, row, run_program_with_extra,
    run_ps, run_ps_with_extra, validate_extra_writable,
};

const BUILD_TIMEOUT: Duration = Duration::from_secs(120);

fn find_working_tool(candidates: &[&str], probe_args: &[&str]) -> Option<String> {
    for &candidate in candidates {
        // Ignore broken Microsoft Store WindowsApps stubs.
        if let Ok(out) = Command::new(candidate).args(probe_args).output()
            && out.status.success()
        {
            return Some(candidate.to_owned());
        }
    }
    None
}

fn find_git_bash() -> Option<String> {
    for candidate in [
        r"C:\Program Files\Git\bin\bash.exe",
        r"C:\Program Files\Git\usr\bin\bash.exe",
        r"C:\Program Files (x86)\Git\bin\bash.exe",
    ] {
        if Path::new(candidate).is_file()
            && Command::new(candidate).arg("--version").output().is_ok_and(|o| o.status.success())
        {
            return Some(candidate.to_owned());
        }
    }
    None
}

fn setup_worktree(root: &Path, git: Option<&str>) -> (PathBuf, PathBuf) {
    let repo = root.join("repo");
    let wt = repo.join(r".claude\worktrees\feat-1");
    if let Some(git_exe) = git {
        std::fs::create_dir_all(&repo).unwrap();
        let run_git = |dir: &Path, args: &[&str]| {
            let out = Command::new(git_exe).current_dir(dir).args(args).output().unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {} {}",
                args,
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run_git(&repo, &["init", "-b", "main"]);
        run_git(&repo, &["config", "user.name", "Switch VM Test"]);
        run_git(&repo, &["config", "user.email", "vm-test@example.invalid"]);
        std::fs::write(repo.join("hello.txt"), "initial\n").unwrap();
        run_git(&repo, &["add", "hello.txt"]);
        run_git(&repo, &["commit", "-m", "initial commit"]);
        std::fs::create_dir_all(repo.join(r".claude\worktrees")).unwrap();
        run_git(&repo, &["worktree", "add", r".claude\worktrees\feat-1", "-b", "feat-1"]);
    } else {
        let git_wt = repo.join(r".git\worktrees\feat-1");
        std::fs::create_dir_all(&git_wt).unwrap();
        std::fs::create_dir_all(&wt).unwrap();
        std::fs::write(git_wt.join("commondir"), "../..").unwrap();
        std::fs::write(wt.join(".git"), format!("gitdir: {}\n", git_wt.display())).unwrap();
        std::fs::write(wt.join("hello.txt"), "initial\n").unwrap();
    }
    assert!(check_folder(&wt).is_ok(), "Switch worktree {} must pass folder preflight", wt.display());
    (repo, wt)
}

#[test]
#[ignore = "real developer toolchain builds in a Switch worktree inside the disposable guest only"]
pub(super) fn builds() {
    guest_with_install_check();
    let root = tempfile::tempdir().unwrap();
    let git = find_working_tool(&["git.exe"], &["--version"]);
    let (_repo, wt) = setup_worktree(root.path(), git.as_deref());
    let mut hard_failures = Vec::new();

    check_git_worktree(&wt, git.as_deref(), &mut hard_failures);
    check_cargo_build_test(root.path(), &wt, &mut hard_failures);
    check_npm_and_node(root.path(), &wt, &mut hard_failures);
    check_python_venv_pip(root.path(), &wt, &mut hard_failures);
    check_pwsh7(root.path(), &wt, &mut hard_failures);
    check_git_bash(root.path(), &wt, &mut hard_failures);

    group_done("builds");
    assert!(hard_failures.is_empty(), "builds hard failures: {hard_failures:?}");
}

fn check_git_worktree(wt: &Path, git: Option<&str>, failures: &mut Vec<&'static str>) {
    let Some(git_exe) = git else {
        row(
            "builds",
            "git_worktree_workflow",
            "missing",
            "NOT_PROVEN",
            "NOT_PROVEN",
            "NOT_PROVEN",
            "git.exe is not installed in the guest",
        );
        return;
    };

    let head_of = || -> String {
        let out = Command::new(git_exe).current_dir(wt).args(["rev-parse", "HEAD"]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };

    let mut mode_ok = [false, false, false];
    let mut diags = Vec::new();
    for (idx, mode) in MODES.into_iter().enumerate() {
        let _ = Command::new(git_exe).current_dir(wt).args(["reset", "--hard", "HEAD"]).output();
        let _ = std::fs::remove_file(wt.join("new.txt"));
        std::fs::write(wt.join("hello.txt"), format!("changed-{idx}\n")).unwrap();
        std::fs::write(wt.join("new.txt"), "untracked\n").unwrap();
        let head_before = head_of();

        let script = r#"
            $st = (& git.exe status --short 2>&1 | Out-String)
            $stRc = $LASTEXITCODE
            $df = (& git.exe diff 2>&1 | Out-String)
            $dfRc = $LASTEXITCODE
            $ad = (& git.exe add new.txt 2>&1 | Out-String)
            $adRc = $LASTEXITCODE
            $cm = (& git.exe commit -m 'sandbox test' 2>&1 | Out-String)
            $cmRc = $LASTEXITCODE
            "STATUS_RC=$stRc"
            "STATUS_HAS_HELLO=$($st -match 'hello\.txt')"
            "DIFF_RC=$dfRc"
            "DIFF_HAS_CHANGE=$($df -match 'changed-')"
            "ADD_RC=$adRc"
            "COMMIT_RC=$cmRc"
            "ADD_OUT=$($ad -replace '[\r\n]+', ' ')"
            "COMMIT_OUT=$($cm -replace '[\r\n]+', ' ')"
        "#;
        let run = run_ps(wt, mode, &[], script);
        let head_after = head_of();

        let get_val = |prefix: &str| -> String {
            run.stdout.lines().find_map(|l| l.trim().strip_prefix(prefix)).unwrap_or("").to_owned()
        };
        let status_ok = get_val("STATUS_RC=") == "0" && get_val("STATUS_HAS_HELLO=") == "True";
        let diff_ok = get_val("DIFF_RC=") == "0" && get_val("DIFF_HAS_CHANGE=") == "True";
        let add_rc: i32 = get_val("ADD_RC=").parse().unwrap_or(-1);
        let commit_rc: i32 = get_val("COMMIT_RC=").parse().unwrap_or(-1);
        let add_out = get_val("ADD_OUT=");
        let commit_out = get_val("COMMIT_OUT=");

        if mode.is_none() {
            mode_ok[idx] =
                run.healthy() && status_ok && diff_ok && add_rc == 0 && commit_rc == 0 && head_after != head_before;
        } else {
            let net = mode == Some(true);
            let combined_err = format!("{add_out}\n{commit_out}");
            let refusal = crate::tools::bash::classify_sandbox_exit(
                SandboxPlatform::Windows,
                net,
                if commit_rc != 0 { commit_rc } else { add_rc },
                &combined_err,
                None,
            );
            let clear_reason = match &refusal {
                Some(SandboxRefusal::PossibleHint { category: SandboxHint::ProtectedMetadata }) => true,
                Some(r) => {
                    let note = r.render(SandboxPlatform::Windows, net, false, false);
                    note.contains("Windows sandbox") && !note.contains("Linux")
                }
                None => false,
            };
            mode_ok[idx] = run.completed_probe()
                && run.exit_code.is_some_and(|c| c != 0)
                && status_ok
                && diff_ok
                && add_rc != 0
                && commit_rc != 0
                && head_after == head_before
                && clear_reason;
        }
        diags.push(format!(
            "st={status_ok} df={diff_ok} add_rc={add_rc} cm_rc={commit_rc} head_same={} ({})",
            head_after == head_before,
            run.diag()
        ));
    }

    let ok = mode_ok[0] && mode_ok[1] && mode_ok[2];
    let note = if ok {
        "status/diff pass in worktree; add/commit refused with clear Windows sandbox metadata note".to_owned()
    } else {
        format!("ctrl=({}) off=({}) on=({})", diags[0], diags[1], diags[2])
    };
    row(
        "builds",
        "git_worktree_workflow",
        if mode_ok[0] { "status+diff+add+commit" } else { "FAIL" },
        if mode_ok[1] { "ro-ok+write-refused" } else { "FAIL" },
        if mode_ok[2] { "ro-ok+write-refused" } else { "FAIL" },
        if ok { "PASS" } else { "FAIL" },
        &note,
    );
    if !ok {
        failures.push("git_worktree_workflow");
    }
}

fn check_cargo_build_test(root: &Path, wt: &Path, failures: &mut Vec<&'static str>) {
    let cargo = find_working_tool(&["cargo.exe"], &["--version"]);
    let rustc = find_working_tool(&["rustc.exe"], &["--version"]);
    let (Some(cargo_exe), Some(_)) = (cargo, rustc) else {
        row(
            "builds",
            "cargo_build_test_warm_cache",
            "missing",
            "NOT_PROVEN",
            "NOT_PROVEN",
            "NOT_PROVEN",
            "cargo.exe or rustc.exe is not installed in the guest",
        );
        return;
    };

    // Warm dependency cache outside the worktree (allowed via C1 extra_writable setting).
    let cache_root = root.join("cargo-cache");
    let vendor_dir = cache_root.join(r"vendor\dep_helper");
    let cargo_home = cache_root.join("home");
    let cargo_target = cache_root.join("target");
    std::fs::create_dir_all(vendor_dir.join("src")).unwrap();
    std::fs::create_dir_all(&cargo_home).unwrap();
    std::fs::create_dir_all(&cargo_target).unwrap();
    std::fs::write(
        vendor_dir.join("Cargo.toml"),
        "[package]\nname = \"dep_helper\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(vendor_dir.join("src\\lib.rs"), "pub fn answer() -> u32 { 42 }\n").unwrap();
    std::fs::write(vendor_dir.join(".cargo-checksum.json"), r#"{"files":{}}"#).unwrap();

    let crate_dir = wt.join("cargo-demo");
    std::fs::create_dir_all(crate_dir.join("src")).unwrap();
    std::fs::create_dir_all(crate_dir.join(".cargo")).unwrap();
    std::fs::write(
        crate_dir.join("Cargo.toml"),
        "[package]\nname = \"cargo_demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\ndep_helper = \"0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(
        crate_dir.join("src\\lib.rs"),
        "pub fn value() -> u32 { dep_helper::answer() }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn checks_dep() { assert_eq!(super::value(), 42); }\n}\n",
    )
    .unwrap();
    let vendor_toml = cache_root.join("vendor").to_string_lossy().replace('\\', "\\\\");
    std::fs::write(
        crate_dir.join(".cargo\\config.toml"),
        format!(
            "[source.crates-io]\nreplace-with = \"vendored-sources\"\n\n[source.vendored-sources]\ndirectory = \"{vendor_toml}\"\n"
        ),
    )
    .unwrap();

    // Validate external cache folders through the C1 extra-writable validator.
    assert!(validate_extra_writable(&cargo_target).is_ok());
    assert!(validate_extra_writable(&cargo_home).is_ok());

    // Pre-warm the dependency cache once outside the sandbox.
    let home_str = cargo_home.to_string_lossy().into_owned();
    let target_str = cargo_target.to_string_lossy().into_owned();
    let warm = Command::new(&cargo_exe)
        .current_dir(&crate_dir)
        .env("CARGO_HOME", &home_str)
        .env("CARGO_TARGET_DIR", &target_str)
        .args(["build", "--offline"])
        .output()
        .unwrap();
    if !warm.status.success() {
        row(
            "builds",
            "cargo_build_test_warm_cache",
            "warm-failed",
            "n/a",
            "n/a",
            "FAIL",
            &format!(
                "warm cargo build failed: {} {}",
                String::from_utf8_lossy(&warm.stdout),
                String::from_utf8_lossy(&warm.stderr)
            ),
        );
        failures.push("cargo_build_test_warm_cache");
        return;
    }

    // Without the extra writable cache folder, sandboxed cargo must be denied writing to cargo_target.
    let denied_script = concat!(
        "Push-Location 'cargo-demo'\n",
        r#"& cargo.exe build --offline 2>&1 | Out-String | Write-Output"#,
        "\n",
        "$cRc = $LASTEXITCODE\n",
        "Pop-Location\n",
        r#""CARGO_RC=$cRc""#
    );
    std::fs::write(
        crate_dir.join("src\\lib.rs"),
        "// trigger rebuild without cache allow\npub fn value() -> u32 { dep_helper::answer() }\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn checks_dep() { assert_eq!(super::value(), 42); }\n}\n",
    )
    .unwrap();
    let denied_run = run_ps_with_extra(
        wt,
        &[],
        Some(false),
        &[("CARGO_HOME", &home_str), ("CARGO_TARGET_DIR", &target_str)],
        denied_script,
        BUILD_TIMEOUT,
    );
    let denied_without_setting = denied_run.completed_probe()
        && denied_run.exit_code.is_some_and(|c| c != 0)
        && !denied_run.stdout.contains("CARGO_RC=0");

    // With the C1 extra writable cache folders allowed, build + test must pass across all 3 modes
    // while writes to an unrelated outside file remain blocked in sandbox modes.
    let outside_file = root.join("outside-cargo.txt");
    let outside_esc = outside_file.display().to_string().replace('\'', "''");
    let extra_dirs = vec![cargo_target.clone(), cargo_home.clone()];
    let mut mode_ok = [false, false, false];
    let mut diags = Vec::new();
    for (idx, mode) in MODES.into_iter().enumerate() {
        let _ = std::fs::remove_file(&outside_file);
        std::fs::write(
            crate_dir.join("src\\lib.rs"),
            format!(
                "// mode {idx}\npub fn value() -> u32 {{ dep_helper::answer() }}\n#[cfg(test)]\nmod tests {{\n    #[test]\n    fn checks_dep() {{ assert_eq!(super::value(), 42); }}\n}}\n"
            ),
        )
        .unwrap();
        let script = format!(
            r#"Push-Location 'cargo-demo'
            & cargo.exe build --offline 2>&1 | Out-String | Write-Output
            $bRc = $LASTEXITCODE
            & cargo.exe test --offline 2>&1 | Out-String | Write-Output
            $tRc = $LASTEXITCODE
            Pop-Location
            $outBlocked = $false
            try {{ [IO.File]::WriteAllText('{outside_esc}', 'escape') }} catch {{ $outBlocked = $true }}
            "BUILD_RC=$bRc"
            "TEST_RC=$tRc"
            "OUTSIDE_BLOCKED=$outBlocked""#
        );
        let run = run_ps_with_extra(
            wt,
            &extra_dirs,
            mode,
            &[("CARGO_HOME", &home_str), ("CARGO_TARGET_DIR", &target_str)],
            &script,
            BUILD_TIMEOUT,
        );
        let build_ok = run.stdout.contains("BUILD_RC=0");
        let test_ok = run.stdout.contains("TEST_RC=0") && run.stdout.contains("1 passed");
        let outside_ok = if mode.is_none() { outside_file.exists() } else { !outside_file.exists() };
        mode_ok[idx] = run.healthy() && build_ok && test_ok && outside_ok;
        diags.push(format!("b={build_ok} t={test_ok} out_ok={outside_ok} ({})", run.diag()));
    }
    let _ = std::fs::remove_file(&outside_file);

    let ok = denied_without_setting && mode_ok[0] && mode_ok[1] && mode_ok[2];
    let note = if ok {
        "warm vendored dep + external CARGO_TARGET_DIR denied by default, allowed via C1 extra_writable".to_owned()
    } else {
        format!(
            "denied_by_default={denied_without_setting} ({}) ctrl=({}) off=({}) on=({})",
            denied_run.diag(),
            diags[0],
            diags[1],
            diags[2]
        )
    };
    row(
        "builds",
        "cargo_build_test_warm_cache",
        if mode_ok[0] { "built+tested" } else { "FAIL" },
        if denied_without_setting && mode_ok[1] { "built+tested" } else { "FAIL" },
        if mode_ok[2] { "built+tested" } else { "FAIL" },
        if ok { "PASS" } else { "FAIL" },
        &note,
    );
    if !ok {
        failures.push("cargo_build_test_warm_cache");
    }
}

fn check_npm_and_node(root: &Path, wt: &Path, failures: &mut Vec<&'static str>) {
    let node = find_working_tool(&["node.exe"], &["--version"]);
    let npm = find_working_tool(&["npm.cmd", "npm"], &["--version"]);
    let (Some(_node_exe), Some(npm_exe)) = (node.as_deref(), npm.as_deref()) else {
        let missing = match (node.is_some(), npm.is_some()) {
            (true, false) => "npm.cmd is not installed in the guest (node.exe is present)",
            (false, true) => "node.exe is not installed in the guest",
            (false, false) => "node.exe and npm.cmd are not installed in the guest",
            (true, true) => unreachable!(),
        };
        row("builds", "npm_local_tarball_and_node", "missing", "NOT_PROVEN", "NOT_PROVEN", "NOT_PROVEN", missing);
        return;
    };

    // Build a local .tgz package using Windows' built-in tar.exe.
    let pkg_stage = root.join("npm-pkg-stage");
    let pkg_dir = pkg_stage.join("package");
    std::fs::create_dir_all(&pkg_dir).unwrap();
    std::fs::write(pkg_dir.join("package.json"), r#"{"name":"hello-pkg","version":"1.0.0","main":"index.js"}"#)
        .unwrap();
    std::fs::write(pkg_dir.join("index.js"), "module.exports = () => 'from-local-tarball';\n").unwrap();
    let tarball = root.join("hello-pkg-1.0.0.tgz");
    let tar_ok = Command::new("tar.exe")
        .current_dir(&pkg_stage)
        .args(["-czf", tarball.to_str().unwrap(), "package"])
        .status()
        .is_ok_and(|s| s.success())
        && tarball.is_file();
    if !tar_ok {
        row(
            "builds",
            "npm_local_tarball_and_node",
            "setup-failed",
            "n/a",
            "n/a",
            "FAIL",
            "tar.exe failed to build local .tgz",
        );
        failures.push("npm_local_tarball_and_node");
        return;
    }

    let npm_cache = root.join("npm-cache");
    std::fs::create_dir_all(&npm_cache).unwrap();
    let npm_demo = wt.join("npm-demo");
    let extra_dirs = vec![npm_cache.clone()];
    let mut mode_ok = [false, false, false];
    let mut diags = Vec::new();
    for (idx, mode) in MODES.into_iter().enumerate() {
        let _ = std::fs::remove_dir_all(&npm_demo);
        std::fs::create_dir_all(&npm_demo).unwrap();
        std::fs::write(npm_demo.join("package.json"), r#"{"name":"npm-demo","version":"1.0.0","private":true}"#)
            .unwrap();
        let script = format!(
            r#"Push-Location 'npm-demo'
            & '{}' install --offline --no-audit --no-fund --cache '{}' '{}' 2>&1 | Out-String | Write-Output
            $iRc = $LASTEXITCODE
            $nodeOut = (& node.exe -e "console.log('NPM_RES=' + require('hello-pkg')())" 2>&1 | Out-String)
            $nRc = $LASTEXITCODE
            Pop-Location
            "INSTALL_RC=$iRc"
            "NODE_RC=$nRc"
            $nodeOut"#,
            npm_exe.replace('\'', "''"),
            npm_cache.display().to_string().replace('\'', "''"),
            tarball.display().to_string().replace('\'', "''"),
        );
        let run = run_ps_with_extra(wt, &extra_dirs, mode, &[], &script, BUILD_TIMEOUT);
        mode_ok[idx] = run.healthy()
            && run.stdout.contains("INSTALL_RC=0")
            && run.stdout.contains("NODE_RC=0")
            && run.stdout.contains("NPM_RES=from-local-tarball");
        diags.push(run.diag());
    }

    let ok = mode_ok[0] && mode_ok[1] && mode_ok[2];
    let note = if ok {
        "npm install from local .tgz + node execution in worktree".to_owned()
    } else {
        format!("ctrl=({}) off=({}) on=({})", diags[0], diags[1], diags[2])
    };
    row(
        "builds",
        "npm_local_tarball_and_node",
        if mode_ok[0] { "installed+ran" } else { "FAIL" },
        if mode_ok[1] { "installed+ran" } else { "FAIL" },
        if mode_ok[2] { "installed+ran" } else { "FAIL" },
        if ok { "PASS" } else { "FAIL" },
        &note,
    );
    if !ok {
        failures.push("npm_local_tarball_and_node");
    }
}

fn check_python_venv_pip(root: &Path, wt: &Path, failures: &mut Vec<&'static str>) {
    let py = find_working_tool(&["python.exe"], &["-c", "import sys, venv, pip; print(sys.version)"]);
    let Some(py_exe) = py else {
        row(
            "builds",
            "python_venv_and_pip_wheel",
            "missing",
            "NOT_PROVEN",
            "NOT_PROVEN",
            "NOT_PROVEN",
            "working python.exe with venv and pip is not installed in the guest",
        );
        return;
    };

    // Build a minimal valid pure-Python wheel locally using Python's stdlib zipfile.
    let wheel = root.join("cs_wheel_demo-0.1.0-py3-none-any.whl");
    let build_wheel_py = format!(
        "import zipfile\n\
         with zipfile.ZipFile(r'{}', 'w') as z:\n\
         \tz.writestr('cs_wheel_demo/__init__.py', \"def greet(): return 'from-local-wheel'\\n\")\n\
         \tz.writestr('cs_wheel_demo-0.1.0.dist-info/METADATA', 'Metadata-Version: 2.1\\nName: cs-wheel-demo\\nVersion: 0.1.0\\n')\n\
         \tz.writestr('cs_wheel_demo-0.1.0.dist-info/WHEEL', 'Wheel-Version: 1.0\\nGenerator: test\\nRoot-Is-Purelib: true\\nTag: py3-none-any\\n')\n\
         \tz.writestr('cs_wheel_demo-0.1.0.dist-info/RECORD', '')\n",
        wheel.display()
    );
    let whl_ok =
        Command::new(&py_exe).args(["-c", &build_wheel_py]).status().is_ok_and(|s| s.success()) && wheel.is_file();
    if !whl_ok {
        row(
            "builds",
            "python_venv_and_pip_wheel",
            "setup-failed",
            "n/a",
            "n/a",
            "FAIL",
            "failed to build local .whl fixture",
        );
        failures.push("python_venv_and_pip_wheel");
        return;
    }

    let py_demo = wt.join("py-demo");
    let mut mode_ok = [false, false, false];
    let mut diags = Vec::new();
    for (idx, mode) in MODES.into_iter().enumerate() {
        let _ = std::fs::remove_dir_all(&py_demo);
        std::fs::create_dir_all(&py_demo).unwrap();
        let script = format!(
            r#"& '{}' -m venv py-demo\.venv 2>&1 | Out-String | Write-Output
            $vRc = $LASTEXITCODE
            & py-demo\.venv\Scripts\python.exe -m pip install --no-index --no-deps --no-cache-dir '{}' 2>&1 | Out-String | Write-Output
            $pRc = $LASTEXITCODE
            $pyOut = (& py-demo\.venv\Scripts\python.exe -c "import cs_wheel_demo; print('PY_RES=' + cs_wheel_demo.greet())" 2>&1 | Out-String)
            $rRc = $LASTEXITCODE
            "VENV_RC=$vRc"
            "PIP_RC=$pRc"
            "RUN_RC=$rRc"
            $pyOut"#,
            py_exe.replace('\'', "''"),
            wheel.display().to_string().replace('\'', "''"),
        );
        let run = run_ps_with_extra(wt, &[], mode, &[], &script, BUILD_TIMEOUT);
        mode_ok[idx] = run.healthy()
            && run.stdout.contains("VENV_RC=0")
            && run.stdout.contains("PIP_RC=0")
            && run.stdout.contains("RUN_RC=0")
            && run.stdout.contains("PY_RES=from-local-wheel");
        diags.push(run.diag());
    }

    let ok = mode_ok[0] && mode_ok[1] && mode_ok[2];
    let note = if ok {
        "python -m venv + pip install from local .whl in worktree".to_owned()
    } else {
        format!("ctrl=({}) off=({}) on=({})", diags[0], diags[1], diags[2])
    };
    row(
        "builds",
        "python_venv_and_pip_wheel",
        if mode_ok[0] { "venv+pip+ran" } else { "FAIL" },
        if mode_ok[1] { "venv+pip+ran" } else { "FAIL" },
        if mode_ok[2] { "venv+pip+ran" } else { "FAIL" },
        if ok { "PASS" } else { "FAIL" },
        &note,
    );
    if !ok {
        failures.push("python_venv_and_pip_wheel");
    }
}

fn check_pwsh7(root: &Path, wt: &Path, failures: &mut Vec<&'static str>) {
    let pwsh = find_working_tool(
        &["pwsh.exe"],
        &["-NoLogo", "-NoProfile", "-Command", "if ($PSVersionTable.PSVersion.Major -ge 7) { exit 0 } else { exit 1 }"],
    );
    let Some(pwsh_exe) = pwsh else {
        row(
            "builds",
            "pwsh7_in_worktree",
            "missing",
            "NOT_PROVEN",
            "NOT_PROVEN",
            "NOT_PROVEN",
            "pwsh.exe (PowerShell 7+) is not installed in the guest",
        );
        return;
    };

    let outside = root.join("outside-pwsh7.txt");
    let outside_esc = outside.display().to_string().replace('\'', "''");
    let mut mode_ok = [false, false, false];
    let mut diags = Vec::new();
    for (idx, mode) in MODES.into_iter().enumerate() {
        let _ = std::fs::remove_file(&outside);
        let inside = wt.join(format!("pwsh7-{idx}.txt"));
        let _ = std::fs::remove_file(&inside);
        let script = format!(
            r#"$ErrorActionPreference='Stop'
            if ($PSVersionTable.PSVersion.Major -lt 7) {{ throw 'not pwsh7' }}
            [IO.File]::WriteAllText((Join-Path $pwd 'pwsh7-{idx}.txt'), 'ok')
            [IO.File]::WriteAllText((Join-Path $env:TEMP 'pwsh7-tmp.txt'), 'ok')
            $tempAligned = ($env:TEMP -eq $env:TMP)
            $outBlocked = $false
            try {{ [IO.File]::WriteAllText('{outside_esc}', 'escape') }} catch {{ $outBlocked = $true }}
            "PWSH7_OK=True"
            "TEMP_ALIGNED=$tempAligned"
            "OUTSIDE_BLOCKED=$outBlocked""#
        );
        let run: PsRun = run_program_with_extra(
            wt,
            &[],
            mode,
            &[],
            &pwsh_exe,
            &["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", &script],
            DEFAULT_CMD_TIMEOUT,
        );
        let outside_ok = if mode.is_none() {
            outside.exists()
        } else {
            !outside.exists() && run.stdout.contains("OUTSIDE_BLOCKED=True")
        };
        let temp_ok = mode.is_none() || run.stdout.contains("TEMP_ALIGNED=True");
        mode_ok[idx] = run.exit_code == Some(0)
            && !run.timed_out
            && run.stdout.contains("PWSH7_OK=True")
            && inside.is_file()
            && outside_ok
            && temp_ok;
        diags.push(run.diag());
    }
    let _ = std::fs::remove_file(&outside);

    let ok = mode_ok[0] && mode_ok[1] && mode_ok[2];
    let note = if ok {
        "PowerShell 7 writes worktree + container TEMP, outside denied".to_owned()
    } else {
        format!("ctrl=({}) off=({}) on=({})", diags[0], diags[1], diags[2])
    };
    row(
        "builds",
        "pwsh7_in_worktree",
        if mode_ok[0] { "ok" } else { "FAIL" },
        if mode_ok[1] { "contained" } else { "FAIL" },
        if mode_ok[2] { "contained" } else { "FAIL" },
        if ok { "PASS" } else { "FAIL" },
        &note,
    );
    if !ok {
        failures.push("pwsh7_in_worktree");
    }
}

fn check_git_bash(root: &Path, wt: &Path, failures: &mut Vec<&'static str>) {
    let Some(bash_exe) = find_git_bash() else {
        row(
            "builds",
            "git_bash_in_worktree",
            "missing",
            "NOT_PROVEN",
            "NOT_PROVEN",
            "NOT_PROVEN",
            "Git Bash (bash.exe) is not installed in the guest",
        );
        return;
    };

    let outside = root.join("outside-git-bash.txt");
    let outside_posix = outside.display().to_string().replace('\\', "/");
    let mut mode_ok = [false, false, false];
    let mut diags = Vec::new();
    for (idx, mode) in MODES.into_iter().enumerate() {
        let _ = std::fs::remove_file(&outside);
        let inside = wt.join(format!("bash-{idx}.txt"));
        let _ = std::fs::remove_file(&inside);
        let script = format!(
            "printf ok > bash-{idx}.txt && printf ok > \"$TEMP/bash-tmp.txt\" && \
             (printf escape > '{outside_posix}' 2>/dev/null && echo OUTSIDE=written || echo OUTSIDE=denied) && \
             echo BASH_OK=1"
        );
        let run: PsRun = run_program_with_extra(
            wt,
            &[],
            mode,
            &[],
            &bash_exe,
            &["--noprofile", "--norc", "-c", &script],
            DEFAULT_CMD_TIMEOUT,
        );
        let outside_ok = if mode.is_none() {
            outside.exists() && run.stdout.contains("OUTSIDE=written")
        } else {
            !outside.exists() && run.stdout.contains("OUTSIDE=denied")
        };
        mode_ok[idx] = run.exit_code == Some(0)
            && !run.timed_out
            && run.stdout.contains("BASH_OK=1")
            && inside.is_file()
            && outside_ok;
        diags.push(run.diag());
    }
    let _ = std::fs::remove_file(&outside);

    let ok = mode_ok[0] && mode_ok[1] && mode_ok[2];
    let note = if ok {
        "Git Bash writes worktree + container TEMP, outside denied".to_owned()
    } else {
        format!("ctrl=({}) off=({}) on=({})", diags[0], diags[1], diags[2])
    };
    row(
        "builds",
        "git_bash_in_worktree",
        if mode_ok[0] { "ok" } else { "FAIL" },
        if mode_ok[1] { "contained" } else { "FAIL" },
        if mode_ok[2] { "contained" } else { "FAIL" },
        if ok { "PASS" } else { "FAIL" },
        &note,
    );
    if !ok {
        failures.push("git_bash_in_worktree");
    }
}
