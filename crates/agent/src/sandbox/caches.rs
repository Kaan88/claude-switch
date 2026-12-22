//! The build caches on this computer that a sandboxed command may be allowed to write to, one at
//! a time, by the user. Only folders of downloads and build output: never a whole `.cargo` or
//! `.gradle`, whose programs and settings are used outside the sandbox.

use std::path::{Component, Path, PathBuf};

use crate::path_policy::{self, EnvView};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cache {
    pub name: &'static str,
    pub path: PathBuf,
}

/// What every offer of a cache says: other projects use it as well.
pub const SHARED: &str = "Other projects use this folder too: a command could change what they build with.";

/// The caches that exist here and may be allowed ([`super::validate_extra_writable_folder`]).
/// Looks at the disk.
pub fn build_caches() -> Vec<Cache> {
    let mut out: Vec<Cache> = Vec::new();
    for cache in candidates(&EnvView::process()) {
        if let Ok(path) = super::validate_extra_writable_folder(&cache.path)
            && !out.iter().any(|c| path_policy::path_contains(&c.path, &path))
        {
            out.push(Cache { name: cache.name, path });
        }
    }
    out
}

/// The one of `caches` that `folder` is in. `folder` may come from a command's output, so what is
/// offered is the cache as found here.
pub fn cache_of<'a>(caches: &'a [Cache], folder: &Path) -> Option<&'a Cache> {
    let folder = path_policy::resolve_path(Path::new(""), folder);
    caches.iter().find(|c| path_policy::path_contains(&path_policy::strip_verbatim(c.path.clone()), &folder))
}

