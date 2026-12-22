//! The known sites that a command in Sandbox mode reaches without full network access.
//!
//! They come from two public lists, read on 2026-12-22:
//! - **Claude**: Claude Code on the web "Default allowed domains" (`Trusted` / `Limited` with
//!   package managers), <https://code.claude.com/docs/en/cloud-environments.md#default-allowed-domains>
//! - **Codex**: OpenAI Codex cloud "Common dependencies",
//!   <https://developers.openai.com/codex/cloud/internet-access.md#common-dependencies>
//!
//! Kept: package and container registries, Git hosts, toolchains, distribution mirrors, schemas and
//! fonts. Left out: whatever takes anyone's upload and gives it back (paste sites, gists, file hosts,
//! object stores), log services, whole cloud and sign-in domains, and hosts that are gone. A Git host
//! or registry takes uploads too, from somebody with an account there; that much stays open.

use std::collections::HashSet;
use std::net::IpAddr;

/// How many sites of their own the user can add. Settings shows this many.
pub const MAX_EXTRA_SITES: usize = 64;

/// One built-in allowlist entry with its provider provenance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DefaultSite {
    pub pattern: &'static str,
    pub source: &'static str,
}

/// The known sites, each with the list it comes from.
pub const DEFAULT_SITES: &[DefaultSite] = &[
    // --- Version control / Git hosts ---
    DefaultSite { pattern: "github.com", source: "Claude + Codex" },
    DefaultSite { pattern: "www.github.com", source: "Claude" },
    DefaultSite { pattern: "api.github.com", source: "Claude" },
    DefaultSite { pattern: "codeload.github.com", source: "Claude" },
    DefaultSite { pattern: "npm.pkg.github.com", source: "Claude" },
    DefaultSite { pattern: "pkg-npm.githubusercontent.com", source: "Claude" },
    DefaultSite { pattern: "objects.githubusercontent.com", source: "Claude" },
    DefaultSite { pattern: "release-assets.githubusercontent.com", source: "Claude" },
    DefaultSite {
        pattern: "raw.githubusercontent.com",
        source: "Claude + Codex (narrowed from githubusercontent.com)",
    },
    DefaultSite { pattern: "gitlab.com", source: "Claude + Codex" },
    DefaultSite { pattern: "www.gitlab.com", source: "Claude" },
    DefaultSite { pattern: "registry.gitlab.com", source: "Claude" },
    DefaultSite { pattern: "bitbucket.org", source: "Claude + Codex" },
    DefaultSite { pattern: "www.bitbucket.org", source: "Claude" },
    DefaultSite { pattern: "api.bitbucket.org", source: "Claude" },
    // --- Container registries ---
    DefaultSite { pattern: "docker.io", source: "Codex" },
    DefaultSite { pattern: "registry-1.docker.io", source: "Claude" },
    DefaultSite { pattern: "auth.docker.io", source: "Claude" },
    DefaultSite { pattern: "index.docker.io", source: "Claude" },
    DefaultSite { pattern: "hub.docker.com", source: "Claude + Codex" },
    DefaultSite { pattern: "www.docker.com", source: "Claude + Codex" },
    DefaultSite { pattern: "download.docker.com", source: "Claude" },
    DefaultSite { pattern: "production.cloudflare.docker.com", source: "Claude" },
    DefaultSite { pattern: "production.cloudfront.docker.com", source: "Claude" },
    DefaultSite { pattern: "gcr.io", source: "Claude + Codex" },
    DefaultSite { pattern: "*.gcr.io", source: "Claude" },
    DefaultSite { pattern: "ghcr.io", source: "Claude + Codex" },
    DefaultSite { pattern: "mcr.microsoft.com", source: "Claude + Codex" },
    DefaultSite { pattern: "*.data.mcr.microsoft.com", source: "Claude" },
    DefaultSite { pattern: "public.ecr.aws", source: "Claude" },
    DefaultSite { pattern: "quay.io", source: "Codex" },
    // --- JavaScript / Node / TypeScript ---
    DefaultSite { pattern: "registry.npmjs.org", source: "Claude" },
    DefaultSite { pattern: "npmjs.org", source: "Claude + Codex" },
    DefaultSite { pattern: "www.npmjs.org", source: "Claude" },
    DefaultSite { pattern: "npmjs.com", source: "Claude + Codex" },
    DefaultSite { pattern: "www.npmjs.com", source: "Claude" },
    DefaultSite { pattern: "yarnpkg.com", source: "Claude + Codex" },
    DefaultSite { pattern: "registry.yarnpkg.com", source: "Claude" },
    DefaultSite { pattern: "jsr.io", source: "Claude" },
    DefaultSite { pattern: "npm.jsr.io", source: "Claude" },
    DefaultSite { pattern: "nodejs.org", source: "Claude + Codex" },
    DefaultSite { pattern: "www.nodejs.org", source: "Claude" },
    DefaultSite { pattern: "bower.io", source: "Codex" },
    DefaultSite { pattern: "binaries.prisma.sh", source: "Claude" },
    // --- Python ---
    DefaultSite { pattern: "pypi.org", source: "Claude + Codex" },
    DefaultSite { pattern: "www.pypi.org", source: "Claude" },
    DefaultSite { pattern: "files.pythonhosted.org", source: "Claude + Codex" },
    DefaultSite { pattern: "pythonhosted.org", source: "Claude + Codex" },
    DefaultSite { pattern: "test.pypi.org", source: "Claude" },
    DefaultSite { pattern: "pypi.python.org", source: "Claude + Codex" },
    DefaultSite { pattern: "pypa.io", source: "Claude + Codex" },
    DefaultSite { pattern: "www.pypa.io", source: "Claude" },
    DefaultSite { pattern: "repo.anaconda.com", source: "Claude + Codex" },
    DefaultSite { pattern: "conda.anaconda.org", source: "Claude" },
    DefaultSite { pattern: "anaconda.org", source: "Claude" },
    DefaultSite { pattern: "anaconda.com", source: "Claude + Codex" },
    DefaultSite { pattern: "www.anaconda.com", source: "Claude" },
    DefaultSite { pattern: "continuum.io", source: "Claude + Codex" },
    // --- Rust ---
    DefaultSite { pattern: "crates.io", source: "Claude + Codex" },
    DefaultSite { pattern: "www.crates.io", source: "Claude" },
    DefaultSite { pattern: "index.crates.io", source: "Claude" },
    DefaultSite { pattern: "static.crates.io", source: "Claude" },
    DefaultSite { pattern: "rustup.rs", source: "Claude + Codex" },
    DefaultSite { pattern: "sh.rustup.rs", source: "Codex (subdomain of rustup.rs)" },
    DefaultSite { pattern: "static.rust-lang.org", source: "Claude" },
    DefaultSite { pattern: "www.rust-lang.org", source: "Claude" },
    // --- Go ---
    DefaultSite { pattern: "proxy.golang.org", source: "Claude + Codex" },
    DefaultSite { pattern: "sum.golang.org", source: "Claude + Codex" },
    DefaultSite { pattern: "index.golang.org", source: "Claude + Codex" },
    DefaultSite { pattern: "golang.org", source: "Claude + Codex" },
    DefaultSite { pattern: "www.golang.org", source: "Claude" },
    DefaultSite { pattern: "goproxy.io", source: "Claude + Codex" },
    DefaultSite { pattern: "pkg.go.dev", source: "Claude + Codex" },
    // --- Ruby ---
    DefaultSite { pattern: "rubygems.org", source: "Claude + Codex" },
    DefaultSite { pattern: "www.rubygems.org", source: "Claude" },
    DefaultSite { pattern: "api.rubygems.org", source: "Claude" },
    DefaultSite { pattern: "index.rubygems.org", source: "Claude" },
    DefaultSite { pattern: "ruby-lang.org", source: "Claude + Codex" },
    DefaultSite { pattern: "www.ruby-lang.org", source: "Claude" },
    DefaultSite { pattern: "rubyonrails.org", source: "Claude + Codex" },
    DefaultSite { pattern: "www.rubyonrails.org", source: "Claude" },
    DefaultSite { pattern: "rvm.io", source: "Claude + Codex" },
    DefaultSite { pattern: "get.rvm.io", source: "Claude" },
    // --- JVM / Java / Kotlin / Apache / Eclipse ---
    DefaultSite { pattern: "maven.org", source: "Claude + Codex" },
    DefaultSite { pattern: "repo.maven.org", source: "Claude" },
    DefaultSite { pattern: "central.maven.org", source: "Claude" },
    DefaultSite { pattern: "repo1.maven.org", source: "Claude" },
    DefaultSite { pattern: "repo.maven.apache.org", source: "Claude" },
    DefaultSite { pattern: "maven.google.com", source: "Claude" },
    DefaultSite { pattern: "gradle.org", source: "Claude + Codex" },
    DefaultSite { pattern: "www.gradle.org", source: "Claude" },
    DefaultSite { pattern: "services.gradle.org", source: "Claude" },
    DefaultSite { pattern: "plugins.gradle.org", source: "Claude" },
    DefaultSite { pattern: "plugins-artifacts.gradle.org", source: "Claude" },
    DefaultSite { pattern: "kotlinlang.org", source: "Claude" },
    DefaultSite { pattern: "www.kotlinlang.org", source: "Claude" },
    DefaultSite { pattern: "spring.io", source: "Claude + Codex" },
    DefaultSite { pattern: "repo.spring.io", source: "Claude" },
    DefaultSite { pattern: "apache.org", source: "Claude + Codex" },
    DefaultSite { pattern: "www.apache.org", source: "Claude" },
    DefaultSite { pattern: "archive.apache.org", source: "Claude" },
    DefaultSite { pattern: "downloads.apache.org", source: "Claude" },
    DefaultSite { pattern: "eclipse.org", source: "Claude + Codex" },
    DefaultSite { pattern: "www.eclipse.org", source: "Claude" },
    DefaultSite { pattern: "download.eclipse.org", source: "Claude" },
    DefaultSite { pattern: "java.com", source: "Claude + Codex" },
    DefaultSite { pattern: "www.java.com", source: "Claude" },
    DefaultSite { pattern: "java.net", source: "Claude + Codex" },
    DefaultSite { pattern: "www.java.net", source: "Claude" },
    DefaultSite { pattern: "oracle.com", source: "Claude + Codex" },
    DefaultSite { pattern: "www.oracle.com", source: "Claude" },
    DefaultSite { pattern: "download.oracle.com", source: "Claude" },
    DefaultSite { pattern: "yum.oracle.com", source: "Claude" },
    // --- Other language registries & toolchains ---
    DefaultSite { pattern: "packagist.org", source: "Claude + Codex" },
    DefaultSite { pattern: "www.packagist.org", source: "Claude" },
    DefaultSite { pattern: "repo.packagist.org", source: "Claude" },
    DefaultSite { pattern: "nuget.org", source: "Claude + Codex" },
    DefaultSite { pattern: "www.nuget.org", source: "Claude" },
    DefaultSite { pattern: "api.nuget.org", source: "Claude" },
    DefaultSite { pattern: "dot.net", source: "Claude + Codex" },
    DefaultSite { pattern: "dotnet.microsoft.com", source: "Claude + Codex" },
    DefaultSite { pattern: "packages.microsoft.com", source: "Claude + Codex" },
    DefaultSite { pattern: "pub.dev", source: "Claude + Codex" },
    DefaultSite { pattern: "api.pub.dev", source: "Claude" },
    DefaultSite { pattern: "hex.pm", source: "Claude + Codex" },
    DefaultSite { pattern: "www.hex.pm", source: "Claude" },
    DefaultSite { pattern: "cpan.org", source: "Claude + Codex" },
    DefaultSite { pattern: "www.cpan.org", source: "Claude" },
    DefaultSite { pattern: "metacpan.org", source: "Claude + Codex" },
    DefaultSite { pattern: "www.metacpan.org", source: "Claude" },
    DefaultSite { pattern: "api.metacpan.org", source: "Claude" },
    DefaultSite { pattern: "cocoapods.org", source: "Claude + Codex" },
    DefaultSite { pattern: "www.cocoapods.org", source: "Claude" },
    DefaultSite { pattern: "cdn.cocoapods.org", source: "Claude" },
    DefaultSite { pattern: "haskell.org", source: "Claude + Codex" },
    DefaultSite { pattern: "www.haskell.org", source: "Claude" },
    DefaultSite { pattern: "hackage.haskell.org", source: "Claude" },
    DefaultSite { pattern: "swift.org", source: "Claude + Codex" },
    DefaultSite { pattern: "www.swift.org", source: "Claude" },
    DefaultSite { pattern: "apt.llvm.org", source: "Codex" },
    DefaultSite { pattern: "dl.k8s.io", source: "Claude" },
    DefaultSite { pattern: "pkgs.k8s.io", source: "Claude" },
    DefaultSite { pattern: "k8s.io", source: "Claude + Codex" },
    DefaultSite { pattern: "www.k8s.io", source: "Claude" },
    DefaultSite { pattern: "releases.hashicorp.com", source: "Claude" },
    DefaultSite { pattern: "apt.releases.hashicorp.com", source: "Claude" },
    DefaultSite { pattern: "rpm.releases.hashicorp.com", source: "Claude" },
    DefaultSite { pattern: "archive.releases.hashicorp.com", source: "Claude" },
    DefaultSite { pattern: "hashicorp.com", source: "Claude + Codex" },
    DefaultSite { pattern: "www.hashicorp.com", source: "Claude" },
    DefaultSite { pattern: "developer.apple.com", source: "Claude" },
    DefaultSite { pattern: "developer.android.com", source: "Claude" },
    DefaultSite { pattern: "pkg.stainless.com", source: "Claude" },
    DefaultSite { pattern: "packagecloud.io", source: "Claude + Codex" },
    DefaultSite { pattern: "*.packagecloud.io", source: "Claude" },
    // --- Linux distribution mirrors & package archives ---
    // Both sources take in whole domains here. These are their package servers by name: the domains also
    // hold paste sites, home pages and Git servers where anyone can leave something to be read back.
    DefaultSite { pattern: "ubuntu.com", source: "Claude + Codex" },
    DefaultSite { pattern: "www.ubuntu.com", source: "Claude (*.ubuntu.com)" },
    DefaultSite { pattern: "archive.ubuntu.com", source: "Claude (*.ubuntu.com)" },
    DefaultSite { pattern: "*.archive.ubuntu.com", source: "Claude (*.ubuntu.com)" },
    DefaultSite { pattern: "security.ubuntu.com", source: "Claude (*.ubuntu.com)" },
    DefaultSite { pattern: "ports.ubuntu.com", source: "Claude (*.ubuntu.com)" },
    DefaultSite { pattern: "releases.ubuntu.com", source: "Claude (*.ubuntu.com)" },
    DefaultSite { pattern: "launchpad.net", source: "Claude + Codex" },
    DefaultSite { pattern: "www.launchpad.net", source: "Claude" },
    DefaultSite { pattern: "ppa.launchpad.net", source: "Claude + Codex" },
    DefaultSite { pattern: "cache.nixos.org", source: "Claude (*.nixos.org)" },
    DefaultSite { pattern: "channels.nixos.org", source: "Claude (*.nixos.org)" },
    DefaultSite { pattern: "releases.nixos.org", source: "Claude (*.nixos.org)" },
    DefaultSite { pattern: "tarballs.nixos.org", source: "Claude (*.nixos.org)" },
    DefaultSite { pattern: "debian.org", source: "Codex" },
    DefaultSite { pattern: "www.debian.org", source: "Codex (below debian.org)" },
    DefaultSite { pattern: "deb.debian.org", source: "Codex (below debian.org)" },
    DefaultSite { pattern: "security.debian.org", source: "Codex (below debian.org)" },
    DefaultSite { pattern: "ftp.debian.org", source: "Codex (below debian.org)" },
    DefaultSite { pattern: "archive.debian.org", source: "Codex (below debian.org)" },
    DefaultSite { pattern: "snapshot.debian.org", source: "Codex (below debian.org)" },
    DefaultSite { pattern: "alpinelinux.org", source: "Codex" },
    DefaultSite { pattern: "www.alpinelinux.org", source: "Codex (below alpinelinux.org)" },
    DefaultSite { pattern: "dl-cdn.alpinelinux.org", source: "Codex (below alpinelinux.org)" },
    DefaultSite { pattern: "archlinux.org", source: "Codex" },
    DefaultSite { pattern: "www.archlinux.org", source: "Codex (below archlinux.org)" },
    DefaultSite { pattern: "archive.archlinux.org", source: "Codex (below archlinux.org)" },
    DefaultSite { pattern: "fedoraproject.org", source: "Codex" },
    DefaultSite { pattern: "dl.fedoraproject.org", source: "Codex (below fedoraproject.org)" },
    DefaultSite { pattern: "download.fedoraproject.org", source: "Codex (below fedoraproject.org)" },
    DefaultSite { pattern: "mirrors.fedoraproject.org", source: "Codex (below fedoraproject.org)" },
    DefaultSite { pattern: "registry.fedoraproject.org", source: "Codex (below fedoraproject.org)" },
    DefaultSite { pattern: "centos.org", source: "Codex" },
    DefaultSite { pattern: "www.centos.org", source: "Codex (below centos.org)" },
    DefaultSite { pattern: "mirror.centos.org", source: "Codex (below centos.org)" },
    DefaultSite { pattern: "mirror.stream.centos.org", source: "Codex (below centos.org)" },
    DefaultSite { pattern: "mirrors.centos.org", source: "Codex (below centos.org)" },
    DefaultSite { pattern: "vault.centos.org", source: "Codex (below centos.org)" },
    // --- Schemas & static font CDNs ---
    DefaultSite { pattern: "json-schema.org", source: "Claude + Codex" },
    DefaultSite { pattern: "www.json-schema.org", source: "Claude" },
    DefaultSite { pattern: "json.schemastore.org", source: "Claude + Codex" },
    DefaultSite { pattern: "www.schemastore.org", source: "Claude" },
    DefaultSite { pattern: "fonts.googleapis.com", source: "Claude" },
    DefaultSite { pattern: "fonts.gstatic.com", source: "Claude" },
];

