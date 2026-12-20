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
}
