//! Pending updates, the store's own new releases, and the bash script of an update run.

use crate::distro::Family;
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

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
        let before = together.len();
        for package in upgraded.iter().filter(|p| pending.contains(*p)).chain(together.clone().iter()) {
            for user in required_by.get(package).into_iter().flatten().chain([package]) {
                if pending.contains(user) && !together.contains(user) {
                    together.push(user.clone());
                }
            }
        }
        if together.len() == before {
            together[1..].sort();
            return Ok(together);
        }
    }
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
const RELEASE_DOWNLOAD_PREFIX: &str = "https://github.com/LaskyWolf/howlstore/releases/download/";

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

/// What one update run includes. `self_url`: the source archive of a newer HowlStore release, installed as the very last
/// step, so a failure there loses nothing else. The package built for that release is used when its checksum matches;
/// otherwise, on Arch only, the archive is built here. Only the project's own release archives are accepted.
#[derive(Debug, Clone, Default)]
pub struct UpdatePlan {
    pub system: bool,
    /// Arch updates with pacman; the others through PackageKit, which asks for the password itself
    pub family: Family,
    pub flatpak: bool,
    pub app_images: bool,
    pub self_url: Option<String>,
}

/// The root helper steps [`update_script`] asks for (see [`crate::jobs::JobSpec::root_steps`]): the upgrade, and the
/// store's own package, which the script downloads or builds in a temporary folder.
pub fn update_root_steps(plan: &UpdatePlan) -> Vec<crate::keeper::Allow> {
    use crate::keeper::Allow;
    let mut steps = Vec::new();
    if plan.family == Family::Arch && plan.system {
        steps.push(Allow::Exact(vec!["upgrade".into()]));
    }
    if plan.family == Family::Arch && plan.self_url.is_some() {
        steps.push(Allow::Files { verb: "install-self".into(), flags: Vec::new(), dirs: Vec::new() });
    }
    steps
}

