//! What is installed: Flatpaks, imported AppImages and one row per application in the menu, named after its package
//! when a pacman package owns the launcher.

use crate::update_check::Sources;
use howlstore_core::appimage_import::{imported_app_images, update_source};
use howlstore_core::catalog::App;
use howlstore_core::distro::Family;
use howlstore_core::launchers::{launcher_program, scan_launchers, Launcher};
use regex::Regex;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

#[derive(Debug, Default)]
pub struct Installed {
    /// Sorted by name
    pub apps: Vec<App>,
    /// Packages from the repositories (pacman -Qqn), so the store knows which catalogue entries are installed.
    pub native: HashSet<String>,
    pub problems: Vec<String>,
}

/// Where launchers live: the XDG application folders plus both Flatpak export folders.
pub fn launcher_dirs() -> Vec<PathBuf> {
    let home = crate::paths::home();
    let mut dirs = vec![crate::paths::data_home().join("applications")];
    let system = std::env::var("XDG_DATA_DIRS").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.extend(system.split(':').map(|d| Path::new(d).join("applications")));
    for flatpak in [PathBuf::from("/var/lib/flatpak/exports/share/applications"), home.join(".local/share/flatpak/exports/share/applications")] {
        if !dirs.contains(&flatpak) {
            dirs.push(flatpak);
        }
    }
    dirs
}

fn icon_or(launcher: &Launcher, fallback: &str) -> String {
    if launcher.icon.is_empty() {
        fallback.into()
    } else {
        launcher.icon.clone()
    }
}

fn valid_name(id: &str) -> bool {
    howlstore_core::packages::valid_package_name(id)
}

static OWNED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(.+) is owned by (\S+) (\S+)$").unwrap());

/// Which package owns each launcher file, as (package, version).
type Owners = HashMap<String, (String, String)>;

/// Foreign (AUR or local) packages with their versions.
type Foreign = BTreeMap<String, String>;

/// pacman: repository packages, foreign (AUR or local) packages, and the owner of each launcher in one call.
fn pacman_packages(sources: &dyn Sources, files: &[&str], problems: &mut Vec<String>) -> (HashSet<String>, Foreign, Owners) {
    let native = sources.run("pacman", &["-Qqn"]);
    let native = if native.ok() { native.stdout.lines().map(str::to_string).collect() } else { HashSet::new() };
    let foreign_out = sources.run("pacman", &["-Qm"]);
    if !foreign_out.ok() && !foreign_out.stderr.trim().is_empty() {
        problems.push(format!("Cannot list foreign Arch packages: {}", foreign_out.stderr.trim()));
    }
    let foreign = foreign_out.stdout.lines().filter_map(|l| l.trim().split_once(' ')).map(|(n, v)| (n.to_string(), v.to_string())).collect();
    // Files no package owns make pacman print an error, which is fine
    let mut owners = Owners::new();
    if !files.is_empty() {
        let args: Vec<&str> = std::iter::once("-Qo").chain(files.iter().copied()).collect();
        for line in sources.run("pacman", &args).stdout.lines() {
            if let Some(c) = OWNED.captures(line.trim()) {
                owners.insert(c[1].into(), (c[2].into(), c[3].into()));
            }
        }
    }
    (native, foreign, owners)
}

/// rpm: installed packages and the owner of each launcher. rpm prints one line per file in order; a file two packages
/// own prints two, and then each file is asked on its own.
fn rpm_packages(sources: &dyn Sources, files: &[&str]) -> (HashSet<String>, Owners) {
    let native = sources.run("rpm", &["-qa", "--qf", "%{NAME}\n"]).stdout.lines().map(str::to_string).collect();
    let query = |files: &[&str]| sources.run("rpm", &[&["-qf", "--qf", "%{NAME}\t%{VERSION}-%{RELEASE}\n", "--"], files].concat()).stdout;
    let owner = |line: &str| line.split_once('\t').map(|(n, v)| (n.to_string(), v.to_string()));
    let mut owners = Owners::new();
    if files.is_empty() {
        return (native, owners);
    }
    let all = query(files);
    let lines: Vec<&str> = all.lines().collect();
    if lines.len() == files.len() {
        for (file, line) in files.iter().zip(lines) {
            if let Some(found) = owner(line) {
                owners.insert(file.to_string(), found);
            }
        }
    } else {
        for file in files {
            if let Some(found) = query(&[file]).lines().next().and_then(owner) {
                owners.insert(file.to_string(), found);
            }
        }
    }
    (native, owners)
}

