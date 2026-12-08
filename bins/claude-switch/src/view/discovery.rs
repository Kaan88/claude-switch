//! The project encoding is lossy. Refuse a candidate whose recorded cwd contradicts the tab.

use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

const HEAD: u64 = 64 * 1024;

fn normalized(cwd: &str) -> String {
    if cfg!(windows) {
        return crate::recent_folders::clean(Path::new(cwd)).to_string_lossy().to_lowercase();
    }
    // Elsewhere case counts and `\` is part of a name, not a separator.
    crate::recent_folders::clean(Path::new(cwd)).to_string_lossy().into_owned()
}

pub fn cwd_matches(path: &Path, cwd: &Path) -> bool {
    let Ok(file) = File::open(path) else { return false };
    check(BufReader::new(file.take(HEAD)), &normalized(&cwd.to_string_lossy()))
}

fn check(reader: impl BufRead, cwd: &str) -> bool {
    for line in reader.split(b'\n').map_while(Result::ok) {
        if let Ok(record) = serde_json::from_slice::<serde_json::Value>(&line)
            && let Some(found) = record["cwd"].as_str()
            && !found.is_empty()
        {
            return normalized(found) == cwd;
        }
    }
    // A Claude file might not have written a complete message yet. The creation time and
    // encoded project directory are still the best available match.
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn a_lossy_folder_collision_does_not_match_a_different_recorded_cwd() {
        let data = b"{\"type\":\"system\"}\n{\"cwd\":\"C:/work/my.folder\"}\n";
        assert!(check(data.as_slice(), &normalized(r"C:\work\my.folder")));
        assert!(!check(data.as_slice(), &normalized(r"C:\work\my-folder")));
        assert!(check(b"{\"type\":\"system\"}\n".as_slice(), &normalized(r"C:\work\my-folder")));
        assert_eq!(normalized(r"\\?\UNC\server\share\work\"), normalized(r"\\server\share\work"));
        assert_ne!(normalized(r"C:\"), normalized("C:"));
    }

    #[cfg(not(windows))]
    #[test]
    fn a_lossy_folder_collision_does_not_match_a_different_recorded_cwd_on_unix() {
        let data = b"{\"type\":\"system\"}\n{\"cwd\":\"/work/my.folder\"}\n";
        assert!(check(data.as_slice(), &normalized("/work/my.folder")));
        assert!(!check(data.as_slice(), &normalized("/work/my-folder")));
        assert!(check(b"{\"type\":\"system\"}\n".as_slice(), &normalized("/work/my-folder")));
        assert_eq!(normalized("/work//my.folder/"), normalized("/work/my.folder"));
        assert_ne!(normalized("/work/My.folder"), normalized("/work/my.folder"), "case counts");
        assert_ne!(normalized(r"/work\my.folder"), normalized("/work/my.folder"), "`\\` is in the name");
    }
}
