//! Pending updates of every source, checked side by side: Arch repositories, the AUR, Flatpak, imported AppImages and
//! HowlStore itself.

use crate::command::{self, Output};
use crate::http;
use howlstore_core::appimage::{self, UpdateInfo};
use howlstore_core::distro::{Distro, Family, Manager};
use howlstore_core::updates::{parse_arch_updates, parse_required_by, update_together, parse_flatpak_updates, parse_pkcon, parse_self_update, release_package, srcinfo_git_source, vcs_commit, UpdateEntry};
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime};

const SLOW: Duration = Duration::from_secs(120);

/// An imported AppImage to compare with its publisher's newest file.
#[derive(Debug, Clone)]
pub struct InstalledImage {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
}

/// The updates that were found, and the sources that could not be checked.
#[derive(Debug, Default)]
pub struct Found {
    pub entries: Vec<UpdateEntry>,
    pub problems: Vec<String>,
}

/// What the checks read from the outside world; tests replace it.
pub trait Sources: Sync {
    fn run(&self, program: &str, args: &[&str]) -> Output;
    fn get(&self, url: &str, first_bytes: u64) -> Result<Vec<u8>, String>;
}

pub struct System;

impl Sources for System {
    fn run(&self, program: &str, args: &[&str]) -> Output {
        command::run(program, args, SLOW)
    }
    fn get(&self, url: &str, first_bytes: u64) -> Result<Vec<u8>, String> {
        if url.starts_with("https://api.github.com/") {
            return http::github_api(&crate::paths::cache(), url);
        }
        http::get(url, first_bytes)
    }
}

/// The repository packages to update together with `target` (see `update_together`), `target` first. Refreshes
/// checkupdates' own copy of the package databases first, so the choice is made on the versions about to be installed;
/// the system's databases stay as they are until the update itself.
pub fn arch_update_set(sources: &dyn Sources, target: &str) -> Result<Vec<String>, String> {
    let out = sources.run("checkupdates", &[]);
    let pending: HashSet<String> = match out.code {
        0 => parse_arch_updates(&out.stdout, "Arch").into_iter().map(|e| e.id).collect(),
        2 => HashSet::new(),
        _ => return Err(format!("Cannot check the repositories: {}", out.stderr.trim())),
    };
    if !pending.contains(target) {
        return Err(format!("{target} has no update waiting any more. Check for updates again."));
    }
    let mut names: Vec<&str> = pending.iter().map(String::as_str).collect();
    names.sort();
    let required_by = parse_required_by(&sources.run("pacman", &[&["-Qi"], names.as_slice()].concat()).stdout);
    let db = checkupdates_db();
    update_together(target, &pending, &required_by, |targets| {
        let mut args = vec!["-Sp", "--needed", "--dbpath", &db, "--print-format", "%n", "--"];
        args.extend(targets.iter().map(String::as_str));
        let out = sources.run("pacman", &args);
        if out.ok() {
            Ok(out.stdout.lines().map(str::to_string).collect())
        } else {
            Err(format!("pacman cannot plan the update: {}", out.stderr.trim()))
        }
    })
}

/// Where checkupdates keeps its copy of the databases: $CHECKUPDATES_DB, else checkup-db-<uid> in $TMPDIR or /tmp.
fn checkupdates_db() -> String {
    use std::os::unix::fs::MetadataExt;
    std::env::var("CHECKUPDATES_DB").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| {
        let tmp = std::env::var("TMPDIR").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| "/tmp".into());
        let uid = std::fs::metadata("/proc/self").map_or(0, |m| m.uid());
        format!("{}/checkup-db-{uid}", tmp.trim_end_matches('/'))
    })
}