/// dpkg: installed packages and the owner of each launcher ("pkg:amd64, other: /path"; unowned files go to stderr).
fn deb_packages(sources: &dyn Sources, files: &[&str]) -> (HashSet<String>, Owners) {
    let native = sources.run("dpkg-query", &["-W", "-f", "${Package}\n"]).stdout.lines().map(str::to_string).collect();
    let mut owners = Owners::new();
    if files.is_empty() {
        return (native, owners);
    }
    let mut owner_of = HashMap::new();
    for line in sources.run("dpkg", &[&["-S", "--"], files].concat()).stdout.lines() {
        if let Some((packages, path)) = line.split_once(": ") {
            let first = packages.split(", ").next().unwrap_or_default();
            owner_of.insert(path.trim().to_string(), first.split(':').next().unwrap_or_default().to_string());
        }
    }
    let names: Vec<&str> = owner_of.values().map(String::as_str).collect::<HashSet<_>>().into_iter().collect();
    let versions = crate::update_check::installed_versions(sources, Family::Deb, &names);
    for (path, package) in owner_of {
        let version = versions.get(&package).cloned().unwrap_or_default();
        owners.insert(path, (package, version));
    }
    (native, owners)
}

/// Installed Flatpak apps, one row each.
fn flatpak_apps(sources: &dyn Sources, problems: &mut Vec<String>) -> Vec<App> {
    let flatpaks = sources.run("flatpak", &["list", "--app", "--columns=application,name,version,origin,installation,branch"]);
    if !flatpaks.ok() {
        problems.push(format!("Cannot list installed Flatpaks: {}", flatpaks.stderr.trim()));
        return Vec::new();
    }
    flatpaks.stdout.lines().filter_map(flatpak_app).collect()
}

/// One `flatpak list` line: id, name, version, remote, installation, branch.
fn flatpak_app(line: &str) -> Option<App> {
    let f: Vec<&str> = line.split('\t').collect();
    if f.len() < 6 {
        return None;
    }
    Some(App {
        id: f[0].into(),
        name: f[1].into(),
        version: f[2].into(),
        remote: f[3].into(),
        scope: f[4].into(),
        branch: f[5].into(),
        source: "Flatpak".into(),
        icon: f[0].into(),
        ..Default::default()
    })
}

/// The system's packages: repository packages, foreign packages (Arch only) and the owner of each launcher in `files`.
fn system_packages(sources: &dyn Sources, files: &[&str], family: Family, problems: &mut Vec<String>) -> (HashSet<String>, Foreign, Owners) {
    match family {
        Family::Arch => pacman_packages(sources, files, problems),
        Family::Rpm => {
            let (native, owners) = rpm_packages(sources, files);
            (native, Foreign::new(), owners)
        }
        Family::Deb => {
            let (native, owners) = deb_packages(sources, files);
            (native, Foreign::new(), owners)
        }
        Family::Other => Default::default(),
    }
}

/// Copies a Flatpak launcher's comment, path and icon onto its installed app.
fn describe_flatpak(apps: &mut [App], launcher: &Launcher) {
    for app in apps.iter_mut().filter(|a| a.source == "Flatpak" && a.id == launcher.id) {
        app.summary = launcher.comment.clone();
        app.launcher = launcher.path.clone();
        app.icon = icon_or(launcher, &app.id);
    }
}

