//! Pending updates: reading the update lists, choosing the Arch packages to update together, and the store's own new
//! releases. The bash script of an update run is in [`crate::update_script`].

use crate::distro::Family;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

pub use crate::update_script::{update_root_steps, update_script, UpdatePlan};

/// `source`: Flatpak, Arch, AUR, AppImage or HowlStore. `url`: where an AppImage update or a new store release downloads from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateEntry {
    pub id: String,
    pub name: String,
    pub from: String,
    pub to: String,
    pub source: String,
    pub url: String,
    /// AppImage: the SHA-1 its .zsync file gives for the new file; the update checks the download against it
    pub sha1: String,
}

/// `pacman -Qi` output: each package and the installed packages that need it ("Required By").
pub fn parse_required_by(text: &str) -> HashMap<String, Vec<String>> {
    let mut found = HashMap::new();
    let mut name = "";
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        match key.trim() {
            "Name" => name = value.trim(),
            "Required By" if !name.is_empty() => {
                let users = value.split_whitespace().filter(|u| *u != "None").map(str::to_string).collect();
                found.insert(name.to_string(), users);
            }
            _ => {}
        }
    }
    found
}

/// The repository packages to update together with `target`, `target` first. Arch only supports upgrading everything at
/// once: a package built for the new version of a library breaks while the old one stays, and the other way round. So
/// whatever the update upgrades brings along the waiting updates of the packages that need it, which were rebuilt for its
/// new version, until nothing more joins. Packages without a waiting update stay: they work with the new versions, as
/// after a full upgrade. `pending`: packages with an update waiting. `required_by`: from `parse_required_by`.
/// `transaction`: the packages pacman installs or upgrades for a set of targets.
pub fn update_together(
    target: &str,
    pending: &HashSet<String>,
    required_by: &HashMap<String, Vec<String>>,
    transaction: impl Fn(&[String]) -> Result<Vec<String>, String>,
) -> Result<Vec<String>, String> {
    let mut together = vec![target.to_string()];
    loop {
        let upgraded = transaction(&together)?;
        if !add_waiting(&mut together, &upgraded, pending, required_by) {
            together[1..].sort();
            return Ok(together);
        }
    }
}

/// One round of [`update_together`]: the waiting updates among the packages pacman upgrades, the packages already in
/// `together`, and the packages that need any of them join `together`. False when nothing joined.
fn add_waiting(together: &mut Vec<String>, upgraded: &[String], pending: &HashSet<String>, required_by: &HashMap<String, Vec<String>>) -> bool {
    let before = together.len();
    let upgraded_waiting = upgraded.iter().filter(|p| pending.contains(*p));
    let candidates: Vec<String> = upgraded_waiting
        .chain(together.iter())
        .flat_map(|package| required_by.get(package).into_iter().flatten().chain([package]))
        .cloned()
        .collect();
    for candidate in candidates {
        if pending.contains(&candidate) && !together.contains(&candidate) {
            together.push(candidate);
        }
    }
    together.len() > before
}

/// `checkupdates` and `paru -Qua` lines: "name old -> new".
pub fn parse_arch_updates(text: &str, source: &str) -> Vec<UpdateEntry> {
    static LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\S+)\s+(\S+)\s+->\s+(\S+)$").unwrap());
    text.lines()
        .filter_map(|row| LINE.captures(row.trim()))
        .map(|c| UpdateEntry { id: c[1].into(), name: c[1].into(), from: c[2].into(), to: c[3].into(), source: source.into(), ..Default::default() })
        .collect()
}

/// A package line of `pkcon --plain`: "Bug fix      xz-libs-1:5.8.1-4.fc41.x86_64 (updates)".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PkPackage {
    /// "Installed", "Available", "Security", "Bug fix", …
    pub kind: String,
    pub name: String,
    pub version: String,
    /// The repository, sometimes with a prefix: "auto:debian-stable-main", "updates", "installed"
    pub data: String,
}