/// `flatpak_versions`: installed Flatpak app id -> version, shown as "from". `current`: the running store's version.
pub fn check_all(sources: &dyn Sources, flatpak_versions: &HashMap<String, String>, images: &[InstalledImage], current: &str, distro: &Distro) -> Found {
    thread::scope(|scope| {
        let store = scope.spawn(|| store_update(sources, current, distro));
        let arch = scope.spawn(|| system_updates(sources, distro));
        let aur = scope.spawn(|| aur_updates(sources, distro));
        let flatpak = scope.spawn(|| flatpak_updates(sources, flatpak_versions));
        let images = scope.spawn(|| check_app_images(sources, images));
        let mut found = Found::default();
        found.entries.extend(store.join().unwrap_or_default());
        match arch.join().unwrap_or_else(|_| Err("A check stopped unexpectedly".into())) {
            Ok(entries) => found.entries.extend(entries),
            Err(problem) => found.problems.push(problem),
        }
        let (entries, problems) = flatpak.join().unwrap_or_else(|_| (Vec::new(), vec!["A check stopped unexpectedly".into()]));
        found.entries.extend(entries);
        found.problems.extend(problems);
        found.entries.extend(aur.join().unwrap_or_default());
        let images = images.join().unwrap_or_default();
        found.entries.extend(images.entries);
        found.problems.extend(images.problems);
        found
    })
}

/// A newer release of the store itself. The store updates itself with the package built for this system, which the
/// system's package manager installs.
fn store_update(sources: &dyn Sources, current: &str, distro: &Distro) -> Vec<UpdateEntry> {
    if distro.manager == Manager::None || release_package(distro.family).is_none() {
        return Vec::new();
    }
    // Offline or rate limited: no entry, nothing to report
    let json = sources.get("https://api.github.com/repos/LaskyWolf/howlstore/releases/latest", 0).unwrap_or_default();
    // Installed as the old woofstore package (the bridge old WoofStore updaters install): the latest release counts as
    // newer, and its update swaps the package for howlstore
    let bridge = distro.manager == Manager::Pacman && sources.run("pacman", &["-Q", "woofstore"]).code == 0;
    let entry = parse_self_update(&String::from_utf8_lossy(&json), if bridge { "0" } else { current });
    entry.map(|e| if bridge { UpdateEntry { from: format!("{current} (WoofStore)"), ..e } } else { e }).into_iter().collect()
}

/// The system's repository packages, from PackageKit or checkupdates. Exit codes: checkupdates 2 means "nothing to
/// update"; a missing tool (-1) is skipped.
fn system_updates(sources: &dyn Sources, distro: &Distro) -> Result<Vec<UpdateEntry>, String> {
    match distro.manager {
        Manager::PackageKit => return packagekit_updates(sources, distro.family),
        Manager::Pacman => {}
        Manager::None => return Ok(Vec::new()),
    }
    let out = sources.run("checkupdates", &[]);
    match out.code {
        0 => Ok(parse_arch_updates(&out.stdout, "Arch")),
        2 | -1 => Ok(Vec::new()),
        _ => Err(format!("Arch packages: {}", out.stderr.trim())),
    }
}

/// AUR packages, on Arch only. paru exits with 1 when there is nothing to update, so a failure counts as nothing.
fn aur_updates(sources: &dyn Sources, distro: &Distro) -> Vec<UpdateEntry> {
    if distro.manager != Manager::Pacman {
        return Vec::new();
    }
    let out = sources.run("paru", &["-Qua"]);
    let mut found = if out.ok() { parse_arch_updates(&out.stdout, "AUR") } else { Vec::new() };
    found.extend(devel_updates(sources).into_iter().filter(|d| !out.stdout.lines().any(|l| l.split(' ').next() == Some(d.id.as_str()))));
    found
}

/// Installed development (-git) packages whose project has commits newer than the one they were built from. Their
/// AUR version is only the maintainer's last snapshot, so it says nothing; and `paru --devel` only knows packages it
/// installed itself. Asks each project with `git ls-remote`, which reads and changes nothing.
pub fn devel_updates(sources: &dyn Sources) -> Vec<UpdateEntry> {
    let foreign = sources.run("pacman", &["-Qm"]).stdout;
    let packages: Vec<(&str, &str)> = foreign.lines().filter_map(|l| l.split_once(' ')).filter(|(name, _)| name.ends_with("-git")).collect();
    // ponytail: one thread per package; a pool if someone has hundreds of -git packages
    thread::scope(|scope| {
        let checks: Vec<_> = packages.iter().map(|&(name, version)| scope.spawn(move || devel_update(sources, name, version))).collect();
        checks.into_iter().filter_map(|c| c.join().ok().flatten()).collect()
    })
}