fn candidates(env: &EnvView) -> Vec<Cache> {
    let var = |name: &str| env.get(name).filter(|v| Path::new(v).is_absolute()).map(PathBuf::from);
    let home = var(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let below = |rest: &str| home.as_ref().map(|h| h.join(rest));
    // The system's folder for caches.
    let caches = if cfg!(windows) {
        var("LOCALAPPDATA")
    } else if cfg!(target_os = "macos") {
        below("Library/Caches")
    } else {
        var("XDG_CACHE_HOME").or_else(|| below(".cache"))
    };
    let cached = |rest: &str| caches.as_ref().map(|c| c.join(rest));
    let mut out = Vec::new();
    let mut add = |name, path: Option<PathBuf>| out.extend(path.map(|path| Cache { name, path }));

    let cargo = var("CARGO_HOME").or_else(|| below(".cargo"));
    for name in ["CARGO_BUILD_BUILD_DIR", "CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"] {
        add("Cargo builds", var(name));
    }
    if let Some(cargo) = &cargo {
        let text = ["config.toml", "config"].iter().find_map(|f| std::fs::read_to_string(cargo.join(f)).ok());
        for folder in build_folders(&text.unwrap_or_default()) {
            add("Cargo builds", Some(folder));
        }
        add("Cargo downloads", Some(cargo.join("registry")));
        add("Cargo downloads from Git", Some(cargo.join("git")));
    }
    // Not the whole folder: npx runs programs from `_npx`.
    let npm = var("npm_config_cache").or_else(|| if cfg!(windows) { cached("npm-cache") } else { below(".npm") });
    add("npm downloads", npm.map(|p| p.join("_cacache")));
    let pnpm = if cfg!(windows) {
        cached("pnpm")
    } else if cfg!(target_os = "macos") {
        below("Library/pnpm")
    } else {
        var("XDG_DATA_HOME").or_else(|| below(".local/share")).map(|p| p.join("pnpm"))
    };
    add("pnpm store", pnpm.map(|p| p.join("store")));
    let pip = if cfg!(windows) { "pip/Cache" } else { "pip" };
    add("pip downloads", var("PIP_CACHE_DIR").or_else(|| cached(pip)));
    let uv = if cfg!(windows) {
        cached("uv/cache")
    } else {
        var("XDG_CACHE_HOME").or_else(|| below(".cache")).map(|p| p.join("uv"))
    };
    add("uv downloads", var("UV_CACHE_DIR").or(uv));
    add("Go builds", var("GOCACHE").or_else(|| cached("go-build")));
    let go = var("GOPATH").or_else(|| below("go"));
    add("Go modules", var("GOMODCACHE").or_else(|| go.map(|p| p.join("pkg").join("mod"))));
    let gradle = var("GRADLE_USER_HOME").or_else(|| below(".gradle"));
    add("Gradle downloads", gradle.map(|p| p.join("caches")));
    out
}

/// The build folders outside the projects that Cargo's own config names. One of Cargo's `{…}`
/// parts is another folder for each project: the folder above it is meant then.
fn build_folders(config: &str) -> Vec<PathBuf> {
    let mut section = "";
    let mut out = Vec::new();
    for line in config.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[') {
            section = name.split(']').next().unwrap_or("").trim();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let key = key.trim();
        let key = if section.is_empty() { key.to_owned() } else { format!("{section}.{key}") };
        if !matches!(key.as_str(), "build.target-dir" | "build.build-dir") {
            continue;
        }
        let value = value.trim();
        let Some(quote) = value.chars().next().filter(|c| matches!(c, '"' | '\'')) else { continue };
        let Some(text) = value[1..].split(quote).next() else { continue };
        let text = if quote == '"' { text.replace("\\\\", "\\") } else { text.to_owned() };
        let plain: PathBuf = Path::new(&text)
            .components()
            .take_while(|c| !matches!(c, Component::Normal(p) if p.to_string_lossy().contains('{')))
            .collect();
        if plain.is_absolute() {
            out.push(plain);
        }
    }
    out
}

fn cargo_home(env: &EnvView) -> Option<PathBuf> {
    let home = || env.get(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(|h| Path::new(&h).join(".cargo"));
    let dir = env.get("CARGO_HOME").map(PathBuf::from).or_else(home)?;
    Some(path_policy::resolve_path(Path::new(""), &dir))
}

/// Cargo's `registry` or `git` folder, or one in it.
pub(super) fn is_cargo_download(path: &Path) -> bool {
    let path = path_policy::resolve_path(Path::new(""), path);
    cargo_home(&EnvView::process())
        .is_some_and(|c| ["registry", "git"].iter().any(|d| path_policy::path_contains(&c.join(d), &path)))
}

/// Why a folder that holds programs, settings or keys of Cargo cannot be allowed.
pub(super) fn refuse_cargo_home(path: &Path) -> Result<(), String> {
    let real = path_policy::resolve_path(Path::new(""), path);
    let Some(cargo) = cargo_home(&EnvView::process()) else { return Ok(()) };
    let named = real.file_name().is_some_and(|n| n.eq_ignore_ascii_case(".cargo"));
    if named
        || path_policy::path_contains(&real, &cargo)
        || (path_policy::path_contains(&cargo, &real) && !is_cargo_download(&real))
    {
        return Err(format!(
            "\"{}\" holds Cargo's programs, settings and keys. Choose the registry or git folder in it.",
            path.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargos_config_names_the_build_folder_above_the_part_of_each_project() {
        let root = if cfg!(windows) { "D:/" } else { "/" };
        let config = format!(
            "target-dir = \"{root}no\"\n[build]\njobs = 8\nbuild-dir = \"{root}cargo-build/{{workspace-path-hash}}\"\n\
             target-dir = '{root}out' # here\n[profile.dev]\ntarget-dir = \"{root}no\"\n"
        );
        assert_eq!(build_folders(&config), [PathBuf::from(format!("{root}cargo-build")), format!("{root}out").into()]);
        assert!(build_folders("[build]\ntarget-dir = \"target\"\nbuild-dir = \"{cargo-cache-home}/x\"").is_empty());
    }

    #[test]
    fn caches_are_folders_of_downloads_and_builds_and_never_cargos_or_gradles_own() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().to_string_lossy().into_owned();
        let env = EnvView::from_pairs([("USERPROFILE", &*home), ("HOME", &*home), ("LOCALAPPDATA", &*home)]);
        let found = candidates(&env);
        for name in ["Cargo downloads", "npm downloads", "pnpm store", "pip downloads", "uv downloads", "Go builds"] {
            assert!(found.iter().any(|c| c.name == name), "{name}");
        }
        for never in [".cargo", ".cargo/bin", ".gradle", ".gradle/init.d", ".npm/_npx", "npm-cache/_npx"] {
            let never = dir.path().join(never);
            assert!(!found.iter().any(|c| never.starts_with(&c.path)), "{}", never.display());
        }
    }

    #[test]
    fn a_printed_folder_leads_only_to_the_cache_that_holds_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = path_policy::strip_verbatim(dir.path().canonicalize().unwrap());
        let caches = [Cache { name: "Cargo builds", path: root.join("builds") }];
        assert_eq!(cache_of(&caches, &root.join("builds/0b/x")), Some(&caches[0]));
        assert_eq!(cache_of(&caches, &root), None);
        assert_eq!(cache_of(&caches, &root.join("builds/../other")), None);
    }

    #[test]
    fn cargos_whole_folder_is_refused_and_its_downloads_are_not() {
        let dir = tempfile::tempdir().unwrap();
        let whole = dir.path().join(".cargo");
        std::fs::create_dir(&whole).unwrap();
        assert!(super::super::validate_extra_writable_folder(&whole).unwrap_err().contains("registry or git"));
        let Some(own) = cargo_home(&EnvView::process()) else { return };
        assert!(refuse_cargo_home(&own).is_err() && refuse_cargo_home(&own.join("bin")).is_err());
        assert!(refuse_cargo_home(&own.join("registry")).is_ok() && is_cargo_download(&own.join("git/db")));
    }
}