/// A launcher no package owns: an AppImage or something installed by hand.
fn loose_app(launcher: &Launcher, home_text: &str) -> App {
    let appimage = launcher.exec.to_lowercase().contains(".appimage");
    let path = if appimage { launcher_program(&launcher.exec) } else { String::new() };
    App {
        id: launcher.id.clone(),
        name: launcher.name.clone(),
        summary: launcher.comment.clone(),
        scope: if launcher.path.starts_with(home_text) { "user" } else { "system" }.into(),
        launcher: launcher.path.clone(),
        icon: icon_or(launcher, "application-x-executable"),
        source: if appimage { "AppImage" } else { "Other" }.into(),
        remote: if appimage { update_source(Path::new(&path)) } else { String::new() },
        path,
        ..Default::default()
    }
}

/// One row for a package: a single launcher gives its name and comment, several give the package name.
fn package_app(package: &str, group: &[&Launcher], owners: &Owners, foreign: &Foreign) -> App {
    let first = group[0];
    let single = group.len() == 1;
    App {
        id: package.into(),
        version: owners[&first.path].1.clone(),
        scope: "system".into(),
        source: if foreign.contains_key(package) { "AUR / local" } else { "Arch" }.into(), // "Arch": the system's repositories
        name: if single { first.name.clone() } else { package.into() },
        summary: if single { first.comment.clone() } else { String::new() },
        icon: icon_or(first, "package-x-generic"),
        launcher: first.path.clone(),
        ..Default::default()
    }
}

pub fn load_installed(sources: &dyn Sources, launchers: &[Launcher], data_root: &Path, home: &Path, family: Family) -> Installed {
    let mut problems = Vec::new();
    let mut apps = imported_app_images(data_root);
    apps.extend(flatpak_apps(sources, &mut problems));
    let home_text = home.to_string_lossy();
    let system: Vec<&str> = launchers.iter().filter(|l| !l.flatpak && !l.path.starts_with(&*home_text)).map(|l| l.path.as_str()).collect();
    let (native, foreign, owners) = system_packages(sources, &system, family, &mut problems);
    // Like the menu: one row per application. A package with several launchers gets one row under its own name.
    let mut by_package: BTreeMap<&str, Vec<&Launcher>> = BTreeMap::new();
    for launcher in launchers {
        // A copy of a Flatpak's launcher (e.g. in ~/.local/share/applications) is still that Flatpak
        if launcher.flatpak || apps.iter().any(|a| a.source == "Flatpak" && a.id == launcher.id) {
            describe_flatpak(&mut apps, launcher);
            continue;
        }
        if launcher.id.starts_with("howl-store-") {
            continue; // Our own AppImage launchers; the imported list covers them
        }
        match owners.get(&launcher.path) {
            Some((package, _)) => by_package.entry(package.as_str()).or_default().push(launcher),
            None => apps.push(loose_app(launcher, &home_text)),
        }
    }
    apps.extend(by_package.iter().map(|(package, group)| package_app(package, group, &owners, &foreign)));
    // AUR and local packages without a menu entry (libraries, tools, dependencies) still get a row, so they can be found
    // and removed. Repository packages without one do not: there are hundreds.
    let without_launcher = foreign.iter().filter(|(name, _)| !by_package.contains_key(name.as_str()));
    apps.extend(without_launcher.map(|(name, version)| App {
        id: name.clone(),
        version: version.clone(),
        scope: "system".into(),
        source: "AUR / local".into(),
        name: name.clone(),
        icon: "package-x-generic".into(),
        ..Default::default()
    }));
    apps.sort_by_cached_key(|a| a.name.to_lowercase());
    Installed { apps, native, problems }
}

/// Reads the real system.
pub fn load(sources: &dyn Sources, language: &str) -> Installed {
    let dirs = launcher_dirs();
    let refs: Vec<&Path> = dirs.iter().map(PathBuf::as_path).collect();
    load_installed(sources, &scan_launchers(&refs, language), &crate::paths::data_home(), &crate::paths::home(), crate::system::current().family)
}