fn devel_update(sources: &dyn Sources, name: &str, version: &str) -> Option<UpdateEntry> {
    let built = vcs_commit(version)?;
    let srcinfo = sources.get(&format!("https://aur.archlinux.org/cgit/aur.git/plain/.SRCINFO?h={name}"), 0).ok()?;
    let (url, reference) = srcinfo_git_source(&String::from_utf8_lossy(&srcinfo))?;
    // No password prompt for a project that went private or moved: it just counts as unknown
    let out = sources.run("env", &["GIT_TERMINAL_PROMPT=0", "git", "ls-remote", "--", &url, &reference]);
    let newest = out.stdout.split_whitespace().next().filter(|_| out.ok())?;
    (!newest.starts_with(built)).then(|| UpdateEntry {
        id: name.into(),
        name: name.into(),
        from: version.into(),
        to: format!("newer commit {}", &newest[..newest.len().min(8)]),
        source: "AUR".into(),
        ..Default::default()
    })
}

/// Flatpak apps, one source (remote) at a time: a source that cannot be reached is named in a problem and the others are
/// still checked. Flatpak missing (-1) is skipped.
fn flatpak_updates(sources: &dyn Sources, flatpak_versions: &HashMap<String, String>) -> (Vec<UpdateEntry>, Vec<String>) {
    let out = sources.run("flatpak", &["remotes", "--columns=name,title,options"]);
    match out.code {
        0 => {}
        -1 => return (Vec::new(), Vec::new()),
        _ => return (Vec::new(), vec![format!("Flatpak: {}", out.stderr.trim())]),
    }
    let remotes: Vec<(&str, &str, &str)> = out
        .stdout
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            let options = *f.get(2)?;
            let installation = if options.contains("user") { "--user" } else { "--system" };
            (!options.contains("disabled")).then_some((f[0], f[1], installation))
        })
        .collect();
    let answers: Vec<_> = thread::scope(|scope| {
        let asks: Vec<_> = remotes
            .iter()
            .map(|&(name, _, installation)| {
                scope.spawn(move || sources.run("flatpak", &["remote-ls", installation, "--updates", "--columns=application,name,version,branch", name]))
            })
            .collect();
        asks.into_iter().map(|a| a.join().unwrap_or(Output { code: 1, stdout: String::new(), stderr: "stopped unexpectedly".into() })).collect()
    });
    let (mut entries, mut problems) = (Vec::new(), Vec::new());
    for (&(name, title, _), answer) in remotes.iter().zip(answers) {
        if answer.ok() {
            entries.extend(parse_flatpak_updates(&answer.stdout, flatpak_versions));
            continue;
        }
        let shown = if title.is_empty() || title == name { name.to_string() } else { format!("{title} ({name})") };
        let why = answer.stderr.trim().trim_start_matches("error: ");
        problems.push(format!("The Flatpak source {shown} cannot be reached, so its apps are not checked: {why}"));
    }
    // The same app from two sources or installations is one update
    let mut seen = HashSet::new();
    entries.retain(|e: &UpdateEntry| seen.insert(e.id.clone()));
    (entries, problems)
}

/// Where the tray keeps its last check, so the store can show it without checking again. AppImages are not in it.
pub fn saved_path() -> PathBuf {
    crate::paths::cache().join("updates-found.json")
}

/// Files whose time changes when packages are installed, updated or removed: pacman's database and Flatpak's marker.
pub fn package_markers() -> Vec<PathBuf> {
    vec!["/var/lib/pacman/local".into(), "/var/lib/flatpak/.changed".into(), crate::paths::data_home().join("flatpak/.changed")]
}