/// The bash script of an update run and the names of its steps. `$1` is the store's program (it imports the AppImages),
/// the other arguments are "id<TAB>url<TAB>name" per AppImage. Each step prints "==> <name>" first. A failed system
/// upgrade stops everything; a failed AUR, Flatpak, AppImage or HowlStore step is reported and the script goes on,
/// ending with status 1.
pub fn update_script(plan: &UpdatePlan) -> (String, Vec<String>) {
    static ARCHIVE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^https://github\.com/LaskyWolf/howlstore/archive/refs/tags/v[0-9.]+\.tar\.gz$").unwrap());
    let mut names = Vec::new();
    let mut script = String::from("fail=0\nexe=\"$1\"; shift\n");
    let mut section = |name: &str, script: &mut String| {
        names.push(name.to_string());
        script.push_str(&format!("echo '==> {name}'\n"));
    };
    if plan.system && plan.family != Family::Arch {
        // PackageKit asks for the password itself; exit code 5 means there was nothing to do
        section("System packages", &mut script);
        script.push_str("pkcon refresh --plain; pkcon update -y --plain; code=$?; [ $code -eq 0 ] || [ $code -eq 5 ] || { echo '==> The system upgrade failed, so nothing else was updated.'; exit 1; }\n");
    } else if plan.system {
        // One root session for the upgrade and what follows it, so the password is asked once. The helper prints the
        // "Cache and services" step itself; if it does not get through the upgrade the whole run stops.
        section("System packages", &mut script);
        section("Cache and services", &mut String::new());
        script.push_str("pkexec \"$HOWLSTORE_ROOT\" upgrade || { echo '==> The system upgrade failed, so nothing else was updated.'; exit 1; }\n");
    }
    if plan.flatpak {
        section("Flatpak apps", &mut script);
        script.push_str("flatpak update -y --noninteractive || { echo '==> The Flatpak update failed.'; fail=1; }\n");
    }
    if plan.app_images {
        section("AppImages", &mut script);
        // Each AppImage downloads under its old name over https only, must match the SHA-1 its .zsync file gave, is imported
        // as the new copy, and the old copy goes away.
        script.push_str(
            "tmp=$(mktemp -d); trap 'rm -rf \"$tmp\"' EXIT\n\
             for item in \"$@\"; do\n\
             \x20 IFS=$'\\t' read -r id url sha1 name <<<\"$item\"\n\
             \x20 echo \"Downloading $name\"; mkdir -p \"$tmp/$id\"; file=\"$tmp/$id/${name//\\//_}.AppImage\"\n\
             \x20 if curl -fsSL --proto =https --proto-redir =https -o \"$file\" \"$url\" && [ \"$(sha1sum < \"$file\" | cut -d' ' -f1)\" = \"$sha1\" ] \\\n\
             \x20   && \"$exe\" --import-appimage \"$file\" --replaces \"$id\"; then echo \"Updated $name\"; else echo \"Could not update $name\"; fail=1; fi\n\
             done\n",
        );
    }
    if plan.system && plan.family == Family::Arch {
        section("Orphan packages", &mut script); // Only reported: removing them is the user's call
        script.push_str("orphans=$(pacman -Qdtq 2>/dev/null); if [ -n \"$orphans\" ]; then echo 'Orphan packages (nothing needs them any more):'; echo \"$orphans\"; echo 'Remove them with: sudo pacman -Rns $(pacman -Qdtq)'; else echo 'No orphan packages.'; fi\n");
    }
    // The address goes into the script, so only the project's own release archives are accepted
    let url = plan.self_url.as_deref().filter(|url| ARCHIVE.is_match(url));
    if let (Some(url), Some(package)) = (url, release_package(plan.family)) {
        section("HowlStore", &mut script);
        let tag = url.rsplit('/').next().unwrap_or_default().trim_end_matches(".tar.gz");
        script.push_str(&format!(
            "dir=$(mktemp -d); pkg=\"$dir/{package}\"; built='{RELEASE_DOWNLOAD_PREFIX}{tag}/{package}'\n\
             if curl -fsSL -o \"$pkg\" \"$built\" && curl -fsSL -o \"$pkg.sha256\" \"$built.sha256\"; then\n\
             \x20 if (cd \"$dir\" && sha256sum -c --status {package}.sha256); then echo 'Downloaded the package built for this release.'; files=(\"$pkg\")\n\
             \x20 else echo 'The downloaded package does not match its checksum, so it is not installed.'; files=(); fi\n"
        ));
        if plan.family == Family::Arch {
            script.push_str(&format!(
                "else\n\
                 \x20 echo 'No package built for this release; building it here.'; rm -f \"$pkg\"\n\
                 \x20 curl -fsSL '{url}' | tar -xz -C \"$dir\" --strip-components=1 && (cd \"$dir\" && makepkg -sf --noconfirm) && files=(\"$dir\"/howlstore-[0-9]*.pkg.tar.*) || files=()\n\
                 fi\n\
                 if [ ${{#files[@]}} -gt 0 ] && pkexec \"$HOWLSTORE_ROOT\" install-self \"${{files[0]}}\"; then echo 'HowlStore updated.'; else echo '==> The HowlStore update failed.'; fail=1; fi\n"
            ));
        } else {
            // PackageKit installs the local file over the older version and asks for the password itself
            script.push_str(
                "else\n\
                 \x20 echo 'No package was built for this release: download it from https://github.com/LaskyWolf/howlstore/releases'; files=()\n\
                 fi\n\
                 if [ ${#files[@]} -gt 0 ]; then pkcon install-local -y --plain \"${files[0]}\"; code=$?; else code=1; fi\n\
                 if [ $code -eq 0 ] || [ $code -eq 5 ]; then echo 'HowlStore updated.'; else echo '==> The HowlStore update failed.'; fail=1; fi\n",
            );
        }
        script.push_str("rm -rf \"$dir\"\n");
    }
    script.push_str("exit $fail\n");
    (script, names)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::Command;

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
    fn packagekit_system_update_has_no_pacman_steps() {
        let (script, names) = update_script(&UpdatePlan { system: true, family: Family::Rpm, flatpak: true, ..Default::default() });
        assert_eq!(names, ["System packages", "Flatpak apps"]);
        assert!(script.contains("pkcon update -y") && !script.contains("pacman") && !script.contains("HOWLSTORE_ROOT"));
        let url = "https://github.com/LaskyWolf/howlstore/archive/refs/tags/v9.0.0.tar.gz";
        let (script, _) = update_script(&UpdatePlan { family: Family::Deb, self_url: Some(url.into()), ..Default::default() });
        assert!(script.contains("releases/download/v9.0.0/howlstore-amd64.deb") && script.contains("pkcon install-local -y"));
        assert!(!script.contains("makepkg") && !script.contains("HOWLSTORE_ROOT"), "no building or root helper outside Arch");
        let (script, names) = update_script(&UpdatePlan { family: Family::Other, self_url: Some(url.into()), ..Default::default() });
        assert!(names.is_empty() && !script.contains("curl"), "no package for this system: no step");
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

    /// Stand-ins for pkexec, pacman, flatpak, curl and the store, each writing its arguments to $LOG.
    struct Stubs {
        bin: tempfile::TempDir,
    }

    impl Stubs {
        fn new() -> Self {
            let stubs = Self { bin: tempfile::tempdir().unwrap() };
            stubs.stub("pkexec", "p=$1; shift; echo \"pkexec ${p##*/} $1\" >> \"$LOG\"; exec \"$p\" \"$@\"\n"); // Runs the real helper as the test user
            stubs.stub("pacman", "echo \"pacman $*\" >> \"$LOG\"; [ \"$1\" = -Syu ] && exit ${FAIL_PACMAN:-0}; exit 0\n");
            stubs.stub("paccache", "echo \"paccache $*\" >> \"$LOG\"; echo '==> finished: 2 packages removed'\n");
            stubs.stub("checkservices", "echo \"checkservices $*\" >> \"$LOG\"; echo \"Service 'dbus-broker.service' needs a restart\"; echo \"Service 'bluetooth.service' needs a restart\"; echo \"Service 'bluetooth.service' again\"\n");
            stubs.stub("flatpak", "echo \"flatpak $*\" >> \"$LOG\"\n");
            stubs.stub("curl", "echo \"curl $*\" >> \"$LOG\"; while [ $# -gt 1 ] && [ \"$1\" != -o ]; do shift; done; [ \"$1\" = -o ] && printf '%s' \"${BODY-}\" > \"$2\"; exit 0\n");
            stubs.stub("woof", "echo \"woof $*\" >> \"$LOG\"\n");
            stubs
        }

        fn stub(&self, name: &str, body: &str) {
            let path = self.bin.path().join(name);
            fs::write(&path, format!("#!/bin/sh\n{body}")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }

        /// Exit code, stdout, and the calls the stand-ins recorded.
        fn run(&self, script: &str, args: &[&str], env: &[(&str, &str)]) -> (i32, String, String) {
            let log = self.bin.path().join("log");
            let _ = fs::remove_file(&log);
            let path = format!("{}:{}", self.bin.path().display(), std::env::var("PATH").unwrap_or_default());
            let woof = self.bin.path().join("woof");
            let output = Command::new("bash")
                .args(["-c", script, "x"])
                .arg(&woof)
                .args(args)
                .env("PATH", path)
                .env("LOG", &log)
                .env("HOWLSTORE_ROOT", crate::jobs::SOURCE_HELPER)
                .envs(env.iter().copied())
                .current_dir(self.bin.path())
                .output()
                .unwrap();
            let calls = fs::read_to_string(Path::new(&log)).unwrap_or_default();
            (output.status.code().unwrap_or(-1), String::from_utf8_lossy(&output.stdout).into_owned(), calls)
        }
    }

    fn at(text: &str, needle: &str) -> usize {
        text.find(needle).unwrap_or_else(|| panic!("{needle:?} missing in {text:?}"))
    }

    #[test]
    fn full_run_order_and_failures() {
        let stubs = Stubs::new();
        let plan = UpdatePlan { system: true, flatpak: true, app_images: true, self_url: None, family: Family::Arch };
        let (full, names) = update_script(&plan);
        // AUR updates are not part of it: they go through the review first (aur.rs)
        assert_eq!(names, ["System packages", "Cache and services", "Flatpak apps", "AppImages", "Orphan packages"]);
        assert!(!full.contains("paru"));
        let image = "abc\thttps://x/Foo.AppImage\tda39a3ee5e6b4b0d3255bfef95601890afd80709\tFoo/Bar"; // The SHA-1 of an empty file
        let (code, _, calls) = stubs.run(&full, &[image], &[]);
        assert_eq!(code, 0);
        assert!(at(&calls, "pacman -Syu --noconfirm") < at(&calls, "flatpak update -y --noninteractive"));
        assert!(
            calls.contains("curl -fsSL --proto =https --proto-redir =https -o")
                && calls.contains("woof --import-appimage")
                && calls.contains("--replaces abc")
                && calls.contains("Foo_Bar.AppImage")
        );
        // A download that does not match the SHA-1 is not imported
        let (code, out, calls) = stubs.run(&full, &[image], &[("BODY", "tampered")]);
        assert!(code == 1 && out.contains("Could not update Foo/Bar") && !calls.contains("--import-appimage"));
        // Nothing after a failed system upgrade: no cleanup, no AUR
        let (code, _, calls) = stubs.run(&full, &[image], &[("FAIL_PACMAN", "1")]);
        assert_eq!((code, calls.as_str()), (1, "pkexec howlstore-root upgrade\npacman -Syu --noconfirm\n"));
        let (only_apps, names) = update_script(&UpdatePlan { flatpak: true, ..Default::default() });
        assert_eq!(names, ["Flatpak apps"]);
        assert!(!only_apps.contains("pacman") && !only_apps.contains("paru"));
        assert_eq!(stubs.run(&only_apps, &[], &[]).2, "flatpak update -y --noninteractive\n");
        // The password prompt was cancelled: nothing ran, so nothing else is updated
        stubs.stub("pkexec", "echo \"pkexec ${1##*/} $2\" >> \"$LOG\"; exit 126\n");
        let (code, _, calls) = stubs.run(&full, &[image], &[]);
        assert_eq!((code, calls.as_str()), (1, "pkexec howlstore-root upgrade\n"));
    }

    #[test]
    fn root_step_asks_once_trims_cache_and_lists_services() {
        let stubs = Stubs::new();
        let (script, _) = update_script(&UpdatePlan { system: true, ..Default::default() });
        let (code, out, calls) = stubs.run(&script, &[], &[]);
        assert!(code == 0 && out.contains("==> Cache and services") && out.contains("2 packages removed"));
        assert_eq!(calls.matches("pkexec").count(), 1); // The password is asked once
        assert!(
            at(&calls, "pacman -Syu") < at(&calls, "paccache -rk3\n")
                && calls.contains("paccache -ruk0\n")
                && at(&calls, "paccache -rk3") < at(&calls, "checkservices")
        );
        // Listing only, display managers ignored
        assert!(calls.contains("checkservices -F -P -R -i gdm.service") && calls.contains("-i sddm.service") && !calls.contains("systemctl"));
        assert_eq!(parse_services_to_restart(&out), ["dbus-broker.service", "bluetooth.service"]);
    }

    #[test]
    fn store_updates_itself_last_from_its_own_archives_only() {
        let stubs = Stubs::new();
        let url = "https://github.com/LaskyWolf/howlstore/archive/refs/tags/v9.9.9.tar.gz";
        let (with_self, names) =
            update_script(&UpdatePlan { system: true, flatpak: true, app_images: true, self_url: Some(url.into()), family: Family::Arch });
        assert_eq!(&names[names.len() - 2..], ["Orphan packages", "HowlStore"]);
        assert!(at(&with_self, "==> HowlStore") > at(&with_self, "==> Orphan packages"));
        let (_, names) =
            update_script(&UpdatePlan { flatpak: true, self_url: Some("https://evil.example/x'; rm -rf ~; '.tar.gz".into()), ..Default::default() });
        assert_eq!(names, ["Flatpak apps"]); // Any other address is ignored
        stubs.stub("tar", "echo \"tar $*\" >> \"$LOG\"; : > \"$3/PKGBUILD\"\n");
        // No package was published for the release (curl fails with 22 on a 404): it is built here
        stubs.stub("curl", "echo \"curl $*\" >> \"$LOG\"; case $4 in */releases/download/*) exit 22;; esac; exit 0\n");
        // Package files carry the .PKGINFO the helper's install-self reads
        stubs.stub("makepkg", "echo \"makepkg $*\" >> \"$LOG\"; d=$(mktemp -d); echo 'pkgname = howlstore' > \"$d/.PKGINFO\"; bsdtar -cf howlstore-9.9.9-1-x86_64.pkg.tar.zst -C \"$d\" .PKGINFO\n");
        let only_self = update_script(&UpdatePlan { self_url: Some(url.into()), ..Default::default() }).0;
        let (code, _, calls) = stubs.run(&only_self, &[], &[]);
        assert!(
            code == 0
                && calls.contains(&format!("curl -fsSL {url}"))
                && calls.contains("makepkg -sf --noconfirm")
                && calls.contains("pkexec howlstore-root install-self")
        );
        assert!(at(&calls, "makepkg") < at(&calls, "pacman -U --noconfirm") && calls.contains("howlstore-9.9.9-1-x86_64.pkg.tar.zst"));
        // The release's built package, when its checksum matches: no build
        stubs.stub(
            "curl",
            "echo \"curl $*\" >> \"$LOG\"; case $4 in *.sha256) cd \"${3%/*}\" && sha256sum howlstore-x86_64.pkg.tar.zst > \"$3\";; *) d=$(mktemp -d); echo 'pkgname = howlstore' > \"$d/.PKGINFO\"; bsdtar -cf \"$3\" -C \"$d\" .PKGINFO;; esac\n",
        );
        let (code, _, calls) = stubs.run(&only_self, &[], &[]);
        assert!(code == 0 && !calls.contains("makepkg") && calls.contains("/releases/download/v9.9.9/howlstore-x86_64.pkg.tar.zst"));
        assert!(calls.contains("pacman -U --noconfirm --ask 4 -- ") && calls.contains("/howlstore-x86_64.pkg.tar.zst\n"));
        // A wrong checksum stops the update: no build, no install
        stubs.stub("curl", "echo \"curl $*\" >> \"$LOG\"; case $4 in *.sha256) echo '0000  howlstore-x86_64.pkg.tar.zst' > \"$3\";; *) echo built > \"$3\";; esac; [ -n \"$3\" ]\n");
        let (code, out, calls) = stubs.run(&only_self, &[], &[]);
        assert!(code == 1 && out.contains("does not match its checksum") && !calls.contains("makepkg") && !calls.contains("pacman -U"));
        // A failed build installs nothing
        stubs.stub("curl", "echo \"curl $*\" >> \"$LOG\"; case $4 in */releases/download/*) exit 22;; esac; exit 0\n");
        stubs.stub("makepkg", "echo \"makepkg $*\" >> \"$LOG\"; exit 1\n");
        let (code, _, calls) = stubs.run(&only_self, &[], &[]);
        assert!(code == 1 && !calls.contains("pacman -U"));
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

}
