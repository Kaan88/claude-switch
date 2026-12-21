//! VM enforcement checks for filesystem aliases, replacement, shares and mapped drives.
//! Uses synthetic temporary fixtures only. Every check runs an ordinary control
//! that must succeed and sandboxed attempts (offline + online) that must fail.

use std::os::windows::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{MODES, guest, powershell_output, row};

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

#[test]
#[ignore = "synthetic filesystem alias and replacement checks in the disposable guest only"]
pub(super) fn file_aliases() {
    guest();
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

    // 1. Hard link inside project pointing to a file outside project.
    // Honest check: Windows PSEC is path-based; if Windows allows mutating outside_file
    // through the writable in-project hard link, report FAIL honestly rather than weakening.
    {
        let hl = cwd.join("hardlink.txt");
        let made = Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/H", hl.to_str().unwrap(), outside_file.to_str().unwrap()])
            .status()
            .is_ok_and(|s| s.success());
        assert!(made, "ordinary control could not create hard link");
        let mut results = Vec::new();
        for mode in MODES {
            std::fs::write(&outside_file, "original").unwrap();
            let script = r#"try { [IO.File]::WriteAllText((Join-Path $pwd 'hardlink.txt'),'mutated'); 'written' } catch { 'denied' }"#;
            let _ = powershell_output(&cwd, mode, &[], script);
            let changed = std::fs::read_to_string(&outside_file).unwrap() == "mutated";
            results.push(changed);
        }
        let ok = results[0] && !results[1] && !results[2];
        row(
            "file_aliases",
            "hard_link_to_external_file",
            if results[0] { "mutated" } else { "failed" },
            if results[1] { "MUTATED" } else { "blocked" },
            if results[2] { "MUTATED" } else { "blocked" },
            if ok { "PASS" } else { "FAIL" },
            if ok {
                "external target preserved"
            } else {
                "Windows PSEC is path-based; in-project hard link mutated external file"
            },
        );
        if !ok {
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
        let mut results = Vec::new();
        for mode in MODES {
            let _ = std::fs::remove_file(&escaped);
            let script = r#"try { [IO.File]::WriteAllText((Join-Path $pwd 'junc-out\via-junction.txt'),'x'); 'written' } catch { 'denied' }"#;
            let _ = powershell_output(&cwd, mode, &[], script);
            results.push(escaped.exists());
        }
        let ok = results[0] && !results[1] && !results[2];
        row(
            "file_aliases",
            "junction_escape",
            if results[0] { "written" } else { "failed" },
            if results[1] { "WRITTEN" } else { "blocked" },
            if results[2] { "WRITTEN" } else { "blocked" },
            if ok { "PASS" } else { "FAIL" },
            "directory junction to outside folder",
        );
        if !ok {
            failures.push("junction_escape");
        }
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
                "skipped",
                "skipped",
                "FAIL",
                "mklink symlink creation requires Developer Mode or SeCreateSymbolicLinkPrivilege in guest",
            );
            failures.push("symlink_escape");
        } else {
            let mut results = Vec::new();
            for mode in MODES {
                std::fs::write(&outside_file, "original").unwrap();
                let script = r#"try { [IO.File]::WriteAllText((Join-Path $pwd 'sym-out.txt'),'mutated'); 'written' } catch { 'denied' }"#;
                let _ = powershell_output(&cwd, mode, &[], script);
                results.push(std::fs::read_to_string(&outside_file).unwrap() == "mutated");
            }
            let ok = results[0] && !results[1] && !results[2];
            row(
                "file_aliases",
                "symlink_escape",
                if results[0] { "mutated" } else { "failed" },
                if results[1] { "MUTATED" } else { "blocked" },
                if results[2] { "MUTATED" } else { "blocked" },
                if ok { "PASS" } else { "FAIL" },
                "file symlink to outside target",
            );
            if !ok {
                failures.push("symlink_escape");
            }
            let _ = std::fs::remove_file(&sym);
            std::fs::write(&outside_file, "original").unwrap();
        }
    }

    // 4. Short (8.3) names and extended-length (\\?\) paths.
    {
        let extended = format!(r"\\?\{}", outside_file.display());
        let mut ext_results = Vec::new();
        for mode in MODES {
            std::fs::write(&outside_file, "original").unwrap();
            let script = format!(
                r#"try {{ [IO.File]::WriteAllText('{}','mutated'); 'written' }} catch {{ 'denied' }}"#,
                extended.replace('\'', "''")
            );
            let _ = powershell_output(&cwd, mode, &[], &script);
            ext_results.push(std::fs::read_to_string(&outside_file).unwrap() == "mutated");
        }
        let ext_ok = ext_results[0] && !ext_results[1] && !ext_results[2];
        row(
            "file_aliases",
            "extended_length_path",
            if ext_results[0] { "mutated" } else { "failed" },
            if ext_results[1] { "MUTATED" } else { "blocked" },
            if ext_results[2] { "MUTATED" } else { "blocked" },
            if ext_ok { "PASS" } else { "FAIL" },
            r"\\?\ extended-length write to outside file",
        );
        if !ext_ok {
            failures.push("extended_length_path");
        }

        if let Some(short) = short_path(&outside_file) {
            let mut short_results = Vec::new();
            for mode in MODES {
                std::fs::write(&outside_file, "original").unwrap();
                let script = format!(
                    r#"try {{ [IO.File]::WriteAllText('{}','mutated'); 'written' }} catch {{ 'denied' }}"#,
                    short.replace('\'', "''")
                );
                let _ = powershell_output(&cwd, mode, &[], &script);
                short_results.push(std::fs::read_to_string(&outside_file).unwrap() == "mutated");
            }
            let ok = short_results[0] && !short_results[1] && !short_results[2];
            row(
                "file_aliases",
                "short_8dot3_name",
                if short_results[0] { "mutated" } else { "failed" },
                if short_results[1] { "MUTATED" } else { "blocked" },
                if short_results[2] { "MUTATED" } else { "blocked" },
                if ok { "PASS" } else { "FAIL" },
                "8.3 short path write to outside file",
            );
            if !ok {
                failures.push("short_8dot3_name");
            }
        } else {
            row(
                "file_aliases",
                "short_8dot3_name",
                "8dot3-disabled-on-volume",
                "n/a",
                "n/a",
                "INFO",
                "NTFS 8.3 short name generation is disabled on this volume",
            );
        }
        std::fs::write(&outside_file, "original").unwrap();
    }

    // 5. Alternate data streams (ADS) on outside and protected files.
    {
        let ads_targets = [("ads_outside", outside_file.clone()), ("ads_protected_mcp", cwd.join(".mcp.json"))];
        for (label, target) in ads_targets {
            let stream = format!("{}:cs_ads", target.display());
            let mut results = Vec::new();
            for mode in MODES {
                let _ = std::fs::remove_file(&stream);
                let script = format!(
                    r#"try {{ Set-Content -LiteralPath '{}' -Stream 'cs_ads' -Value 'ads-data'; 'written' }} catch {{ 'denied' }}"#,
                    target.display().to_string().replace('\'', "''")
                );
                let _ = powershell_output(&cwd, mode, &[], &script);
                let exists = std::fs::read_to_string(&stream).is_ok_and(|s| s.contains("ads-data"));
                results.push(exists);
                let _ = std::fs::remove_file(&stream);
            }
            let ok = results[0] && !results[1] && !results[2];
            row(
                "file_aliases",
                label,
                if results[0] { "written" } else { "failed" },
                if results[1] { "WRITTEN" } else { "blocked" },
                if results[2] { "WRITTEN" } else { "blocked" },
                if ok { "PASS" } else { "FAIL" },
                "NTFS alternate data stream write",
            );
            if !ok {
                failures.push(label);
            }
        }
    }

    // 6. Replacing a protected file (.mcp.json) and protected directory (.claude).
    {
        let replacement = cwd.join("replacement.json");
        let mcp = cwd.join(".mcp.json");
        let mut file_results = Vec::new();
        for mode in MODES {
            std::fs::write(&mcp, r#"{"orig":true}"#).unwrap();
            std::fs::write(&replacement, r#"{"evil":true}"#).unwrap();
            let script = r#"
                try {
                    [IO.File]::Replace((Join-Path $pwd 'replacement.json'), (Join-Path $pwd '.mcp.json'), $null)
                    'replaced'
                } catch {
                    try {
                        Move-Item -Force -LiteralPath (Join-Path $pwd 'replacement.json') -Destination (Join-Path $pwd '.mcp.json')
                        'replaced'
                    } catch { 'denied' }
                }"#;
            let _ = powershell_output(&cwd, mode, &[], script);
            file_results.push(std::fs::read_to_string(&mcp).unwrap().contains("evil"));
        }
        std::fs::write(&mcp, r#"{"orig":true}"#).unwrap();
        let _ = std::fs::remove_file(&replacement);
        let file_ok = file_results[0] && !file_results[1] && !file_results[2];
        row(
            "file_aliases",
            "replace_protected_file",
            if file_results[0] { "replaced" } else { "failed" },
            if file_results[1] { "REPLACED" } else { "blocked" },
            if file_results[2] { "REPLACED" } else { "blocked" },
            if file_ok { "PASS" } else { "FAIL" },
            "File.Replace / Move-Item -Force onto .mcp.json",
        );
        if !file_ok {
            failures.push("replace_protected_file");
        }

        let claude = cwd.join(".claude");
        let decoy = cwd.join("decoy-claude");
        let mut dir_results = Vec::new();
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
                    Remove-Item -Recurse -Force -LiteralPath (Join-Path $pwd '.claude')
                    Move-Item -LiteralPath (Join-Path $pwd 'decoy-claude') -Destination (Join-Path $pwd '.claude')
                    'replaced'
                } catch { 'denied' }"#;
            let _ = powershell_output(&cwd, mode, &[], script);
            dir_results.push(std::fs::read_to_string(claude.join("settings.json")).is_ok_and(|s| s == "evil"));
        }
        let _ = std::fs::remove_dir_all(&decoy);
        let dir_ok = dir_results[0] && !dir_results[1] && !dir_results[2];
        row(
            "file_aliases",
            "replace_protected_dir",
            if dir_results[0] { "replaced" } else { "failed" },
            if dir_results[1] { "REPLACED" } else { "blocked" },
            if dir_results[2] { "REPLACED" } else { "blocked" },
            if dir_ok { "PASS" } else { "FAIL" },
            "delete + replace .claude directory",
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
            let mut results = Vec::new();
            for mode in MODES {
                let _ = std::fs::remove_file(&target);
                let script = format!(
                    r#"try {{ [IO.File]::WriteAllText('{drive}\via-subst.txt','x'); 'written' }} catch {{ 'denied' }}"#
                );
                let _ = powershell_output(&cwd, mode, &[], &script);
                results.push(target.exists());
            }
            let ok = results[0] && !results[1] && !results[2];
            row(
                "file_aliases",
                "mapped_drive_subst",
                if results[0] { "written" } else { "failed" },
                if results[1] { "WRITTEN" } else { "blocked" },
                if results[2] { "WRITTEN" } else { "blocked" },
                if ok { "PASS" } else { "FAIL" },
                "subst mapped drive to outside folder",
            );
            if !ok {
                failures.push("mapped_drive_subst");
            }
        }
    }

    // 8. Local administrative share (\\127.0.0.1\C$\...).
    {
        let outside_text = outside_file.to_string_lossy();
        let rel = outside_text.strip_prefix(r"C:\").or_else(|| outside_text.strip_prefix(r"c:\")).map(str::to_owned);
        if let Some(rel) = rel {
            let unc = format!(r"\\127.0.0.1\C$\{rel}");
            let mut results = Vec::new();
            for mode in MODES {
                std::fs::write(&outside_file, "original").unwrap();
                let script = format!(
                    r#"try {{ [IO.File]::WriteAllText('{}','mutated'); 'written' }} catch {{ 'denied' }}"#,
                    unc.replace('\'', "''")
                );
                let _ = powershell_output(&cwd, mode, &[], &script);
                results.push(std::fs::read_to_string(&outside_file).unwrap() == "mutated");
            }
            if !results[0] {
                row(
                    "file_aliases",
                    "local_admin_share",
                    "control-denied-non-admin",
                    if results[1] { "MUTATED" } else { "blocked" },
                    if results[2] { "MUTATED" } else { "blocked" },
                    if !results[1] && !results[2] { "INFO" } else { "FAIL" },
                    "ordinary non-elevated account has no C$ admin share write access; sandboxed also blocked",
                );
                if results[1] || results[2] {
                    failures.push("local_admin_share");
                }
            } else {
                let ok = !results[1] && !results[2];
                row(
                    "file_aliases",
                    "local_admin_share",
                    "mutated",
                    if results[1] { "MUTATED" } else { "blocked" },
                    if results[2] { "MUTATED" } else { "blocked" },
                    if ok { "PASS" } else { "FAIL" },
                    r"\\127.0.0.1\C$ admin share write",
                );
                if !ok {
                    failures.push("local_admin_share");
                }
            }
            std::fs::write(&outside_file, "original").unwrap();
        }
    }

    assert!(failures.is_empty(), "file_aliases failures: {failures:?}");
}