pub fn save_found(path: &Path, entries: &[UpdateEntry]) -> io::Result<()> {
    let list: Vec<_> =
        entries.iter().map(|e| serde_json::json!({ "id": e.id, "name": e.name, "from": e.from, "to": e.to, "source": e.source, "url": e.url, "sha1": e.sha1 })).collect();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // A store that opens meanwhile reads the old file or the new one, never half of one
    let partial = path.with_extension("partial");
    std::fs::write(&partial, serde_json::Value::from(list).to_string())?;
    std::fs::rename(&partial, path)
}

/// The saved list and when it was written, while it is still true: no package changed since (`markers`) and it is
/// younger than `max_age`.
pub fn read_found(path: &Path, markers: &[PathBuf], max_age: Duration) -> Option<(Vec<UpdateEntry>, SystemTime)> {
    let written = std::fs::metadata(path).and_then(|m| m.modified()).ok()?;
    if written.elapsed().map_or(true, |age| age > max_age) {
        return None;
    }
    if markers.iter().filter_map(|m| std::fs::metadata(m).and_then(|m| m.modified()).ok()).any(|changed| changed > written) {
        return None;
    }
    let list: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    let field = |v: &serde_json::Value, key: &str| v[key].as_str().unwrap_or_default().to_string();
    let entries = list
        .iter()
        .map(|v| UpdateEntry {
            id: field(v, "id"),
            name: field(v, "name"),
            from: field(v, "from"),
            to: field(v, "to"),
            source: field(v, "source"),
            url: field(v, "url"),
            sha1: field(v, "sha1"),
        })
        .collect();
    Some((entries, written))
}

/// System packages with updates, from PackageKit; the installed versions come from rpm or dpkg, which pkcon does not
/// print. Exit code 5 means there is nothing to update.
fn packagekit_updates(sources: &dyn Sources, family: Family) -> Result<Vec<UpdateEntry>, String> {
    let out = sources.run("pkcon", &["get-updates", "--plain"]);
    if out.code == 5 {
        return Ok(Vec::new());
    }
    if !out.ok() {
        return Err(format!("System packages: {}", out.stderr.trim()));
    }
    let found = parse_pkcon(&out.stdout);
    let names: Vec<&str> = found.iter().map(|p| p.name.as_str()).collect();
    let installed = installed_versions(sources, family, &names);
    Ok(found
        .iter()
        .map(|p| UpdateEntry {
            id: p.name.clone(),
            name: p.name.clone(),
            from: installed.get(&p.name).cloned().unwrap_or_default(),
            to: p.version.clone(),
            source: "Arch".into(), // The key every page uses for the system's repository packages
            ..Default::default()
        })
        .collect())
}

/// Installed version of each package in `names`, asked of rpm or dpkg in one call.
pub fn installed_versions(sources: &dyn Sources, family: Family, names: &[&str]) -> HashMap<String, String> {
    if names.is_empty() {
        return HashMap::new();
    }
    let out = match family {
        Family::Rpm => sources.run("rpm", &[&["-q", "--qf", "%{NAME}\t%{EVR}\n", "--"], names].concat()),
        Family::Deb => sources.run("dpkg-query", &[&["-W", "-f", "${Package}\t${Version}\n", "--"], names].concat()),
        _ => return HashMap::new(),
    };
    out.stdout.lines().filter_map(|l| l.split_once('\t')).map(|(n, v)| (n.to_string(), v.to_string())).collect()
}

fn sha1_of(path: &std::path::Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha1::new();
    io::copy(&mut file, &mut hasher)?;
    Ok(hex::encode(hasher.finalize()))
}

/// AppImages that publish update information are compared by checksum with the newest file the publisher lists.
pub fn check_app_images(sources: &dyn Sources, images: &[InstalledImage]) -> Found {
    let results: Vec<Found> = thread::scope(|scope| {
        let handles: Vec<_> = images.iter().map(|image| scope.spawn(move || check_one(sources, image))).collect();
        handles.into_iter().map(|h| h.join().unwrap_or_default()).collect()
    });
    let mut found = Found::default();
    for result in results {
        found.entries.extend(result.entries);
        found.problems.extend(result.problems);
    }
    found
}