/// The package lines after "Results:"; the indented lines that repeat a package during a transaction are skipped.
/// pkcon prints name-version.arch: the version starts at the first "-" followed by a digit, the arch after the last ".".
pub fn parse_pkcon(text: &str) -> Vec<PkPackage> {
    static LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\S.*?)\s+(\S+)\s+\(([^)]*)\)$").unwrap());
    static VERSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"-[0-9]").unwrap());
    let results = text.split_once("Results:").map_or("", |(_, rest)| rest);
    results
        .lines()
        .filter_map(|line| LINE.captures(line.trim_end()))
        .filter_map(|c| {
            let full = c[2].rsplit_once('.').map_or(&c[2], |(rest, _arch)| rest);
            let at = VERSION.find(full)?.start();
            Some(PkPackage { kind: c[1].into(), name: full[..at].into(), version: full[at + 1..].into(), data: c[3].into() })
        })
        .collect()
}

/// `flatpak remote-ls --updates --columns=application,name,version,branch` lines, each application once.
pub fn parse_flatpak_updates(text: &str, installed_versions: &HashMap<String, String>) -> Vec<UpdateEntry> {
    let mut seen = HashSet::new();
    text.lines()
        .filter_map(|row| {
            let f: Vec<&str> = row.split('\t').collect();
            if f.len() < 3 || f[0].is_empty() || !seen.insert(f[0]) {
                return None;
            }
            // Runtimes (GNOME Platform, KDE Platform…) have no version of their own: the branch tells which one.
            let to = if f[2].is_empty() { f.get(3).copied().unwrap_or("") } else { f[2] };
            Some(UpdateEntry {
                id: f[0].into(),
                name: if f[1].is_empty() { f[0] } else { f[1] }.into(),
                from: installed_versions.get(f[0]).cloned().unwrap_or_default(),
                to: if to.is_empty() { "newer" } else { to }.into(),
                source: "Flatpak".into(),
                ..Default::default()
            })
        })
        .collect()
}

/// Numeric dotted versions compared part by part; a missing part counts as 0.
fn version_newer(candidate: &str, current: &str) -> bool {
    let parts = |v: &str| v.split('.').map(|p| p.parse::<u64>().unwrap_or(0)).collect::<Vec<_>>();
    let (a, b) = (parts(candidate), parts(current));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

pub const RELEASE_ARCHIVE_PREFIX: &str = "https://github.com/LaskyWolf/howlstore/archive/refs/tags/";

/// The package .github/workflows/release.yml builds for each system and attaches to each release, with
/// "<name>.sha256" beside it. `None`: the store cannot update itself there.
pub fn release_package(family: Family) -> Option<&'static str> {
    match family {
        Family::Arch => Some("howlstore-x86_64.pkg.tar.zst"),
        Family::Rpm => Some("howlstore-x86_64.rpm"),
        Family::Deb => Some("howlstore-amd64.deb"),
        Family::Other => None,
    }
}

/// GitHub's latest-release answer against the running version: the update entry (url = source archive), or `None`
/// when it is not newer.
pub fn parse_self_update(release_json: &str, current: &str) -> Option<UpdateEntry> {
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^v[0-9]+(\.[0-9]+)*$").unwrap());
    let release: serde_json::Value = serde_json::from_str(release_json).ok()?;
    let tag = release["tag_name"].as_str().filter(|tag| TAG.is_match(tag))?;
    let version = &tag[1..];
    version_newer(version, current).then(|| UpdateEntry {
        id: "howlstore".into(),
        name: "HowlStore".into(),
        from: current.into(),
        to: version.into(),
        source: "HowlStore".into(),
        url: format!("{RELEASE_ARCHIVE_PREFIX}{tag}.tar.gz"),
        ..Default::default()
    })
}

/// Services listed by the update's last step as "needs-restart: name.service" (they run files the upgrade replaced).
pub fn parse_services_to_restart(log: &str) -> Vec<String> {
    static LINE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^needs-restart: ([A-Za-z0-9:_.@\-]+\.service)$").unwrap());
    let mut services: Vec<String> = Vec::new();
    for row in log.lines() {
        if let Some(c) = LINE.captures(row.trim()) {
            if !services.iter().any(|s| s == &c[1]) {
                services.push(c[1].into());
            }
        }
    }
    services
}