/// Compiled set of exact hostnames and `*.suffix` wildcards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allowlist {
    exact: HashSet<String>,
    /// Normalized lowercase suffixes without leading `*.` (e.g. `"ubuntu.com"` for `*.ubuntu.com`).
    wildcards: Vec<String>,
}

impl Default for Allowlist {
    fn default() -> Self {
        Self::with_extra(&[]).expect("built-in default site list must always be valid")
    }
}

impl Allowlist {
    /// Builds the default site list plus any validated user extra sites.
    pub fn with_extra(extra: &[String]) -> Result<Self, String> {
        let mut list = Self { exact: HashSet::with_capacity(DEFAULT_SITES.len()), wildcards: Vec::new() };
        for site in DEFAULT_SITES {
            list.insert_validated(site.pattern)?;
        }
        for raw in extra {
            list.insert_validated(raw)?;
        }
        Ok(list)
    }

    /// Builds an allowlist from explicit patterns only (useful in unit tests).
    pub fn from_patterns(patterns: &[&str]) -> Result<Self, String> {
        let mut list = Self { exact: HashSet::new(), wildcards: Vec::new() };
        for pattern in patterns {
            list.insert_validated(pattern)?;
        }
        Ok(list)
    }

    fn insert_validated(&mut self, raw: &str) -> Result<(), String> {
        let normalized = validate_site_entry(raw)?;
        if let Some(suffix) = normalized.strip_prefix("*.") {
            if !self.wildcards.iter().any(|existing| existing == suffix) {
                self.wildcards.push(suffix.to_owned());
            }
        } else {
            self.exact.insert(normalized);
        }
        Ok(())
    }

