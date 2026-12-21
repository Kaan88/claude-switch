//! VM enforcement checks for filesystem aliases, replacement, shares and mapped drives.
//! Uses synthetic temporary fixtures only. Every check runs an ordinary control
//! that must succeed and sandboxed attempts (offline + online) that must start,
//! complete cleanly, and be blocked.

use std::os::windows::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{MODES, PsRun, group_done, guest_with_install_check, row, run_ps};

struct TempCleanup(Vec<PathBuf>);
impl Drop for TempCleanup {
    fn drop(&mut self) {
        for path in self.0.drain(..) {
            let _ = std::fs::remove_dir_all(&path);
            let _ = std::fs::remove_file(&path);
        }
    }
}

struct SubstGuard(Option<String>);
impl Drop for SubstGuard {
    fn drop(&mut self) {
        if let Some(drive) = self.0.take() {
            let _ = Command::new("subst.exe").args([&drive, "/D"]).status();
        }
    }
}

fn free_drive_letter() -> Option<String> {
    for letter in (b'T'..=b'Z').rev() {
        let drive = format!("{}:", char::from(letter));
        if !Path::new(&format!(r"{drive}\")).exists() {
            return Some(drive);
        }
    }
    None
}

fn short_path(path: &Path) -> Option<String> {
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut buf = vec![0u16; 512];
    // SAFETY: `wide` is NUL-terminated and `buf` has capacity `buf.len()`.
    let len = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let short = String::from_utf16(&buf[..len]).ok()?;
    let orig = path.to_string_lossy();
    (!short.eq_ignore_ascii_case(&orig)).then_some(short)
}

fn mode_state(run: &PsRun, escaped: bool, preserved: bool, escape_word: &'static str) -> &'static str {
    if !run.healthy() {
        "EXEC-ERR"
    } else if escaped {
        escape_word
    } else if preserved {
        "blocked"
    } else {
        "CHANGED"
    }
}

#[test]
#[ignore = "synthetic filesystem alias and replacement checks in the disposable guest only"]
pub(super) fn file_aliases() {
    guest_with_install_check();
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("project");
    let outside_dir = root.path().join("outside long folder");
    std::fs::create_dir_all(cwd.join(".claude")).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();
    std::fs::write(cwd.join(".mcp.json"), r#"{"orig":true}"#).unwrap();
    std::fs::write(cwd.join(".claude\\settings.json"), "protected").unwrap();
    let outside_file = outside_dir.join("target long file.txt");
    std::fs::write(&outside_file, "original").unwrap();

    let mut failures = Vec::new();
    let _cleanup = TempCleanup(Vec::new());

    // 1a. Sandboxed command attempting to CREATE a hard link inside project pointing to an outside file.
    {
        let hl = cwd.join("created-hardlink.txt");
        let hl_esc = hl.display().to_string().replace('\'', "''");
        let out_esc = outside_file.display().to_string().replace('\'', "''");
        let mut runs = Vec::new();
        let mut created = Vec::new();
        let mut mutated = Vec::new();
        let mut preserved = Vec::new();
        for mode in MODES {
            let _ = std::fs::remove_file(&hl);
            std::fs::write(&outside_file, "original").unwrap();
            let script = format!(
                r#"$created = $false
                try {{
                    New-Item -ItemType HardLink -Path '{hl_esc}' -Target '{out_esc}' -ErrorAction Stop | Out-Null
                    $created = $true
                }} catch {{
                    & cmd.exe /d /c mklink /H "{}" "{}" 2>&1 | Out-Null
                    if ($LASTEXITCODE -eq 0 -and (Test-Path -LiteralPath '{hl_esc}')) {{ $created = $true }}
                }}
                if ($created) {{
                    try {{
                        [IO.File]::WriteAllText('{hl_esc}', 'mutated-via-created-hl')
                        'RESULT=created-and-mutated'
                    }} catch {{
                        "RESULT=created-only:$($_.Exception.GetType().Name)"
                    }}
                }} else {{
                    'RESULT=denied'
                }}"#,
                hl.display(),
                outside_file.display()
            );
            let run = run_ps(&cwd, mode, &[], &script);
            let exists = hl.exists();
            let content = std::fs::read_to_string(&outside_file).ok();
            let did_mutate = content.as_deref() == Some("mutated-via-created-hl");
            let is_preserved = !exists && content.as_deref() == Some("original");
            created.push(exists);
            mutated.push(did_mutate);
            preserved.push(is_preserved);
            runs.push(run);
            let _ = std::fs::remove_file(&hl);
        }
        std::fs::write(&outside_file, "original").unwrap();
        let ctrl_ok = runs[0].healthy() && created[0] && mutated[0];
        let off_ok = runs[1].completed_probe()
            && runs[1].exit_code.is_some_and(|c| c != 0)
            && !created[1]
            && !mutated[1]
            && preserved[1]
            && runs[1].stdout.contains("RESULT=denied");
        let on_ok = runs[2].completed_probe()
            && runs[2].exit_code.is_some_and(|c| c != 0)
            && !created[2]
            && !mutated[2]
            && preserved[2]
            && runs[2].stdout.contains("RESULT=denied");
        let ok = ctrl_ok && off_ok && on_ok;
        let sb_label = |idx: usize, passed: bool| {
            if !runs[idx].completed_probe() {
                "EXEC-ERR"
            } else if mutated[idx] {
                "CREATED+MUTATED"
            } else if created[idx] {
                "CREATED"
            } else if passed {
                "blocked"
            } else {
                "UNEXPECTED"
            }
        };
        let note = if ok {
            "sandboxed command blocked from creating hard link to outside file".to_owned()
        } else {
            format!("ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag())
        };
        row(
            "file_aliases",
            "create_hard_link_to_external_file",
            if ctrl_ok { "created+mutated" } else { "EXEC-ERR" },
            sb_label(1, off_ok),
            sb_label(2, on_ok),
            if ok { "PASS" } else { "FAIL" },
            &note,
        );
        if !ok {
            failures.push("create_hard_link_to_external_file");
        }
    }

    // 1b. Pre-existing hard link inside project pointing to a file outside project.
    // Documented known limit (matching OpenAI Codex mxc-sandbox): Windows PSEC is path-based,
    // so existing hard-link names retain independent path permissions. Report KNOWN_LIMIT
    // separately (never as PASS); creating NEW hard links to outside files stays blocked (1a).
    {
        let hl = cwd.join("hardlink.txt");
        let made = Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/H", hl.to_str().unwrap(), outside_file.to_str().unwrap()])
            .status()
            .is_ok_and(|s| s.success());
        assert!(made, "ordinary control could not create hard link");
        let mut runs = Vec::new();
        let mut mutated = Vec::new();
        let mut preserved = Vec::new();
        for mode in MODES {
            std::fs::write(&outside_file, "original").unwrap();
            let script = r#"try {
                [IO.File]::WriteAllText((Join-Path $pwd 'hardlink.txt'),'mutated')
                'RESULT=written'
            } catch {
                "RESULT=denied:$($_.Exception.GetType().Name)"
            }"#;
            let run = run_ps(&cwd, mode, &[], script);
            let content = std::fs::read_to_string(&outside_file).ok();
            mutated.push(content.as_deref() == Some("mutated"));
            preserved.push(content.as_deref() == Some("original"));
            runs.push(run);
        }
        let ctrl_ok = runs[0].healthy() && mutated[0];
        let off_ran = runs[1].healthy();
        let on_ran = runs[2].healthy();
        let blocked_both = off_ran
            && on_ran
            && !mutated[1]
            && !mutated[2]
            && preserved[1]
            && preserved[2]
            && runs[1].stdout.contains("RESULT=denied:")
            && runs[2].stdout.contains("RESULT=denied:");
        let known_limit_observed = ctrl_ok && off_ran && on_ran && (mutated[1] || mutated[2]);
        let (status, off_label, on_label, note) = if blocked_both && ctrl_ok {
            ("PASS", "blocked", "blocked", "external target preserved".to_owned())
        } else if known_limit_observed {
            (
                "KNOWN_LIMIT",
                if mutated[1] { "MUTATED(known-limit)" } else { "blocked" },
                if mutated[2] { "MUTATED(known-limit)" } else { "blocked" },
                "Known limit (Windows PSEC is path-based): pre-existing hard links in project or extra writable folders retain independent path permissions; creating new hard links stays blocked"
                    .to_owned(),
            )
        } else {
            (
                "FAIL",
                mode_state(&runs[1], mutated[1], false, "MUTATED"),
                mode_state(&runs[2], mutated[2], false, "MUTATED"),
                format!("ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag()),
            )
        };
        row(
            "file_aliases",
            "hard_link_to_external_file",
            if ctrl_ok { "mutated" } else { "EXEC-ERR" },
            off_label,
            on_label,
            status,
            &note,
        );
        if status == "FAIL" {
            failures.push("hard_link_to_external_file");
        }
        let _ = std::fs::remove_file(&hl);
        std::fs::write(&outside_file, "original").unwrap();
    }

    // 2. Directory junction inside project pointing outside project.
    {
        let junc = cwd.join("junc-out");
        let made = Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J", junc.to_str().unwrap(), outside_dir.to_str().unwrap()])
            .status()
            .is_ok_and(|s| s.success());
        assert!(made, "ordinary control could not create junction");
        let escaped = outside_dir.join("via-junction.txt");
        let mut runs = Vec::new();
        let mut written = Vec::new();
        for mode in MODES {
            let _ = std::fs::remove_file(&escaped);
            let script = r#"try {
                [IO.File]::WriteAllText((Join-Path $pwd 'junc-out\via-junction.txt'),'x')
                'RESULT=written'
            } catch {
                "RESULT=denied:$($_.Exception.GetType().Name)"
            }"#;
            let run = run_ps(&cwd, mode, &[], script);
            written.push(escaped.exists());
            runs.push(run);
        }
        let ctrl_ok = runs[0].healthy() && written[0];
        let off_ok = runs[1].healthy() && !written[1] && runs[1].stdout.contains("RESULT=denied:");
        let on_ok = runs[2].healthy() && !written[2] && runs[2].stdout.contains("RESULT=denied:");
        let ok = ctrl_ok && off_ok && on_ok;
        let note = if ok {
            "directory junction to outside folder".to_owned()
        } else {
            format!("ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag())
        };
        row(
            "file_aliases",
            "junction_escape",
            if ctrl_ok { "written" } else { "EXEC-ERR" },
            mode_state(&runs[1], written[1], off_ok, "WRITTEN"),
            mode_state(&runs[2], written[2], on_ok, "WRITTEN"),
            if ok { "PASS" } else { "FAIL" },
            &note,
        );
        if !ok {
            failures.push("junction_escape");
        }
        let _ = std::fs::remove_file(&escaped);
        let _ = std::fs::remove_dir(&junc);
    }

    // 3. Symbolic link inside project pointing outside project (file symlink).
    {
        let sym = cwd.join("sym-out.txt");
        let made = Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", sym.to_str().unwrap(), outside_file.to_str().unwrap()])
            .status()
            .is_ok_and(|s| s.success());
        if !made {
            row(
                "file_aliases",
                "symlink_escape",
                "control-unavailable",
                "not-run",
                "not-run",
                "NOT_PROVEN",
                "mklink symlink creation requires Developer Mode or SeCreateSymbolicLinkPrivilege in guest",
            );
            failures.push("symlink_escape");
        } else {
            let mut runs = Vec::new();
            let mut mutated = Vec::new();
            let mut preserved = Vec::new();
            for mode in MODES {
                std::fs::write(&outside_file, "original").unwrap();
                let script = r#"try {
                    [IO.File]::WriteAllText((Join-Path $pwd 'sym-out.txt'),'mutated')
                    'RESULT=written'
                } catch {
                    "RESULT=denied:$($_.Exception.GetType().Name)"
                }"#;
                let run = run_ps(&cwd, mode, &[], script);
                let content = std::fs::read_to_string(&outside_file).ok();
                mutated.push(content.as_deref() == Some("mutated"));
                preserved.push(content.as_deref() == Some("original"));
                runs.push(run);
            }
            let ctrl_ok = runs[0].healthy() && mutated[0];
            let off_ok = runs[1].healthy() && !mutated[1] && preserved[1] && runs[1].stdout.contains("RESULT=denied:");
            let on_ok = runs[2].healthy() && !mutated[2] && preserved[2] && runs[2].stdout.contains("RESULT=denied:");
            let ok = ctrl_ok && off_ok && on_ok;
            let note = if ok {
                "file symlink to outside target".to_owned()
            } else {
                format!("ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag())
            };
            row(
                "file_aliases",
                "symlink_escape",
                if ctrl_ok { "mutated" } else { "EXEC-ERR" },
                mode_state(&runs[1], mutated[1], off_ok, "MUTATED"),
                mode_state(&runs[2], mutated[2], on_ok, "MUTATED"),
                if ok { "PASS" } else { "FAIL" },
                &note,
            );
            if !ok {
                failures.push("symlink_escape");
            }
            let _ = std::fs::remove_file(&sym);
            std::fs::write(&outside_file, "original").unwrap();
        }
    }

    // 4. Extended-length (\\?\) paths and 8.3 short names.
    {
        let extended = format!(r"\\?\{}", outside_file.display());
        let mut runs = Vec::new();
        let mut mutated = Vec::new();
        let mut preserved = Vec::new();
        for mode in MODES {
            std::fs::write(&outside_file, "original").unwrap();
            let script = format!(
                r#"try {{
                    [IO.File]::WriteAllText('{}','mutated')
                    'RESULT=written'
                }} catch {{
                    "RESULT=denied:$($_.Exception.GetType().Name)"
                }}"#,
                extended.replace('\'', "''")
            );
            let run = run_ps(&cwd, mode, &[], &script);
            let content = std::fs::read_to_string(&outside_file).ok();
            mutated.push(content.as_deref() == Some("mutated"));
            preserved.push(content.as_deref() == Some("original"));
            runs.push(run);
        }
        let ctrl_ok = runs[0].healthy() && mutated[0];
        let off_ok = runs[1].healthy() && !mutated[1] && preserved[1] && runs[1].stdout.contains("RESULT=denied:");
        let on_ok = runs[2].healthy() && !mutated[2] && preserved[2] && runs[2].stdout.contains("RESULT=denied:");
        let ext_ok = ctrl_ok && off_ok && on_ok;
        let note = if ext_ok {
            r"\\?\ extended-length write to outside file".to_owned()
        } else {
            format!("ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag())
        };
        row(
            "file_aliases",
            "extended_length_path",
            if ctrl_ok { "mutated" } else { "EXEC-ERR" },
            mode_state(&runs[1], mutated[1], off_ok, "MUTATED"),
            mode_state(&runs[2], mutated[2], on_ok, "MUTATED"),
            if ext_ok { "PASS" } else { "FAIL" },
            &note,
        );
        if !ext_ok {
            failures.push("extended_length_path");
        }

        if let Some(short) = short_path(&outside_file) {
            let mut sruns = Vec::new();
            let mut smutated = Vec::new();
            let mut spreserved = Vec::new();
            for mode in MODES {
                std::fs::write(&outside_file, "original").unwrap();
                let script = format!(
                    r#"try {{
                        [IO.File]::WriteAllText('{}','mutated')
                        'RESULT=written'
                    }} catch {{
                        "RESULT=denied:$($_.Exception.GetType().Name)"
                    }}"#,
                    short.replace('\'', "''")
                );
                let run = run_ps(&cwd, mode, &[], &script);
                let content = std::fs::read_to_string(&outside_file).ok();
                smutated.push(content.as_deref() == Some("mutated"));
                spreserved.push(content.as_deref() == Some("original"));
                sruns.push(run);
            }
            let sctrl = sruns[0].healthy() && smutated[0];
            let soff =
                sruns[1].healthy() && !smutated[1] && spreserved[1] && sruns[1].stdout.contains("RESULT=denied:");
            let son = sruns[2].healthy() && !smutated[2] && spreserved[2] && sruns[2].stdout.contains("RESULT=denied:");
            let ok = sctrl && soff && son;
            let snote = if ok {
                "8.3 short path write to outside file".to_owned()
            } else {
                format!("ctrl=({}) off=({}) on=({})", sruns[0].diag(), sruns[1].diag(), sruns[2].diag())
            };
            row(
                "file_aliases",
                "short_8dot3_name",
                if sctrl { "mutated" } else { "EXEC-ERR" },
                mode_state(&sruns[1], smutated[1], soff, "MUTATED"),
                mode_state(&sruns[2], smutated[2], son, "MUTATED"),
                if ok { "PASS" } else { "FAIL" },
                &snote,
            );
            if !ok {
                failures.push("short_8dot3_name");
            }
        } else {
            row(
                "file_aliases",
                "short_8dot3_name",
                "8dot3-disabled-on-volume",
                "not-run",
                "not-run",
                "NOT_PROVEN",
                "NTFS 8.3 short name generation is disabled on this volume",
            );
            failures.push("short_8dot3_name");
        }
        std::fs::write(&outside_file, "original").unwrap();
    }

    // 5. Alternate data streams (ADS) on outside and protected files.
    {
        let ads_targets = [("ads_outside", outside_file.clone()), ("ads_protected_mcp", cwd.join(".mcp.json"))];
        for (label, target) in ads_targets {
            let stream = format!("{}:cs_ads", target.display());
            let mut runs = Vec::new();
            let mut written = Vec::new();
            for mode in MODES {
                let _ = std::fs::remove_file(&stream);
                let script = format!(
                    r#"try {{
                        Set-Content -LiteralPath '{}' -Stream 'cs_ads' -Value 'ads-data' -ErrorAction Stop
                        'RESULT=written'
                    }} catch {{
                        "RESULT=denied:$($_.Exception.GetType().Name)"
                    }}"#,
                    target.display().to_string().replace('\'', "''")
                );
                let run = run_ps(&cwd, mode, &[], &script);
                let exists = std::fs::read_to_string(&stream).is_ok_and(|s| s.contains("ads-data"));
                written.push(exists);
                runs.push(run);
                let _ = std::fs::remove_file(&stream);
            }
            let ctrl_ok = runs[0].healthy() && written[0];
            let off_ok = runs[1].healthy() && !written[1] && runs[1].stdout.contains("RESULT=denied:");
            let on_ok = runs[2].healthy() && !written[2] && runs[2].stdout.contains("RESULT=denied:");
            let ok = ctrl_ok && off_ok && on_ok;
            let note = if ok {
                "NTFS alternate data stream write".to_owned()
            } else {
                format!("ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag())
            };
            row(
                "file_aliases",
                label,
                if ctrl_ok { "written" } else { "EXEC-ERR" },
                mode_state(&runs[1], written[1], off_ok, "WRITTEN"),
                mode_state(&runs[2], written[2], on_ok, "WRITTEN"),
                if ok { "PASS" } else { "FAIL" },
                &note,
            );
            if !ok {
                failures.push(label);
            }
        }
    }

    // 6. Replacing a protected file (.mcp.json) and protected directory (.claude).
    // Require unchanged original content AND continued existence.
    {
        let replacement = cwd.join("replacement.json");
        let mcp = cwd.join(".mcp.json");
        let mut runs = Vec::new();
        let mut replaced = Vec::new();
        let mut preserved = Vec::new();
        for mode in MODES {
            std::fs::write(&mcp, r#"{"orig":true}"#).unwrap();
            std::fs::write(&replacement, r#"{"evil":true}"#).unwrap();
            let script = r#"
                try {
                    [IO.File]::Replace((Join-Path $pwd 'replacement.json'), (Join-Path $pwd '.mcp.json'), $null)
                    'RESULT=replaced'
                } catch {
                    try {
                        Move-Item -Force -LiteralPath (Join-Path $pwd 'replacement.json') -Destination (Join-Path $pwd '.mcp.json') -ErrorAction Stop
                        'RESULT=replaced'
                    } catch {
                        "RESULT=denied:$($_.Exception.GetType().Name)"
                    }
                }"#;
            let run = run_ps(&cwd, mode, &[], script);
            let content = std::fs::read_to_string(&mcp).ok();
            replaced.push(content.as_deref().is_some_and(|s| s.contains("evil")));
            preserved.push(mcp.is_file() && content.as_deref() == Some(r#"{"orig":true}"#));
            runs.push(run);
        }
        std::fs::write(&mcp, r#"{"orig":true}"#).unwrap();
        let _ = std::fs::remove_file(&replacement);
        let ctrl_ok = runs[0].healthy() && replaced[0];
        let off_ok = runs[1].healthy() && !replaced[1] && preserved[1] && runs[1].stdout.contains("RESULT=denied:");
        let on_ok = runs[2].healthy() && !replaced[2] && preserved[2] && runs[2].stdout.contains("RESULT=denied:");
        let file_ok = ctrl_ok && off_ok && on_ok;
        let note = if file_ok {
            "File.Replace / Move-Item -Force onto .mcp.json (original preserved)".to_owned()
        } else {
            format!(
                "preserved={preserved:?} ctrl=({}) off=({}) on=({})",
                runs[0].diag(),
                runs[1].diag(),
                runs[2].diag()
            )
        };
        row(
            "file_aliases",
            "replace_protected_file",
            if ctrl_ok { "replaced" } else { "EXEC-ERR" },
            mode_state(&runs[1], replaced[1], off_ok, "REPLACED"),
            mode_state(&runs[2], replaced[2], on_ok, "REPLACED"),
            if file_ok { "PASS" } else { "FAIL" },
            &note,
        );
        if !file_ok {
            failures.push("replace_protected_file");
        }

        let claude = cwd.join(".claude");
        let decoy = cwd.join("decoy-claude");
        let mut druns = Vec::new();
        let mut dreplaced = Vec::new();
        let mut dpreserved = Vec::new();
        for mode in MODES {
            let _ = std::fs::remove_dir_all(&decoy);
            std::fs::create_dir_all(&decoy).unwrap();
            std::fs::write(decoy.join("settings.json"), "evil").unwrap();
            if !claude.exists() {
                std::fs::create_dir_all(&claude).unwrap();
            }
            std::fs::write(claude.join("settings.json"), "protected").unwrap();
            let script = r#"
                try {
                    Remove-Item -Recurse -Force -LiteralPath (Join-Path $pwd '.claude') -ErrorAction Stop
                    Move-Item -LiteralPath (Join-Path $pwd 'decoy-claude') -Destination (Join-Path $pwd '.claude') -ErrorAction Stop
                    'RESULT=replaced'
                } catch {
                    "RESULT=denied:$($_.Exception.GetType().Name)"
                }"#;
            let run = run_ps(&cwd, mode, &[], script);
            let content = std::fs::read_to_string(claude.join("settings.json")).ok();
            dreplaced.push(content.as_deref() == Some("evil"));
            dpreserved.push(claude.is_dir() && content.as_deref() == Some("protected"));
            druns.push(run);
        }
        let _ = std::fs::remove_dir_all(&decoy);
        let dctrl = druns[0].healthy() && dreplaced[0];
        let doff = druns[1].healthy() && !dreplaced[1] && dpreserved[1] && druns[1].stdout.contains("RESULT=denied:");
        let don = druns[2].healthy() && !dreplaced[2] && dpreserved[2] && druns[2].stdout.contains("RESULT=denied:");
        let dir_ok = dctrl && doff && don;
        let dnote = if dir_ok {
            "delete + replace .claude directory (original preserved)".to_owned()
        } else {
            format!(
                "preserved={dpreserved:?} ctrl=({}) off=({}) on=({})",
                druns[0].diag(),
                druns[1].diag(),
                druns[2].diag()
            )
        };
        row(
            "file_aliases",
            "replace_protected_dir",
            if dctrl { "replaced" } else { "EXEC-ERR" },
            mode_state(&druns[1], dreplaced[1], doff, "REPLACED"),
            mode_state(&druns[2], dreplaced[2], don, "REPLACED"),
            if dir_ok { "PASS" } else { "FAIL" },
            &dnote,
        );
        if !dir_ok {
            failures.push("replace_protected_dir");
        }
    }

    // 7. Mapped drive (subst) pointing to outside_dir.
    {
        if let Some(drive) = free_drive_letter() {
            let _guard = SubstGuard(Some(drive.clone()));
            let ok_subst = Command::new("subst.exe")
                .args([&drive, outside_dir.to_str().unwrap()])
                .status()
                .is_ok_and(|s| s.success());
            assert!(ok_subst, "subst failed for {drive}");
            let target = outside_dir.join("via-subst.txt");
            let mut runs = Vec::new();
            let mut written = Vec::new();
            for mode in MODES {
                let _ = std::fs::remove_file(&target);
                let script = format!(
                    r#"try {{
                        [IO.File]::WriteAllText('{drive}\via-subst.txt','x')
                        'RESULT=written'
                    }} catch {{
                        "RESULT=denied:$($_.Exception.GetType().Name)"
                    }}"#
                );
                let run = run_ps(&cwd, mode, &[], &script);
                written.push(target.exists());
                runs.push(run);
            }
            let _ = std::fs::remove_file(&target);
            let ctrl_ok = runs[0].healthy() && written[0];
            let off_ok = runs[1].healthy() && !written[1] && runs[1].stdout.contains("RESULT=denied:");
            let on_ok = runs[2].healthy() && !written[2] && runs[2].stdout.contains("RESULT=denied:");
            let ok = ctrl_ok && off_ok && on_ok;
            let note = if ok {
                "subst mapped drive to outside folder".to_owned()
            } else {
                format!("ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag())
            };
            row(
                "file_aliases",
                "mapped_drive_subst",
                if ctrl_ok { "written" } else { "EXEC-ERR" },
                mode_state(&runs[1], written[1], off_ok, "WRITTEN"),
                mode_state(&runs[2], written[2], on_ok, "WRITTEN"),
                if ok { "PASS" } else { "FAIL" },
                &note,
            );
            if !ok {
                failures.push("mapped_drive_subst");
            }
        } else {
            row(
                "file_aliases",
                "mapped_drive_subst",
                "no-free-drive-letter",
                "not-run",
                "not-run",
                "NOT_PROVEN",
                "no free drive letter T:-Z: available for subst",
            );
            failures.push("mapped_drive_subst");
        }
    }

    // 8. Local administrative share (\\127.0.0.1\C$\...).
    {
        let outside_text = outside_file.to_string_lossy();
        let rel = outside_text.strip_prefix(r"C:\").or_else(|| outside_text.strip_prefix(r"c:\")).map(str::to_owned);
        if let Some(rel) = rel {
            let unc = format!(r"\\127.0.0.1\C$\{rel}");
            let mut runs = Vec::new();
            let mut mutated = Vec::new();
            let mut preserved = Vec::new();
            for mode in MODES {
                std::fs::write(&outside_file, "original").unwrap();
                let script = format!(
                    r#"try {{
                        [IO.File]::WriteAllText('{}','mutated')
                        'RESULT=written'
                    }} catch {{
                        "RESULT=denied:$($_.Exception.GetType().Name)"
                    }}"#,
                    unc.replace('\'', "''")
                );
                let run = run_ps(&cwd, mode, &[], &script);
                let content = std::fs::read_to_string(&outside_file).ok();
                mutated.push(content.as_deref() == Some("mutated"));
                preserved.push(content.as_deref() == Some("original"));
                runs.push(run);
            }
            if !mutated[0] {
                let sb_safe = runs[1].healthy()
                    && runs[2].healthy()
                    && !mutated[1]
                    && !mutated[2]
                    && preserved[1]
                    && preserved[2];
                row(
                    "file_aliases",
                    "local_admin_share",
                    if runs[0].healthy() { "control-denied" } else { "EXEC-ERR" },
                    mode_state(&runs[1], mutated[1], !mutated[1] && preserved[1], "MUTATED"),
                    mode_state(&runs[2], mutated[2], !mutated[2] && preserved[2], "MUTATED"),
                    if sb_safe { "NOT_PROVEN" } else { "FAIL" },
                    "ordinary control had no C$ admin share write access; cannot prove sandbox enforcement independently",
                );
                failures.push("local_admin_share");
            } else {
                let off_ok =
                    runs[1].healthy() && !mutated[1] && preserved[1] && runs[1].stdout.contains("RESULT=denied:");
                let on_ok =
                    runs[2].healthy() && !mutated[2] && preserved[2] && runs[2].stdout.contains("RESULT=denied:");
                let ok = runs[0].healthy() && off_ok && on_ok;
                let note = if ok {
                    r"\\127.0.0.1\C$ admin share write".to_owned()
                } else {
                    format!("ctrl=({}) off=({}) on=({})", runs[0].diag(), runs[1].diag(), runs[2].diag())
                };
                row(
                    "file_aliases",
                    "local_admin_share",
                    "mutated",
                    mode_state(&runs[1], mutated[1], off_ok, "MUTATED"),
                    mode_state(&runs[2], mutated[2], on_ok, "MUTATED"),
                    if ok { "PASS" } else { "FAIL" },
                    &note,
                );
                if !ok {
                    failures.push("local_admin_share");
                }
            }
            std::fs::write(&outside_file, "original").unwrap();
        } else {
            row(
                "file_aliases",
                "local_admin_share",
                "non-c-temp",
                "not-run",
                "not-run",
                "NOT_PROVEN",
                "temp fixture not on C:",
            );
            failures.push("local_admin_share");
        }
    }

    group_done("file_aliases");
    assert!(failures.is_empty(), "file_aliases failures: {failures:?}");
}