/// A summary and a website for an app installed outside the catalogue: the package
/// database for Arch and AUR packages, else DuckDuckGo's abstract when it is about this name. `None` when nothing is found.
pub fn about_installed(sources: &dyn Sources, id: &str, name: &str, source: &str, family: Family) -> Option<(String, String)> {
    let packaged = source == "Arch" || source == "AUR / local";
    let from_package = if !packaged {
        None
    } else if family != Family::Arch && valid_name(id) {
        about_rpm_or_deb_package(sources, id, family)
    } else {
        about_pacman_package(sources, id)
    };
    from_package.or_else(|| about_on_the_web(sources, name))
}

/// pacman's description and URL of an installed package.
fn about_pacman_package(sources: &dyn Sources, id: &str) -> Option<(String, String)> {
    let out = sources.run("pacman", &["-Qi", id]);
    let field = |key: &str| out.stdout.lines().find(|l| l.starts_with(key)).and_then(|l| l.split_once(':')).map_or(String::new(), |(_, v)| v.trim().to_string());
    let description = field("Description");
    if out.code != 0 || description.is_empty() || description == "None" {
        return None;
    }
    Some((description, field("URL")))
}

/// rpm's or dpkg's summary and homepage of an installed package: the first output line and the last.
fn about_rpm_or_deb_package(sources: &dyn Sources, id: &str, family: Family) -> Option<(String, String)> {
    let out = match family {
        Family::Rpm => sources.run("rpm", &["-q", "--qf", "%{SUMMARY}\n%{URL}\n", "--", id]),
        Family::Deb => sources.run("dpkg-query", &["-W", "-f", "${Description}\n${Homepage}\n", "--", id]),
        _ => return None,
    };
    let mut lines = out.stdout.lines();
    let (description, url) = (lines.next().unwrap_or_default().trim(), lines.last().unwrap_or_default().trim());
    if out.code != 0 || description.is_empty() {
        return None;
    }
    Some((description.to_string(), if url.starts_with("http") { url.to_string() } else { String::new() }))
}

/// DuckDuckGo's abstract and its address, only when the answer is about this name.
fn about_on_the_web(sources: &dyn Sources, name: &str) -> Option<(String, String)> {
    let url = format!("https://api.duckduckgo.com/?q={}&format=json&no_html=1&skip_disambig=1", crate::aur_remote::encode(name));
    let answer: serde_json::Value = serde_json::from_slice(&sources.get(&url, 0).ok()?).ok()?;
    let (heading, text) = (answer["Heading"].as_str().unwrap_or(""), answer["AbstractText"].as_str().unwrap_or(""));
    let (heading_low, name_low) = (heading.to_lowercase(), name.to_lowercase());
    if text.is_empty() || !(heading_low.contains(&name_low) || name_low.contains(&heading_low)) {
        return None;
    }
    Some((shorten(text, 260), answer["AbstractURL"].as_str().unwrap_or("").to_string()))
}