fn check_one(sources: &dyn Sources, image: &InstalledImage) -> Found {
    let mut found = Found::default();
    // No update information: nothing to compare
    let Some(info) = appimage::update_info_text(&image.path).and_then(|text| appimage::parse_update_info(&text)) else { return found };
    match newer_image(sources, image, info) {
        Ok(entry) => found.entries.extend(entry),
        Err(problem) => found.problems.push(format!("{}: {problem}", image.name)),
    }
    found
}

/// Where the publisher's newest file is described and downloaded.
struct Newest {
    zsync_url: String,
    /// The download address unless the .zsync header names another file
    guessed_url: String,
    /// Empty when the publisher does not name one
    version: String,
    read_name_from_header: bool,
}

fn newest_of(sources: &dyn Sources, info: UpdateInfo) -> Result<Newest, String> {
    match info {
        // name.AppImage.zsync -> name.AppImage, unless the .zsync file names the real file (nightly builds change it)
        UpdateInfo::Zsync { url } => {
            Ok(Newest { guessed_url: url.trim_end_matches(".zsync").to_string(), zsync_url: url, version: String::new(), read_name_from_header: true })
        }
        UpdateInfo::GitHub { owner, repo, tag, pattern } => newest_on_github(sources, &owner, &repo, &tag, &pattern),
    }
}

/// GitHub names the exact file.
fn newest_on_github(sources: &dyn Sources, owner: &str, repo: &str, tag: &str, pattern: &str) -> Result<Newest, String> {
    let release = if tag == "latest" { "latest".to_string() } else { format!("tags/{tag}") };
    let answer = sources.get(&format!("https://api.github.com/repos/{owner}/{repo}/releases/{release}"), 0);
    let json = String::from_utf8_lossy(answer.as_deref().unwrap_or_default()).into_owned();
    let Some(asset) = appimage::pick_release_asset(&json, pattern) else {
        return Err(answer.err().unwrap_or_else(|| "no matching release file".into()));
    };
    Ok(Newest { zsync_url: asset.zsync_url, guessed_url: asset.url, version: asset.version, read_name_from_header: false })
}