/// The commit a development package was built from, from its version: "r627.b016d7d1-1" → "b016d7d1",
/// "32.2.2.r59.g57bfcf1-1" → "57bfcf1". `None` when the version names no commit.
pub fn vcs_commit(version: &str) -> Option<&str> {
    let without_rel = version.rsplit_once('-').map_or(version, |(v, _)| v);
    let last = without_rel.rsplit('.').next()?;
    let hash = last.strip_prefix('g').filter(|h| h.len() >= 7 && h.chars().all(|c| c.is_ascii_hexdigit())).unwrap_or(last);
    (hash.len() >= 7 && hash.chars().all(|c| c.is_ascii_hexdigit())).then_some(hash)
}

/// The first git source of a .SRCINFO as (address, ref for `git ls-remote`): "refs/heads/<branch>" for `#branch=`,
/// "HEAD" without a fragment. `None` for packages pinned to a commit or tag, or without a git source.
pub fn srcinfo_git_source(srcinfo: &str) -> Option<(String, String)> {
    let source = srcinfo.lines().filter_map(|l| l.trim().strip_prefix("source = ")).find(|s| s.contains("git+"))?;
    let url = source.split_once("git+")?.1;
    let (url, fragment) = url.split_once('#').unwrap_or((url, ""));
    let url = url.split_once('?').map_or(url, |(u, _)| u);
    let reference = match fragment.split_once('=') {
        None => "HEAD".to_string(),
        Some(("branch", branch)) => format!("refs/heads/{branch}"),
        Some(_) => return None,
    };
    Some((url.to_string(), reference))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkcon_package_lines() {
        let fedora = "Transaction:\tGetting updates\nStatus: \tFinished\nResults:\nBug fix      xz-1:5.8.1-4.fc41.x86_64 (updates)\nSecurity     xz-libs-1:5.8.1-4.fc41.x86_64 (updates)\n";
        let found = parse_pkcon(fedora);
        assert_eq!(found.len(), 2);
        assert_eq!(
            (found[1].kind.as_str(), found[1].name.as_str(), found[1].version.as_str(), found[1].data.as_str()),
            ("Security", "xz-libs", "1:5.8.1-4.fc41", "updates")
        );
        let debian = "Results:\nInstalled    base-files-13.8+deb13u8.amd64 (auto:debian-stable-main)\nDownloaded   nano-8.4-1+deb13u1.amd64 (+manual:debian-stable-main)\n             nano-8.4-1+deb13u1.amd64 (+manual:debian-stable-main)\nInstalled    adduser-3.152.all (auto:debian-stable-main)\n";
        let names: Vec<(String, String)> = parse_pkcon(debian).into_iter().map(|p| (p.name, p.version)).collect();
        assert_eq!(names, [("base-files", "13.8+deb13u8"), ("nano", "8.4-1+deb13u1"), ("adduser", "3.152")].map(|(a, b)| (a.to_string(), b.to_string())));
        assert!(parse_pkcon("Status: \tFinished\n").is_empty(), "no Results: section");
    }

    #[test]
    fn arch_and_flatpak_updates() {
        let updates = parse_arch_updates("systemd  262-1 -> 262.1-1\nnoise line\nlinux  7.2.9-2  ->  7.2.11-1\n", "Arch");
        assert_eq!(updates.len(), 2);
        assert_eq!((updates[0].name.as_str(), updates[1].to.as_str(), updates[1].source.as_str()), ("systemd", "7.2.11-1", "Arch"));
        let installed = HashMap::from([("org.a.B".to_string(), "1.0".to_string())]);
        let flatpaks = parse_flatpak_updates("org.a.B\tB\t2.0\t\norg.a.B\tB\t2.0\t\norg.c.D\tD\t1.1\t\n", &installed);
        assert_eq!(flatpaks.len(), 2);
        assert_eq!((flatpaks[0].from.as_str(), flatpaks[1].from.as_str()), ("1.0", ""));
    }

    #[test]
    fn self_update_from_github() {
        let release = |tag: &str| format!(r#"{{"tag_name":"{tag}"}}"#);
        let newer = parse_self_update(&release("v1.2.0"), "1.1.0").unwrap();
        assert_eq!((newer.to.as_str(), newer.from.as_str(), newer.source.as_str()), ("1.2.0", "1.1.0", "HowlStore"));
        assert_eq!(newer.url, "https://github.com/LaskyWolf/howlstore/archive/refs/tags/v1.2.0.tar.gz");
        assert!(parse_self_update(&release("v1.1.0"), "1.1.0").is_none() && parse_self_update(&release("v1.0.9"), "1.1.0").is_none());
        assert!(parse_self_update(&release("v1.10.0"), "1.9.0").is_some());
        assert!(
            parse_self_update(&release("v1.2.0; rm"), "1.1.0").is_none()
                && parse_self_update("{}", "1.1.0").is_none()
                && parse_self_update("not json", "1.1.0").is_none()
        );
    }

    #[test]
    fn services_are_parsed_once_and_only_when_safe() {
        let log = "x\nneeds-restart: a.service\n  needs-restart: b@1.service  \nneeds-restart: a.service\nneeds-restart: c;rm -rf x.service\nneeds-restart: ../d.service\nneeds-restart: e\n";
        assert_eq!(parse_services_to_restart(log), ["a.service", "b@1.service"]);
    }

    #[test]
    fn updates_that_go_together() {
        let qi = "Name            : icu\nVersion         : 78-1\nRequired By     : qt6-base  harfbuzz-icu  libxml2\n\nName            : krita\nRequired By     : None\n";
        let required_by = parse_required_by(qi);
        assert_eq!(required_by["icu"], ["qt6-base", "harfbuzz-icu", "libxml2"]);
        assert!(required_by["krita"].is_empty());
        let set = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<HashSet<String>>();
        let mut required_by = required_by;
        required_by.insert("qt6-base".into(), vec!["krita".into(), "dolphin".into()]);
        // Krita needs the new qt6-base, which needs the new icu: pacman upgrades both along
        let transaction = |targets: &[String]| -> Result<Vec<String>, String> {
            let mut all: Vec<String> = targets.to_vec();
            if targets.iter().any(|t| t == "krita") {
                all.extend(["qt6-base".to_string(), "icu".to_string()]);
            }
            Ok(all)
        };
        // libxml2 has no update waiting, so it stays; dolphin and harfbuzz-icu were rebuilt and come along
        let pending = set(&["krita", "qt6-base", "icu", "dolphin", "harfbuzz-icu", "firefox"]);
        assert_eq!(update_together("krita", &pending, &required_by, transaction).unwrap(), ["krita", "dolphin", "harfbuzz-icu", "icu", "qt6-base"]);
        // Nothing needs firefox and it needs nothing new: alone
        assert_eq!(update_together("firefox", &pending, &required_by, transaction).unwrap(), ["firefox"]);
        assert!(update_together("krita", &pending, &required_by, |_| Err("target not found".into())).is_err());
    }

    #[test]
    fn development_package_commits_and_sources() {
        assert_eq!(vcs_commit("r627.b016d7d1-1"), Some("b016d7d1"));
        assert_eq!(vcs_commit("32.2.2.r59.g57bfcf1-1"), Some("57bfcf1"));
        assert_eq!(vcs_commit("1.4.2-1"), None);
        assert_eq!(vcs_commit("r12.1234-1"), None);
        let srcinfo = "pkgbase = x-git\n\tsource = x-git::git+https://github.com/a/x.git#branch=main\n\tsource = extra.patch\n";
        assert_eq!(srcinfo_git_source(srcinfo), Some(("https://github.com/a/x.git".into(), "refs/heads/main".into())));
        assert_eq!(srcinfo_git_source("\tsource = git+https://g.org/y.git?signed\n").unwrap().1, "HEAD");
        assert_eq!(srcinfo_git_source("\tsource = git+https://g.org/y.git#tag=v1\n"), None);
        assert_eq!(srcinfo_git_source("\tsource = https://g.org/y.tar.gz\n"), None);
    }
}