/// `text` cut after the last whole word within `max` characters, plus "…", when it is longer than that.
fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max).collect();
    format!("{}…", cut.rsplit_once(' ').map_or(cut.as_str(), |(head, _)| head))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::Output;

    struct Fake;

    impl Sources for Fake {
        fn run(&self, program: &str, args: &[&str]) -> Output {
            let stdout = match (program, args.first().copied()) {
                ("flatpak", _) => "org.kde.krita\tKrita\t5.2\tflathub\tsystem\tstable\n",
                ("pacman", Some("-Qqn")) => "dolphin\nkcalc\n",
                ("pacman", Some("-Qm")) => "yay 12-1\nlinux-wallpaperengine-git r627-1\n",
                ("pacman", Some("-Qo")) => {
                    "/usr/share/applications/a.desktop is owned by kdegames 1-1\n/usr/share/applications/b.desktop is owned by kdegames 1-1\n/usr/share/applications/yay.desktop is owned by yay 12-1\n"
                }
                _ => "",
            };
            Output { code: 0, stdout: stdout.into(), stderr: String::new() }
        }
        fn get(&self, _: &str, _: u64) -> Result<Vec<u8>, String> {
            Err("offline".into())
        }
    }

    /// rpm and dpkg answers for two launchers: one owned by a package, one by nobody
    struct Other;

    impl Sources for Other {
        fn run(&self, program: &str, args: &[&str]) -> Output {
            let stdout = match (program, args.first().copied()) {
                ("rpm", Some("-qa")) => "gimp\nbash\n",
                ("rpm", Some("-qf")) => "gimp\t3.0.4-1.fc41\nfile /usr/share/applications/mine.desktop is not owned by any package\n",
                ("dpkg-query", Some("-W")) if args.contains(&"${Package}\n") => "gimp\nbash\n",
                ("dpkg-query", Some("-W")) => "gimp\t3.0.4-1\n",
                ("dpkg", Some("-S")) => "gimp:amd64: /usr/share/applications/gimp.desktop\n",
                _ => "",
            };
            Output { code: 0, stdout: stdout.into(), stderr: String::new() }
        }
        fn get(&self, _: &str, _: u64) -> Result<Vec<u8>, String> {
            Err("offline".into())
        }
    }

    #[test]
    fn fedora_and_debian_owners() {
        let files = ["/usr/share/applications/gimp.desktop", "/usr/share/applications/mine.desktop"];
        let (native, owners) = rpm_packages(&Other, &files);
        assert!(native.contains("gimp"));
        assert_eq!(owners.get(files[0]), Some(&("gimp".to_string(), "3.0.4-1.fc41".to_string())));
        assert!(!owners.contains_key(files[1]), "not owned by any package");
        let (native, owners) = deb_packages(&Other, &files);
        assert!(native.contains("bash"));
        assert_eq!(owners.get(files[0]), Some(&("gimp".to_string(), "3.0.4-1".to_string())));
        assert_eq!(owners.len(), 1);
    }

    struct About(&'static str, &'static str);

    impl Sources for About {
        fn run(&self, _: &str, args: &[&str]) -> Output {
            assert_eq!(args, ["-Qi", "foo"]);
            Output { code: if self.0.is_empty() { 1 } else { 0 }, stdout: self.0.into(), stderr: String::new() }
        }
        fn get(&self, url: &str, _: u64) -> Result<Vec<u8>, String> {
            assert!(url.contains("q=Foo%20Bar&"), "{url}");
            Ok(self.1.as_bytes().to_vec())
        }
    }

    #[test]
    fn about_installed_asks_pacman_then_the_web() {
        let pacman = "Name            : foo\nDescription     : A foo tool\nURL             : https://foo.org\n";
        assert_eq!(about_installed(&About(pacman, ""), "foo", "Foo Bar", "Arch", Family::Arch), Some(("A foo tool".into(), "https://foo.org".into())));
        let web = r#"{"Heading":"Foo Bar","AbstractText":"Foo Bar is a game.","AbstractURL":"https://en.wikipedia.org/wiki/Foo"}"#;
        assert_eq!(
            about_installed(&About("", web), "foo", "Foo Bar", "Arch", Family::Arch),
            Some(("Foo Bar is a game.".into(), "https://en.wikipedia.org/wiki/Foo".into()))
        );
        let other = r#"{"Heading":"Baz","AbstractText":"Baz is a city."}"#;
        assert_eq!(about_installed(&About("", other), "foo", "Foo Bar", "Other", Family::Arch), None);
        let long = format!(r#"{{"Heading":"Foo Bar","AbstractText":"{}"}}"#, "word ".repeat(80));
        let (summary, _) = about_installed(&About("", Box::leak(long.into_boxed_str())), "foo", "Foo Bar", "Other", Family::Arch).unwrap();
        assert!(summary.ends_with("word…") && summary.chars().count() <= 261, "{summary}");
    }

    /// rpm and dpkg describe gimp; flatpak fails
    struct Described;

    impl Sources for Described {
        fn run(&self, program: &str, _: &[&str]) -> Output {
            let (code, stdout) = match program {
                "rpm" => (0, "GNU Image Manipulation Program\nhttps://gimp.org\n"),
                "dpkg-query" => (0, "GNU Image Manipulation Program\nnot an address\n"),
                _ => (1, ""),
            };
            Output { code, stdout: stdout.into(), stderr: "down".into() }
        }
        fn get(&self, _: &str, _: u64) -> Result<Vec<u8>, String> {
            Err("offline".into())
        }
    }

    #[test]
    fn about_installed_asks_rpm_or_dpkg_elsewhere() {
        let gimp = "GNU Image Manipulation Program".to_string();
        assert_eq!(about_installed(&Described, "gimp", "GIMP", "Arch", Family::Rpm), Some((gimp.clone(), "https://gimp.org".into())));
        assert_eq!(about_installed(&Described, "gimp", "GIMP", "AUR / local", Family::Deb), Some((gimp, String::new())));
        assert_eq!(about_installed(&Described, "gimp", "GIMP", "Arch", Family::Other), None);
        assert_eq!(about_installed(&Described, "gimp", "GIMP", "Flatpak", Family::Rpm), None, "only packages are looked up");
        let installed = load_installed(&Described, &[], Path::new("/nonexistent"), Path::new("/home/me"), Family::Other);
        assert_eq!(installed.problems, ["Cannot list installed Flatpaks: down"]);
    }

    fn launcher(id: &str, path: &str, exec: &str, flatpak: bool) -> Launcher {
        Launcher { id: id.into(), name: id.to_uppercase(), comment: format!("{id} app"), icon: String::new(), exec: exec.into(), path: path.into(), flatpak }
    }

    #[test]
    fn one_row_per_application() {
        let data = tempfile::tempdir().unwrap();
        let launchers = [
            launcher("org.kde.krita", "/var/lib/flatpak/exports/share/applications/org.kde.krita.desktop", "krita", true),
            launcher("a", "/usr/share/applications/a.desktop", "a", false),
            launcher("b", "/usr/share/applications/b.desktop", "b", false),
            launcher("yay", "/usr/share/applications/yay.desktop", "yay", false),
            launcher("tool", "/home/me/.local/share/applications/tool.desktop", "/home/me/Tool.AppImage --x", false),
            launcher("howl-store-x", "/home/me/.local/share/applications/howl-store-x.desktop", "x", false),
        ];
        let installed = load_installed(&Fake, &launchers, data.path(), Path::new("/home/me"), Family::Arch);
        let rows: Vec<(&str, &str)> = installed.apps.iter().map(|a| (a.id.as_str(), a.source.as_str())).collect();
        assert_eq!(
            rows,
            [("kdegames", "Arch"), ("org.kde.krita", "Flatpak"), ("linux-wallpaperengine-git", "AUR / local"), ("tool", "AppImage"), ("yay", "AUR / local")]
        );
        assert_eq!(installed.apps[2].version, "r627-1"); // No launcher, still listed
        let krita = &installed.apps[1];
        assert_eq!((krita.summary.as_str(), krita.icon.as_str()), ("org.kde.krita app", "org.kde.krita"));
        assert_eq!((installed.apps[0].name.as_str(), installed.apps[0].version.as_str()), ("kdegames", "1-1")); // Two launchers: the package name
        assert_eq!((installed.apps[3].path.as_str(), installed.apps[3].scope.as_str()), ("/home/me/Tool.AppImage", "user"));
        assert!(installed.native.contains("kcalc") && installed.problems.is_empty());
    }

    #[test]
    fn user_copy_of_a_flatpak_launcher_is_the_flatpak() {
        let data = tempfile::tempdir().unwrap();
        let copy = "/home/me/.local/share/applications/org.kde.krita.desktop";
        let installed = load_installed(&Fake, &[launcher("org.kde.krita", copy, "flatpak run org.kde.krita", false)], data.path(), Path::new("/home/me"), Family::Arch);
        let rows: Vec<(&str, &str, &str)> = installed.apps.iter().filter(|a| a.source == "Flatpak").map(|a| (a.id.as_str(), a.source.as_str(), a.launcher.as_str())).collect();
        assert_eq!(rows, [("org.kde.krita", "Flatpak", copy)]);
    }
}