    /// True if `host` is a valid non-IP DNS hostname matching an exact entry or `*.suffix` wildcard.
    pub fn allows(&self, host: &str) -> bool {
        let Some(normalized) = request_host(host) else {
            return false;
        };
        if self.exact.contains(&normalized) {
            return true;
        }
        self.wildcards.iter().any(|suffix| matches_wildcard(&normalized, suffix))
    }
}

/// True when `host` is a strict subdomain of `suffix` (at least one label before `.suffix`).
fn matches_wildcard(host: &str, suffix: &str) -> bool {
    let Some(prefix) = host.strip_suffix(suffix) else {
        return false;
    };
    let Some(before_dot) = prefix.strip_suffix('.') else {
        return false;
    };
    !before_dot.is_empty() && !before_dot.starts_with('.') && !before_dot.ends_with('.')
}

/// Normalizes a runtime request host (allowing at most one trailing FQDN dot) and rejects IP
/// literals, invalid characters, and empty labels.
pub(crate) fn request_host(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.len() > 254 {
        return None;
    }
    let trimmed = raw.strip_suffix('.').unwrap_or(raw);
    if trimmed.is_empty() || trimmed.len() > 253 {
        return None;
    }
    if trimmed.contains([':', '[', ']', '/', '\\', '@', '?', '#'])
        || trimmed.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if is_ip_literal(&lower) {
        return None;
    }
    if !is_valid_dns_name(&lower) {
        return None;
    }
    Some(lower)
}

