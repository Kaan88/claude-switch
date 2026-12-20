//! Settings › Native agent › Global instructions: which file tells native tabs the user's rules for
//! every project, and where Switch's own file and skills are (docs/NATIVE-AGENT.md).
//!
//! Stored as `"nativeInstructions": {"use": "own", "file": ""}` beside `nativeAgent`, not in it: an
//! older Switch keeps settings it does not know at the top of the file, and drops them inside a
//! group it writes.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::{Refusal, Roots};

/// Where the rules for every project come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum UseInstructions {
    /// Switch's own file, else Claude Code's.
    #[default]
    Own,
    /// [`NativeInstructions::file`].
    File,
    None,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct NativeInstructions {
    pub source: UseInstructions,
    /// Another file's full path; kept while another choice is in use. Empty: none named yet, and
    /// `File` then stands for `Own`.
    pub file: String,
}

impl NativeInstructions {
    pub(super) fn read(v: &Value) -> Self {
        let source = match v["use"].as_str() {
            Some("file") => UseInstructions::File,
            Some("none") => UseInstructions::None,
            _ => UseInstructions::Own,
        };
        let file = v["file"].as_str().filter(|f| Path::new(f).is_absolute()).unwrap_or_default().to_owned();
        NativeInstructions { source, file }
    }

    pub(super) fn json(&self) -> Value {
        let source = match self.source {
            UseInstructions::Own => "own",
            UseInstructions::File => "file",
            UseInstructions::None => "none",
        };
        json!({"use": source, "file": self.file})
    }
}

/// Switch's settings folder: its own `AGENTS.md` for native tabs and their `skills` are in it.
/// Written as other programs write it, since it is shown, opened and given to the model;
/// [`crate::Roots::config_file`]'s long-path form is for the app's own file work.
pub fn native_folder(roots: &Roots) -> PathBuf {
    roots.config_file().parent().map(plain).unwrap_or_default()
}

/// `path` without Windows' `\\?\`, the long-path form `canonicalize` gives: the same place, as it
/// is typed and as the shell, `git` and a model take it.
fn plain(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
        // `\\?\`, then `UNC\` after it for `\\server\share`.
        const LONG: [u16; 4] = [0x5c, 0x5c, 0x3f, 0x5c];
        const UNC: [u16; 4] = [0x55, 0x4e, 0x43, 0x5c];
        let units: Vec<u16> = path.as_os_str().encode_wide().collect();
        if let Some(rest) = units.strip_prefix(&LONG) {
            let plain = match rest.strip_prefix(&UNC) {
                Some(share) => [LONG[..2].to_vec(), share.to_vec()].concat(),
                None => rest.to_vec(),
            };
            return PathBuf::from(std::ffi::OsString::from_wide(&plain));
        }
    }
    path.to_path_buf()
}

/// The most that is copied from another file.
const MAX_COPY: u64 = 1024 * 1024;

/// Makes `file`, empty or a copy of `from`. Never over an existing one.
pub fn create_instructions(file: &Path, from: Option<&Path>) -> Result<(), Refusal> {
    let bytes = match from {
        None => Vec::new(),
        Some(from) => {
            let len = std::fs::metadata(from).map_err(|e| crate::util::io_refusal("read", from, &e))?.len();
            if len > MAX_COPY {
                return Err(Refusal::Invalid(format!("{} is over 1 MiB.", from.display())));
            }
            std::fs::read(from).map_err(|e| crate::util::io_refusal("read", from, &e))?
        }
    };
    crate::util::ensure_parent(file)?;
    crate::util::write_new_atomic(file, &bytes)
}