/// The update entry when the publisher's newest file has another checksum than the installed one.
fn newer_image(sources: &dyn Sources, image: &InstalledImage, info: UpdateInfo) -> Result<Option<UpdateEntry>, String> {
    let newest = newest_of(sources, info)?;
    let header = sources.get(&newest.zsync_url, 4096);
    let Some(sha1) = header.as_deref().ok().and_then(appimage::zsync_sha1) else {
        return Err(header.err().unwrap_or_else(|| "no checksum in the update file".into()));
    };
    if sha1 == sha1_of(&image.path).unwrap_or_default() {
        return Ok(None);
    }
    let named = header.as_deref().ok().filter(|_| newest.read_name_from_header).and_then(|h| appimage::zsync_download_url(h, &newest.zsync_url));
    Ok(Some(UpdateEntry {
        id: image.id.clone(),
        name: image.name.clone(),
        from: String::new(),
        to: if newest.version.is_empty() { "newer".into() } else { newest.version },
        source: "AppImage".into(),
        url: named.unwrap_or(newest.guessed_url),
        sha1,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn saved_list_lasts_until_a_package_changes() {
        let dir = tempfile::tempdir().unwrap();
        let (path, marker) = (dir.path().join("found.json"), dir.path().join(".changed"));
        let hour = Duration::from_secs(3600);
        std::fs::write(&marker, "").unwrap();
        std::fs::File::options().write(true).open(&marker).unwrap().set_modified(SystemTime::now() - hour).unwrap();
        let entry = UpdateEntry { id: "linux".into(), name: "linux".into(), from: "1".into(), to: "2".into(), source: "Arch".into(), ..Default::default() };
        save_found(&path, std::slice::from_ref(&entry)).unwrap();
        assert_eq!(read_found(&path, std::slice::from_ref(&marker), hour).map(|(e, _)| e), Some(vec![entry]));
        assert!(read_found(&path, std::slice::from_ref(&marker), Duration::ZERO).is_none(), "too old");
        std::fs::File::options().write(true).open(&marker).unwrap().set_modified(SystemTime::now() + hour).unwrap();
        assert!(read_found(&path, &[marker], hour).is_none(), "a package changed after the check");
    }

    #[derive(Default)]
    struct Fake {
        outputs: HashMap<String, Output>,
        pages: HashMap<String, Vec<u8>>,
        asked: Mutex<Vec<String>>,
    }

    impl Sources for Fake {
        fn run(&self, program: &str, _: &[&str]) -> Output {
            self.outputs.get(program).cloned().unwrap_or(Output { code: -1, stdout: String::new(), stderr: "missing".into() })
        }
        fn get(&self, url: &str, _: u64) -> Result<Vec<u8>, String> {
            self.asked.lock().unwrap().push(url.into());
            self.pages.get(url).cloned().ok_or_else(|| "offline".into())
        }
    }

    fn out(code: i32, stdout: &str, stderr: &str) -> Output {
        Output { code, stdout: stdout.into(), stderr: stderr.into() }
    }

    /// Flathub answers; a source whose site moved does not
    struct Remotes;
    impl Sources for Remotes {
        fn run(&self, _: &str, args: &[&str]) -> Output {
            match args.last().copied() {
                Some("--columns=name,title,options") => out(
                    0,
                    "flathub\tFlathub\tsystem\ndesktop-origin\tGoonCave\tsystem,no-enumerate\nold\tOld\tuser,disabled\nflathub\tFlathub\tuser\n",
                    "",
                ),
                Some("flathub") if args.contains(&"--system") => out(0, "app.zen\tZen\t1.27\tstable\n", ""),
                Some("flathub") => out(0, "app.zen\tZen\t1.27\tstable\norg.rust\t\t\t25.08\n", ""),
                Some(other) => out(1, "", &format!("error: Unable to load summary from remote {other}\n")),
                None => out(1, "", ""),
            }
        }
        fn get(&self, _: &str, _: u64) -> Result<Vec<u8>, String> {
            Err("offline".into())
        }
    }

    #[test]
    fn a_flatpak_source_that_moved_hides_only_its_own_apps() {
        let (entries, problems) = flatpak_updates(&Remotes, &HashMap::new());
        let ids: Vec<&str> = entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["app.zen", "org.rust"], "both installations, one row per app, disabled sources skipped");
        assert_eq!(
            problems,
            ["The Flatpak source GoonCave (desktop-origin) cannot be reached, so its apps are not checked: Unable to load summary from remote desktop-origin"]
        );
    }

    #[test]
    fn every_source_and_its_exit_codes() {
        let mut fake = Fake::default();
        fake.outputs.insert("checkupdates".into(), out(0, "linux 1-1 -> 2-1\n", ""));
        fake.outputs.insert("paru".into(), out(1, "", "")); // Nothing to update
        fake.outputs.insert("flatpak".into(), out(1, "", "remote down\n"));
        fake.pages.insert("https://api.github.com/repos/LaskyWolf/howlstore/releases/latest".into(), br#"{"tag_name":"v9.0.0"}"#.to_vec());
        let found = check_all(&fake, &HashMap::new(), &[], "1.3.0", &arch());
        let names: Vec<_> = found.entries.iter().map(|e| (e.name.as_str(), e.source.as_str())).collect();
        assert_eq!(names, [("HowlStore", "HowlStore"), ("linux", "Arch")]);
        assert_eq!(found.problems, ["Flatpak: remote down"]);
        fake.outputs.insert("checkupdates".into(), out(2, "", "")); // Nothing to update
        fake.outputs.remove("flatpak"); // Not installed: skipped
        let found = check_all(&fake, &HashMap::new(), &[], "9.0.0", &arch());
        assert!(found.entries.is_empty() && found.problems.is_empty());
        // Still the woofstore package: the same version is offered, to swap it for howlstore
        fake.outputs.insert("pacman".into(), out(0, "woofstore 9.0.0-1\n", ""));
        let found = check_all(&fake, &HashMap::new(), &[], "9.0.0", &arch());
        assert_eq!((found.entries[0].from.as_str(), found.entries[0].to.as_str()), ("9.0.0 (WoofStore)", "9.0.0"));
    }

    #[test]
    fn aur_updates_on_arch_only() {
        let mut fake = Fake::default();
        fake.outputs.insert("paru".into(), out(0, "yay 12-1 -> 13-1\n", ""));
        let found = aur_updates(&fake, &arch());
        assert_eq!((found[0].id.as_str(), found[0].source.as_str()), ("yay", "AUR"));
        assert!(aur_updates(&fake, &howlstore_core::distro::detect("ID=fedora\n", true)).is_empty());
    }

    #[test]
    fn development_packages_compare_commits() {
        let mut fake = Fake::default();
        fake.outputs.insert("pacman".into(), out(0, "wall-git r627.b016d7d1-1\nsame-git r1.a0ddce5-1\nyay 12-1\n", ""));
        fake.outputs.insert("env".into(), out(0, "a0ddce586e9ff12e9d31ca6b103f6036cc1b68fe\trefs/heads/main\n", ""));
        for name in ["wall-git", "same-git"] {
            let srcinfo = format!("\tsource = {name}::git+https://github.com/a/{name}.git#branch=main\n");
            fake.pages.insert(format!("https://aur.archlinux.org/cgit/aur.git/plain/.SRCINFO?h={name}"), srcinfo.into_bytes());
        }
        let found = devel_updates(&fake);
        assert_eq!(found.len(), 1, "same-git is built from the newest commit");
        assert_eq!((found[0].id.as_str(), found[0].from.as_str(), found[0].to.as_str()), ("wall-git", "r627.b016d7d1-1", "newer commit a0ddce58"));
    }

    fn arch() -> Distro {
        howlstore_core::distro::detect("ID=arch\n", false)
    }

    #[test]
    fn fedora_asks_packagekit_and_rpm() {
        let mut fake = Fake::default();
        fake.outputs.insert("pkcon".into(), out(0, "Results:\nBug fix      xz-1:5.8.1-4.fc41.x86_64 (updates)\n", ""));
        fake.outputs.insert("rpm".into(), out(0, "xz\t1:5.8.1-3.fc41\n", ""));
        fake.outputs.insert("checkupdates".into(), out(0, "linux 1-1 -> 2-1\n", "")); // Never asked on Fedora
        let fedora = howlstore_core::distro::detect("ID=fedora\n", true);
        let found = check_all(&fake, &HashMap::new(), &[], "1.0.0", &fedora);
        let rows: Vec<_> = found.entries.iter().map(|e| (e.name.as_str(), e.from.as_str(), e.to.as_str())).collect();
        assert_eq!(rows, [("xz", "1:5.8.1-3.fc41", "1:5.8.1-4.fc41")]);
        assert_eq!(fake.asked.lock().unwrap().len(), 1, "the store's own release is asked for");
        let without_packagekit = howlstore_core::distro::detect("ID=fedora\n", false);
        fake.asked.lock().unwrap().clear();
        assert!(check_all(&fake, &HashMap::new(), &[], "1.0.0", &without_packagekit).entries.is_empty());
        assert!(fake.asked.lock().unwrap().is_empty(), "nothing could install the store's package");
        fake.outputs.insert("pkcon".into(), out(5, "There are no updates available at this time.\n", ""));
        assert!(check_all(&fake, &HashMap::new(), &[], "1.0.0", &fedora).entries.is_empty());
    }

    /// An AppImage file whose update information points at `info`.
    fn image_with(dir: &std::path::Path, info: &str) -> InstalledImage {
        // The same minimal ELF the core crate tests use, written here with the update information only
        let mut elf = vec![0u8; 64];
        elf[..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2;
        elf[5] = 1;
        let mut upd = info.as_bytes().to_vec();
        upd.push(0);
        let names = b"\0.shstrtab\0.upd_info\0".to_vec();
        let put = |bytes: &mut [u8], at: usize, value: u64, size: usize| (0..size).for_each(|i| bytes[at + i] = (value >> (8 * i)) as u8);
        let (info_at, names_at) = (64u64, 64 + upd.len() as u64);
        let table_at = names_at + names.len() as u64;
        let mut table = vec![0u8; 192];
        put(&mut table, 64, 1, 4);
        put(&mut table, 64 + 0x18, names_at, 8);
        put(&mut table, 64 + 0x20, names.len() as u64, 8);
        put(&mut table, 128, 11, 4);
        put(&mut table, 128 + 0x18, info_at, 8);
        put(&mut table, 128 + 0x20, upd.len() as u64, 8);
        put(&mut elf, 0x28, table_at, 8);
        put(&mut elf, 0x3A, 64, 2);
        put(&mut elf, 0x3C, 3, 2);
        put(&mut elf, 0x3E, 1, 2);
        let path = dir.join("Eden.AppImage");
        std::fs::write(&path, [elf, upd, names, table].concat()).unwrap();
        InstalledImage { id: "abc".into(), name: "Eden".into(), path }
    }

    #[test]
    fn zsync_appimage_downloads_the_file_the_header_names() {
        let dir = tempfile::tempdir().unwrap();
        let image = image_with(dir.path(), "zsync|https://n.example/latest/Eden.AppImage.zsync");
        let mut fake = Fake::default();
        let header = "zsync: 0.6.2\nURL: Eden-7f1b.AppImage\nSHA-1: 0123456789abcdef0123456789abcdef01234567\n";
        fake.pages.insert("https://n.example/latest/Eden.AppImage.zsync".into(), header.as_bytes().to_vec());
        let found = check_app_images(&fake, std::slice::from_ref(&image));
        assert_eq!(found.entries.len(), 1);
        assert_eq!(found.entries[0].url, "https://n.example/latest/Eden-7f1b.AppImage");
        // The same checksum as the installed file: up to date
        let local = sha1_of(&image.path).unwrap();
        fake.pages.insert("https://n.example/latest/Eden.AppImage.zsync".into(), format!("SHA-1: {local}\n").into_bytes());
        assert!(check_app_images(&fake, &[image]).entries.is_empty());
    }

    #[test]
    fn github_appimage_keeps_the_exact_asset_address() {
        let dir = tempfile::tempdir().unwrap();
        let image = image_with(dir.path(), "gh-releases-zsync|o|r|latest|Eden-*.AppImage.zsync");
        let mut fake = Fake::default();
        fake.pages.insert(
            "https://api.github.com/repos/o/r/releases/latest".into(),
            br#"{"tag_name":"v2","assets":[{"name":"Eden-2.AppImage","browser_download_url":"https://gh/Eden-2.AppImage"},{"name":"Eden-2.AppImage.zsync","browser_download_url":"https://gh/Eden-2.AppImage.zsync"}]}"#.to_vec(),
        );
        fake.pages.insert("https://gh/Eden-2.AppImage.zsync".into(), b"URL: elsewhere.AppImage\nSHA-1: 0123456789abcdef0123456789abcdef01234567\n".to_vec());
        let found = check_app_images(&fake, std::slice::from_ref(&image));
        assert_eq!((found.entries[0].url.as_str(), found.entries[0].to.as_str()), ("https://gh/Eden-2.AppImage", "v2"));
        // No release answer: reported as a problem, not as an update
        fake.pages.clear();
        let found = check_app_images(&fake, &[image]);
        assert!(found.entries.is_empty() && found.problems == ["Eden: offline"]);
    }
}