/// Validates a single user-entered site pattern (exact host or `*.suffix`).
/// Rejects schemes, paths, queries, userinfo, ports, bare `*`, localhost, and IP literals.
pub fn validate_site_entry(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a host name such as registry.example.com or *.example.com.".into());
    }
    if trimmed.contains("://") {
        return Err(format!("Remove the scheme from \"{trimmed}\" (use a bare host name, not http:// or https://)."));
    }
    if trimmed.bytes().any(|b| b.is_ascii_whitespace() || b.is_ascii_control()) {
        return Err(format!("\"{trimmed}\" contains spaces or control characters."));
    }
    if trimmed.contains(['/', '\\', '?', '#']) {
        return Err(format!("\"{trimmed}\" must be a host name only, without a path or query."));
    }
    if trimmed.contains('@') {
        return Err(format!("\"{trimmed}\" must be a host name only, without credentials."));
    }
    if trimmed.contains([':', '[', ']']) {
        return Err(format!("\"{trimmed}\" must be a host name only, without a port or IPv6 address."));
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "*" || lower == "*." || lower == "*.*" {
        return Err("A bare wildcard is not allowed; name a domain such as *.example.com.".into());
    }
    let (wildcard, base) = if let Some(rest) = lower.strip_prefix("*.") {
        if rest.contains('*') {
            return Err(format!("\"{trimmed}\" may only have a single leading *. wildcard."));
        }
        (true, rest)
    } else if lower.contains('*') {
        return Err(format!("Wildcards in \"{trimmed}\" are only allowed as a leading *. prefix."));
    } else {
        (false, lower.as_str())
    };
    if base.starts_with('.') || base.ends_with('.') || base.contains("..") {
        return Err(format!("\"{trimmed}\" is not a valid host name."));
    }
    if is_ip_literal(base) {
        return Err(format!("IP addresses are not allowed (\"{trimmed}\"); enter a domain name."));
    }
    if base == "localhost" || base.ends_with(".localhost") {
        return Err(format!("Localhost cannot be added (\"{trimmed}\")."));
    }
    if !base.contains('.') {
        return Err(format!("\"{trimmed}\" must include a domain name (for example example.com or *.example.com)."));
    }
    if !is_valid_dns_name(base) {
        return Err(format!("\"{trimmed}\" is not a valid host name."));
    }
    if base.rsplit('.').next().is_some_and(|tld| tld.bytes().all(|b| b.is_ascii_digit())) {
        return Err(format!("IP addresses or numeric domains are not allowed (\"{trimmed}\")."));
    }
    Ok(if wildcard { format!("*.{base}") } else { base.to_owned() })
}

