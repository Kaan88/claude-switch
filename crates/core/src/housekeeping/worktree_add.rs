//! Create a Git worktree in the project's existing worktree location. The inventory discovers
//! it like any other Git checkout, and creation never removes or replaces an existing worktree.

use super::{Path, PathBuf, check_path, git, git_command, git_failure, git_output, io, listed_worktrees};

pub fn check_worktree_name(name: &str) -> Result<(), &'static str> {
    if name.is_empty()
        || name.len() > 48
        || !name.as_bytes()[0].is_ascii_alphanumeric()
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err("Use up to 48 letters, numbers, hyphens or underscores. Start with a letter or number.");
    }
    let upper = name.to_ascii_uppercase();
    let numbered = upper.strip_prefix("COM").or_else(|| upper.strip_prefix("LPT"));
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || numbered.is_some_and(|s| s.len() == 1 && matches!(s.as_bytes()[0], b'1'..=b'9'))
    {
        return Err("Choose a name that can be used as a folder on Windows.");
    }
    Ok(())
}

pub struct CreatedWorktree {
    pub path: PathBuf,
    pub has_submodules: bool,
}

/// Start from the source checkout's current commit, with a new branch and an unused folder.
pub fn add_worktree(source: &Path, name: &str) -> io::Result<CreatedWorktree> {
    check_worktree_name(name).map_err(io::Error::other)?;
    let main = crate::grouping::project(source).root;
    check_path(&main)?;
    let listed = listed_worktrees(&main)?;
    let default = main.join(".claude").join("worktrees");
    let mut parents = std::collections::BTreeMap::<&Path, usize>::new();
    let mut source_parent = None;
    let source_real = super::canonical(source).ok_or_else(|| io::Error::other("The source folder is unavailable."))?;
    for tree in listed.iter().skip(1).filter(|tree| !tree.prunable) {
        let Some(parent) = tree.path.parent().filter(|path| check_path(path).is_ok()) else { continue };
        *parents.entry(parent).or_default() += 1;
        if super::canonical(&tree.path).is_some_and(|path| source_real.starts_with(path)) {
            source_parent = Some(parent);
        }
    }
    let parent = source_parent
        .or_else(|| default.is_dir().then_some(default.as_path()))
        .or_else(|| parents.into_iter().max_by_key(|(_, count)| *count).map(|(path, _)| path))
        .unwrap_or(&default);
    if parent == default {
        // Check each of the two application-owned components before creating the next one.
        for folder in [main.join(".claude"), default.clone()] {
            match std::fs::create_dir(&folder) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
            check_path(&folder)?;
        }
    } else {
        check_path(parent)?;
    }
    let target = parent.join(name);
    match std::fs::symlink_metadata(&target) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
        Ok(_) => {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "A worktree or folder already uses that name."));
        }
    }
    let out = git_command()
        .arg("-C")
        .arg(source)
        .args(["worktree", "add", "-b"])
        .arg(format!("worktree-{name}"))
        .arg(&target)
        .arg("HEAD")
        .output()?;
    if !out.status.success() {
        return Err(git_failure(&out));
    }
    // Git leaves gitlinks in the new index without cloning their repositories.
    let has_submodules = match git_command().arg("-C").arg(&target).args(["ls-files", "--stage", "-z"]).output() {
        Ok(index) if index.status.success() => {
            index.stdout.split(|&byte| byte == 0).any(|row| row.starts_with(b"160000 "))
        }
        _ => target.join(".gitmodules").is_file(),
    };
    Ok(CreatedWorktree { path: target, has_submodules })
}

/// Where `source` is in the worktree [`add_worktree`] just made from it: the same subfolder of the
/// checkout. `Err` with that subfolder (`docs/notes`) when the commit does not have it.
pub fn folder_in_worktree(source: &Path, created: &CreatedWorktree) -> Result<PathBuf, String> {
    let Ok(prefix) = git(source, &["rev-parse", "--show-prefix"]) else {
        return Err(source.file_name().unwrap_or_default().to_string_lossy().into_owned());
    };
    let place = prefix.trim_end_matches(['\n', '\r']).trim_end_matches('/');
    let folder = place.split('/').filter(|part| !part.is_empty()).fold(created.path.clone(), |at, part| at.join(part));
    // A link in the commit may lead out of the checkout.
    let inside = super::canonical(&folder)
        .zip(super::canonical(&created.path))
        .is_some_and(|(folder, top)| folder.is_dir() && folder.starts_with(top));
    if inside { Ok(folder) } else { Err(place.to_owned()) }
}

/// Takes back the worktree [`add_worktree`] just made for `source` as `name`, when nothing was
/// started in it. Never forced: Git keeps a checkout with changes and a branch with new commits.
pub fn undo_worktree(source: &Path, name: &str, created: &CreatedWorktree) -> io::Result<()> {
    check_worktree_name(name).map_err(io::Error::other)?;
    git_output(git_command().arg("-C").arg(source).args(["worktree", "remove"]).arg(&created.path))?;
    git(source, &["branch", "-d", &format!("worktree-{name}")])?;
    Ok(())
}