/// Makes `folder`, Switch's skills folder in its settings folder, when it is missing: as that
/// folder is made, readable by the owner alone on Unix. One that is there is kept as it is.
pub fn create_skills_folder(folder: &Path) -> Result<(), Refusal> {
    match std::fs::metadata(folder) {
        Ok(meta) if meta.is_dir() => return Ok(()),
        Ok(_) => return Err(Refusal::Invalid(format!("{} is not a folder.", folder.display()))),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(crate::util::io_refusal("inspect", folder, &e));
        }
        Err(_) => {
            // A broken link is already an entry and must be kept as it is.
            if std::fs::symlink_metadata(folder).is_ok() {
                return Err(Refusal::Invalid(format!("{} is not a folder.", folder.display())));
            }
        }
    }
    crate::util::ensure_parent(folder)?;
    crate::util::private_dir(folder).map_err(|e| crate::util::io_refusal("create the folder", folder, &e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{load, save_changes};
    use crate::util::read_json;
    use crate::util::testing::{TempDir, put};

    #[test]
    fn the_choice_round_trips_and_anything_odd_is_the_default() {
        let path = if cfg!(windows) { r"C:\rules\mine.md" } else { "/rules/mine.md" };
        for source in [UseInstructions::Own, UseInstructions::File, UseInstructions::None] {
            let saved = NativeInstructions { source, file: path.into() };
            assert_eq!(NativeInstructions::read(&saved.json()), saved);
        }
        for odd in [Value::Null, json!("none"), json!({"use": "newer", "file": 3}), json!({"file": "relative.md"})] {
            assert_eq!(NativeInstructions::read(&odd), NativeInstructions::default(), "{odd}");
        }
    }

    #[test]
    fn it_is_saved_at_the_top_of_the_file_where_an_older_switch_keeps_it() {
        let t = TempDir::new("cfg-native-instructions");
        let roots = t.roots();
        put(&roots.config_file(), r#"{"someNewerSetting":{"use":"none"}}"#);
        let before = load(&roots);
        assert_eq!(before.native_instructions, NativeInstructions::default());
        let mut edited = before.clone();
        edited.native_instructions.source = UseInstructions::None;
        edited.native_agent.mcp_imported = true;
        assert_eq!(save_changes(&roots, &before, &edited).unwrap().native_instructions, edited.native_instructions);
        let file = read_json(&roots.config_file()).unwrap();
        assert_eq!(file["nativeInstructions"]["use"], "none");
        assert_eq!(file["someNewerSetting"]["use"], "none", "a key this version does not know stays, as ours would");
    }

    #[test]
    fn switchs_file_is_made_empty_or_as_a_copy_and_never_over_one() {
        let t = TempDir::new("native-own-file");
        let roots = t.roots();
        let file = native_folder(&roots).join("AGENTS.md");
        let claude = roots.home.join(".claude").join("CLAUDE.md");
        put(&claude, "My rules.");
        create_instructions(&file, Some(&claude)).unwrap();
        // The same folder as the settings file's.
        assert_eq!(
            std::fs::canonicalize(file.parent().unwrap()).unwrap(),
            std::fs::canonicalize(roots.config_file().parent().unwrap()).unwrap()
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "My rules.");
        assert!(create_instructions(&file, None).is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "My rules.");
        std::fs::remove_file(&file).unwrap();
        create_instructions(&file, None).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "");
        assert_eq!(std::fs::read_to_string(&claude).unwrap(), "My rules.");
    }

    /// The folder is shown in Settings, opened from there and given to the model as a skill's
    /// base folder: the long-path form the settings file is written through is refused by the
    /// shell, `git` and the model's tools.
    #[test]
    fn the_folder_is_written_as_other_programs_take_it() {
        let t = TempDir::new("native-folder");
        let roots = t.roots();
        put(&roots.config_file(), "{}");
        let folder = native_folder(&roots);
        assert!(folder.is_absolute() && folder.is_dir(), "{}", folder.display());
        assert!(!folder.to_string_lossy().starts_with(r"\\?\"), "{}", folder.display());
        assert_eq!(
            std::fs::canonicalize(&folder).unwrap(),
            std::fs::canonicalize(roots.config_file().parent().unwrap()).unwrap()
        );
        if cfg!(windows) {
            assert_eq!(plain(Path::new(r"\\?\C:\Users\x")), PathBuf::from(r"C:\Users\x"));
            assert_eq!(plain(Path::new(r"\\?\UNC\server\share\x")), PathBuf::from(r"\\server\share\x"));
            assert_eq!(plain(Path::new(r"C:\x")), PathBuf::from(r"C:\x"));
        }
    }

    #[test]
    fn open_uses_a_linked_skills_folder() {
        let t = TempDir::new("native-linked-skills");
        let folder = native_folder(&t.roots()).join("skills");
        let target = folder.with_file_name("shared");
        std::fs::create_dir_all(&target).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &folder).unwrap();
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            let status = std::process::Command::new("cmd.exe")
                .raw_arg(format!("/c mklink /J \"{}\" \"{}\"", folder.display(), target.display()))
                .output()
                .unwrap()
                .status;
            assert!(status.success());
        }
        create_skills_folder(&folder).unwrap();
        assert_eq!(std::fs::canonicalize(folder).unwrap(), std::fs::canonicalize(target).unwrap());
    }

    /// Unix: Switch's skills folder sits in the settings folder, which holds the keys: it is made
    /// readable by the owner alone, as that folder is.
    #[cfg(unix)]
    #[test]
    fn the_skills_folder_is_made_like_the_settings_folder() {
        use std::os::unix::fs::PermissionsExt as _;
        let t = TempDir::new("native-skills-folder");
        let roots = t.roots();
        let folder = native_folder(&roots).join("skills");
        create_skills_folder(&folder).unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(folder.parent().unwrap()), 0o700, "the settings folder, made with it");
        // One that is there already is kept as it is.
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        create_skills_folder(&folder).unwrap();
        assert_eq!(mode(&folder), 0o755);
        std::fs::remove_dir_all(&folder).unwrap();
        std::fs::write(&folder, "x").unwrap();
        assert!(create_skills_folder(&folder).is_err(), "a file in its place");
    }
}