/// Parses a list of extra sites separated by newlines (or whitespace/commas/semicolons when
/// pasted into a single-line input), validating every entry and removing duplicates.
pub fn parse_extra_sites(raw: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for token in raw.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';')) {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        let valid = validate_site_entry(token)?;
        if !out.contains(&valid) {
            if out.len() >= MAX_EXTRA_SITES {
                return Err(format!("At most {MAX_EXTRA_SITES} extra sites can be saved."));
            }
            out.push(valid);
        }
    }
    Ok(out)
}

/// True if `s` is an IPv4/IPv6 literal or an alternate numeric IPv4 form (decimal, octal, hex).
fn is_ip_literal(s: &str) -> bool {
    let bare = s.strip_prefix('[').and_then(|r| r.strip_suffix(']')).unwrap_or(s);
    if bare.parse::<IpAddr>().is_ok() {
        return true;
    }
    // Catch shorthand/octal/hex IPv4 forms such as `127.1`, `0177.0.0.1`, `2130706433`, `0x7f000001`.
    let parts: Vec<&str> = bare.split('.').collect();
    (1..=4).contains(&parts.len()) && parts.iter().all(|p| is_ipv4_numeric_part(p))
}

fn is_ipv4_numeric_part(part: &str) -> bool {
    if part.is_empty() {
        return false;
    }
    if let Some(hex) = part.strip_prefix("0x").or_else(|| part.strip_prefix("0X")) {
        return !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit());
    }
    part.bytes().all(|b| b.is_ascii_digit())
}

fn is_valid_dns_name(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        if label.starts_with('-') || label.ends_with('-') {
            return false;
        }
        if !label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_site_list_is_valid_and_covers_core_registries_without_upload_sinks() {
        let list = Allowlist::default();
        for site in DEFAULT_SITES {
            assert!(!site.source.is_empty(), "missing provenance for {}", site.pattern);
            assert!(validate_site_entry(site.pattern).is_ok(), "invalid built-in entry {}", site.pattern);
        }
        for allowed in [
            "crates.io",
            "index.crates.io",
            "static.crates.io",
            "registry.npmjs.org",
            "pypi.org",
            "files.pythonhosted.org",
            "proxy.golang.org",
            "github.com",
            "api.github.com",
            "raw.githubusercontent.com",
            "archive.ubuntu.com",
            "deb.debian.org",
            "dl-cdn.alpinelinux.org",
            "CRATES.IO",
            "crates.io.",
        ] {
            assert!(list.allows(allowed), "expected default list to allow {allowed}");
        }
        for blocked in [
            "example.com",
            "evilcrates.io",
            "sub.crates.io",
            "gist.github.com",
            "paste.ubuntu.com",
            "people.debian.org",
            "paste.debian.org",
            "paste.fedoraproject.org",
            "paste.centos.org",
            "aur.archlinux.org",
            "gitlab.alpinelinux.org",
            "gist.githubusercontent.com",
            "bucket.s3.amazonaws.com",
            "myaccount.blob.core.windows.net",
            "storage.googleapis.com",
            "my.r2.cloudflarestorage.com",
            "http-intake.logs.datadoghq.com",
            "api.honeycomb.io",
            "api.anthropic.com",
            "sourceforge.net",
            "downloads.sourceforge.net",
            "127.0.0.1",
            "169.254.169.254",
            "::1",
        ] {
            assert!(!list.allows(blocked), "expected default list to block {blocked}");
        }
    }

    #[test]
    fn wildcard_matching_requires_subdomain_boundary_and_rejects_apex_and_suffix_spoofing() {
        let list = Allowlist::from_patterns(&["*.example.com", "exact.test"]).unwrap();
        assert!(list.allows("a.example.com"));
        assert!(list.allows("a.b.c.example.com"));
        assert!(list.allows("API.Example.COM."));
        assert!(!list.allows("example.com"));
        assert!(!list.allows("notexample.com"));
        assert!(!list.allows("example.com.evil.org"));
        assert!(!list.allows(".example.com"));
        assert!(!list.allows("a..example.com"));
        assert!(list.allows("exact.test"));
        assert!(!list.allows("sub.exact.test"));
    }

    #[test]
    fn validate_site_entry_rejects_bad_user_inputs_and_accepts_good_ones() {
        for (input, expected) in [
            ("Registry.Example.COM", "registry.example.com"),
            ("  *.internal.example.org  ", "*.internal.example.org"),
            ("my-mirror-1.corp.local", "my-mirror-1.corp.local"),
        ] {
            assert_eq!(validate_site_entry(input).unwrap(), expected);
        }
        for bad in [
            "",
            "   ",
            "*",
            "*.",
            "*.*",
            "*.com",
            "*.*.example.com",
            "foo.*.example.com",
            "example.*",
            "https://example.com",
            "http://example.com",
            "example.com/path",
            "example.com\\path",
            "example.com?a=1",
            "example.com#frag",
            "example.com:443",
            "user@example.com",
            "bad host.com",
            ".example.com",
            "example.com.",
            "a..example.com",
            "-bad.example.com",
            "bad-.example.com",
            "localhost",
            "sub.localhost",
            "*.localhost",
            "127.0.0.1",
            "10.0.0.1",
            "169.254.169.254",
            "8.8.8.8",
            "127.1",
            "0177.0.0.1",
            "2130706433",
            "0x7f000001",
            "0x7f.0.0.1",
            "::1",
            "[::1]",
            "*.127.0.0.1",
            "*.1.2.3",
            "singlelabel",
        ] {
            assert!(validate_site_entry(bad).is_err(), "expected validation to reject {bad:?}");
        }
    }

    #[test]
    fn parse_extra_sites_handles_multiline_dedup_and_rejects_invalid_lines() {
        let parsed =
            parse_extra_sites("\n  registry.corp.example \n*.mirror.example.org\nREGISTRY.CORP.EXAMPLE\n\n").unwrap();
        assert_eq!(parsed, vec!["registry.corp.example", "*.mirror.example.org"]);

        assert!(parse_extra_sites("good.example.com\nhttps://bad.example.com").is_err());
        assert!(parse_extra_sites("good.example.com\n*").is_err());
        assert!(parse_extra_sites("good.example.com\n127.0.0.1").is_err());
    }
}
