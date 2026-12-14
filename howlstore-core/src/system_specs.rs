//! What the Installed and Updates pages show and queue: update rows, the System Update summary, and the operations for
//! updates, removals, orphan packages and service restarts. Operations are JSON objects {"lane", "title", "program",
//! "args", "steps"} in the form the store's queue takes.

use crate::distro::{Distro, Family, Manager};
use crate::jobs::root_args;
use crate::launchers::version_diff;
use crate::news::NewsItem;
use crate::packages::valid_package_name;
use crate::updates::{update_root_steps, update_script, UpdateEntry, UpdatePlan};
use chrono::NaiveDate;
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::LazyLock;

/// A row of the Installed list as the store hands it to QML.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct InstalledApp {
    pub id: String,
    pub name: String,
    pub source: String,
    pub icon: String,
    pub version: String,
    pub launcher: String,
    pub path: String,
}

fn job(lane: &str, title: &str, program: &str, args: Vec<String>, steps: Vec<String>) -> Value {
    json!({ "lane": lane, "title": title, "program": program, "args": args, "steps": steps })
}

/// Rows of the Updates page. Apps: Flatpaks, AppImages, the store, and Arch packages that have a menu entry; everything
/// else is a system package. `action`: "update" (a button of its own; an Arch package may bring others along, see
/// `update_together`, and an AUR package is reviewed before it is built), "system" (only System Update updates it, the
/// button is shown disabled) or "none".
pub fn update_rows(entries: &[UpdateEntry], installed: &[InstalledApp], family: Family) -> Vec<Value> {
    let mut rows: Vec<Value> = entries.iter().map(|entry| update_row(entry, installed, family)).collect();
    rows.sort_by_key(|row| row["group"] != "Apps"); // Stable: each group keeps the order of the check
    rows
}

fn update_row(entry: &UpdateEntry, installed: &[InstalledApp], family: Family) -> Value {
    // Flatpaks, AppImages and the store itself are updated by the store, one by one
    let own = matches!(entry.source.as_str(), "Flatpak" | "AppImage" | "HowlStore");
    let package = menu_package(entry, installed);
    json!({
        "id": entry.id, "source": entry.source,
        "group": if own || package.is_some() { "Apps" } else { "System packages" },
        "name": package.map_or(entry.name.as_str(), |p| p.name.as_str()),
        "icon": row_icon(entry, package, installed),
        "version": row_version(entry),
        "action": row_action(entry, own, package.is_some(), family),
    })
}

/// The installed Arch or AUR package of an update that has a menu entry, which makes it an app.
fn menu_package<'a>(entry: &UpdateEntry, installed: &'a [InstalledApp]) -> Option<&'a InstalledApp> {
    if entry.source == "Flatpak" {
        return None;
    }
    installed.iter().find(|a| a.id == entry.id && (a.source == "Arch" || a.source == "AUR / local"))
}

fn row_icon(entry: &UpdateEntry, package: Option<&InstalledApp>, installed: &[InstalledApp]) -> String {
    let installed_icon = || installed.iter().find(|a| a.id == entry.id && !a.icon.is_empty()).map(|a| a.icon.clone());
    match entry.source.as_str() {
        "HowlStore" => "io.github.laskywolf.HowlStore".to_string(),
        "Flatpak" => installed_icon().unwrap_or_else(|| entry.id.clone()),
        "AppImage" => installed_icon().unwrap_or_else(|| "application-x-executable".into()),
        _ => package.map(|p| p.icon.clone()).filter(|i| !i.is_empty()).unwrap_or_else(|| "package-x-generic".into()),
    }
}

/// "Version 2.0" when the installed version is unknown, else both versions with what changed marked.
fn row_version(entry: &UpdateEntry) -> String {
    if entry.from.is_empty() {
        return format!("Version {}", entry.to);
    }
    let (from, to) = version_diff(&entry.from, &entry.to);
    format!("{from}&nbsp;&nbsp;→&nbsp;&nbsp;{to}")
}

/// See [`update_rows`]: on Arch a repository or AUR package updates on its own; elsewhere PackageKit updates everything
/// at once.
fn row_action(entry: &UpdateEntry, own: bool, app_package: bool, family: Family) -> &'static str {
    if own || (family == Family::Arch && matches!(entry.source.as_str(), "Arch" | "AUR")) {
        "update"
    } else if app_package {
        "system"
    } else {
        "none"
    }
}

/// Important news (manual interventions) published since the last System Update, or in the last 14 days when there was
/// none: at most three "• Source: Title" lines.
pub fn news_since(news: &[NewsItem], last_update: Option<NaiveDate>, today: NaiveDate) -> Vec<String> {
    let from = last_update.unwrap_or(today - chrono::Days::new(14));
    news.iter()
        .filter(|item| item.important && item.date.is_some_and(|d| d.date_naive() >= from))
        .take(3)
        .map(|item| format!("• {}: {}", item.source, item.title))
        .collect()
}

/// The text of the System Update confirmation.
pub fn system_update_text(entries: &[UpdateEntry], headlines: &[String], manager: Manager) -> String {
    let mut lines = vec![system_line(entries, manager)];
    lines.extend(counted_lines(entries));
    if let Some(store) = entries.iter().find(|e| e.source == "HowlStore") {
        lines.push(format!("• HowlStore {} from GitHub, last: it is built and installed after everything else, then the store restarts", store.to));
    }
    if manager == Manager::Pacman {
        lines.push("• Afterwards: old cached packages are removed (three versions of each stay), services running old files are offered for a restart, and orphan packages are listed, never removed without asking".into());
    }
    format!(
        "This updates:\n{}{}\n\nThe system comes first. You will be asked for your password, and if the system upgrade fails nothing else is updated. The update keeps running if you close HowlStore.",
        lines.join("\n"),
        news_text(headlines)
    )
}

fn count(entries: &[UpdateEntry], source: &str) -> usize {
    entries.iter().filter(|e| e.source == source).count()
}

/// "1 Flatpak app", "2 Flatpak apps".
fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

fn system_line(entries: &[UpdateEntry], manager: Manager) -> String {
    let upgrade = if manager == Manager::PackageKit { "PackageKit" } else { "pacman -Syu" };
    match count(entries, "Arch") {
        0 => format!("• The system: syncs the package databases and upgrades anything new ({upgrade})"),
        arch => format!("• {}: a full system upgrade ({upgrade})", plural(arch, "repository package", "repository packages")),
    }
}

/// A line for each kind of update after the system that has any: source, singular, plural, and what follows.
fn counted_lines(entries: &[UpdateEntry]) -> Vec<String> {
    const KINDS: [(&str, &str, &str, &str); 3] = [
        ("AUR", "AUR package", "AUR packages", ": you review each recipe before it is built"),
        ("Flatpak", "Flatpak app", "Flatpak apps", ""),
        ("AppImage", "AppImage", "AppImages", ""),
    ];
    KINDS
        .iter()
        .map(|&(source, one, many, note)| (count(entries, source), one, many, note))
        .filter(|&(n, ..)| n > 0)
        .map(|(n, one, many, note)| format!("• {}{note}", plural(n, one, many)))
        .collect()
}

fn news_text(headlines: &[String]) -> String {
    if headlines.is_empty() {
        return String::new();
    }
    format!("\n\nNews since your last update:\n{}\nOpen the News page to read it before you continue.", headlines.join("\n"))
}

/// The AppImage arguments of the update script: "id<TAB>url<TAB>sha1<TAB>name" each.
fn image_items(entries: &[&UpdateEntry]) -> Vec<String> {
    entries.iter().map(|e| format!("{}\t{}\t{}\t{}", e.id, e.url, e.sha1, e.name)).collect()
}

fn script_job(lane: &str, title: &str, plan: &UpdatePlan, exe: &str, images: &[&UpdateEntry]) -> Value {
    let (script, steps) = update_script(plan);
    let mut args = vec!["-c".to_string(), script, "howl-store-update".into(), exe.into()];
    args.extend(image_items(images));
    let mut job = job(lane, title, "bash", args, steps);
    job["rootSteps"] = json!(update_root_steps(plan));
    job
}

/// One run for everything: the system first (a full pacman -Syu), then the AUR, Flatpak, AppImages and the store itself.
/// `aur`: include the AUR packages; `devel`: also rebuild development packages that have new commits. `exe`: the store's
/// program, which imports the new AppImages.
/// AUR updates are not part of it: each is reviewed first, then built in its own operation (howlstore-app's aur.rs).
pub fn system_update_job(entries: &[UpdateEntry], exe: &str, distro: &Distro) -> Value {
    let images: Vec<&UpdateEntry> = entries.iter().filter(|e| e.source == "AppImage").collect();
    let plan = UpdatePlan {
        system: distro.manager != Manager::None,
        family: distro.family,
        flatpak: entries.iter().any(|e| e.source == "Flatpak"),
        app_images: !images.is_empty(),
        self_url: entries.iter().find(|e| e.source == "HowlStore").map(|e| e.url.clone()),
    };
    script_job("exclusive", "System Update", &plan, exe, &images)
}

/// The update of repository packages without the rest of the system: the target first, then what comes along with it.
pub fn arch_update_job(names: &[String]) -> Value {
    let title = match names.len() {
        1 => format!("Update {}", names[0]),
        n => format!("Update {} and {} more", names[0], n - 1),
    };
    let args = crate::jobs::root_args(&std::iter::once("update").chain(names.iter().map(String::as_str)).collect::<Vec<_>>());
    job("pacman", &title, "pkexec", args, Vec::new())
}

/// The update of one app: a Flatpak, an AppImage or the store itself. `None` for packages, which only System Update updates.
pub fn update_one_job(entry: &UpdateEntry, exe: &str, family: Family) -> Option<Value> {
    match entry.source.as_str() {
        "HowlStore" => {
            let plan = UpdatePlan { self_url: Some(entry.url.clone()), family, ..Default::default() };
            Some(script_job("exclusive", "Update HowlStore", &plan, exe, &[]))
        }
        "Flatpak" => Some(job(
            "flatpak",
            &format!("Update {}", entry.name),
            "flatpak",
            ["update", "-y", "--noninteractive", &entry.id].map(String::from).to_vec(),
            Vec::new(),
        )),
        "AppImage" => Some(script_job("appimage", &format!("Update {}", entry.name), &UpdatePlan { app_images: true, ..Default::default() }, exe, &[entry])),
        _ => None,
    }
}

/// A Flatpak needs a full application ID (org.kde.krita); a bare word would make flatpak ask which of many refs is meant.
fn flatpak_id(id: &str) -> bool {
    static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]+(\.[A-Za-z0-9_-]+)+$").unwrap());
    ID.is_match(id)
}

/// The question the removal dialog asks besides the leftovers, or `None` when the app has no package to remove.
pub fn removal_option(app: &InstalledApp) -> Option<&'static str> {
    match app.source.as_str() {
        "Flatpak" => Some("Also remove runtimes no other app uses"),
        "Arch" | "AUR / local" => Some("Also remove dependencies nothing else needs"),
        _ => None,
    }
}

/// Removes a Flatpak or an Arch package. `extra`: the dialog's option (unused runtimes, or dependencies nothing needs).
pub fn removal_job(app: &InstalledApp, extra: bool, manager: Manager) -> Result<Value, String> {
    let title = format!("Remove {}", app.name);
    match app.source.as_str() {
        "Flatpak" if flatpak_id(&app.id) => Ok(flatpak_removal_job(&title, &app.id, extra)),
        "Arch" if manager == Manager::PackageKit && valid_package_name(&app.id) => Ok(packagekit_removal_job(&title, &app.id, extra)),
        "Arch" | "AUR / local" if valid_package_name(&app.id) => {
            Ok(job("pacman", &title, "pkexec", root_args(&["remove", if extra { "--unused" } else { "" }, &app.id]), Vec::new()))
        }
        _ => Err(format!("{} cannot be removed here", app.name)),
    }
}

fn flatpak_removal_job(title: &str, id: &str, unused_runtimes: bool) -> Value {
    let script = if unused_runtimes {
        "flatpak uninstall -y --noninteractive \"$1\" && flatpak uninstall -y --noninteractive --unused"
    } else {
        "flatpak uninstall -y --noninteractive \"$1\""
    };
    job("flatpak", title, "bash", ["-c", script, "howl-store-remove", id].map(String::from).to_vec(), Vec::new())
}

/// PackageKit asks for the password itself; --autoremove also removes the dependencies nothing else needs.
fn packagekit_removal_job(title: &str, package: &str, unused_dependencies: bool) -> Value {
    let mut args = vec!["remove", "-y", "--plain"];
    if unused_dependencies {
        args.push("--autoremove");
    }
    args.extend(["--", package]);
    job("pacman", title, "pkcon", args.into_iter().map(String::from).collect(), Vec::new())
}

/// Removes the chosen orphan packages and their settings files in /etc. `None` when no valid name is left.
pub fn orphan_removal_job(names: &[String]) -> Option<Value> {
    let names: Vec<String> = names.iter().filter(|n| valid_package_name(n)).cloned().collect();
    if names.is_empty() {
        return None;
    }
    let args = root_args(&["remove", "--unused"]).into_iter().chain(names).collect();
    Some(job("pacman", "Remove orphan packages", "pkexec", args, Vec::new()))
}

/// Services whose restart can end the session or the network: listed, but not selected.
pub fn risky_service(name: &str) -> bool {
    ["dbus-broker.service", "dbus.service", "systemd-logind.service", "polkit.service"].contains(&name) || name.starts_with("user@")
}

/// Restarts the chosen services. `None` when no valid unit name is left.
pub fn restart_services_job(services: &[String]) -> Option<Value> {
    static UNIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9:_.@\-]+\.service$").unwrap());
    let services: Vec<String> = services.iter().filter(|s| UNIT.is_match(s) && !s.starts_with('-')).cloned().collect();
    if services.is_empty() {
        return None;
    }
    let args = root_args(&["restart"]).into_iter().chain(services).collect();
    Some(job("exclusive", "Restart services", "pkexec", args, Vec::new()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    fn arch() -> Distro {
        Distro { family: Family::Arch, manager: Manager::Pacman, name: "Arch Linux".into() }
    }

    fn entry(id: &str, source: &str, from: &str, to: &str, url: &str) -> UpdateEntry {
        UpdateEntry { id: id.into(), name: id.into(), from: from.into(), to: to.into(), source: source.into(), url: url.into(), ..Default::default() }
    }

    fn app(id: &str, name: &str, source: &str) -> InstalledApp {
        InstalledApp { id: id.into(), name: name.into(), source: source.into(), icon: format!("{id}-icon"), ..Default::default() }
    }

    fn strings(value: &Value) -> Vec<String> {
        value.as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect()
    }

    const SELF_URL: &str = "https://github.com/LaskyWolf/howlstore/archive/refs/tags/v9.9.9.tar.gz";

    fn sample() -> Vec<UpdateEntry> {
        vec![
            entry("linux", "Arch", "7.2.9-2", "7.2.11-1", ""),
            entry("dolphin", "Arch", "25.08.1-1", "25.08.2-1", ""),
            entry("org.kde.krita", "Flatpak", "", "5.3", ""),
            entry("paru", "AUR", "2.0-1", "2.1-1", ""),
            entry("abc", "AppImage", "", "newer", "https://x/Eden.AppImage"),
            entry("howlstore", "HowlStore", "1.3.0", "9.9.9", SELF_URL),
        ]
    }

    #[test]
    fn rows_put_apps_first_and_only_some_update_alone() {
        let installed = [app("dolphin", "Dolphin", "Arch"), app("org.kde.krita", "Krita", "Flatpak")];
        let rows = update_rows(&sample(), &installed, Family::Arch);
        assert_eq!(update_rows(&sample(), &installed, Family::Rpm)[0]["action"], "system"); // PackageKit updates everything at once
        let shown: Vec<(&str, &str, &str)> =
            rows.iter().map(|r| (r["name"].as_str().unwrap(), r["group"].as_str().unwrap(), r["action"].as_str().unwrap())).collect();
        assert_eq!(
            shown,
            [
                ("Dolphin", "Apps", "update"),
                ("org.kde.krita", "Apps", "update"),
                ("abc", "Apps", "update"),
                ("howlstore", "Apps", "update"),
                ("linux", "System packages", "update"),
                ("paru", "System packages", "update"),
            ]
        );
        assert_eq!((rows[0]["icon"].as_str().unwrap(), rows[1]["icon"].as_str().unwrap()), ("dolphin-icon", "org.kde.krita-icon"));
        assert_eq!((rows[3]["icon"].as_str().unwrap(), rows[4]["icon"].as_str().unwrap()), ("io.github.laskywolf.HowlStore", "package-x-generic"));
        assert_eq!(rows[1]["version"], "Version 5.3");
        // Without an installed icon: the Flatpak's ID, a generic one for an AppImage
        assert_eq!((rows[2]["icon"].as_str().unwrap(), update_rows(&sample(), &[], Family::Arch)[0]["icon"].as_str().unwrap()), ("application-x-executable", "org.kde.krita"));
        let together = arch_update_job(&["krita".into(), "qt6-base".into()]);
        assert_eq!((together["title"].as_str().unwrap(), together["lane"].as_str().unwrap()), ("Update krita and 1 more", "pacman"));
        assert_eq!(strings(&together["args"])[1..], ["update", "krita", "qt6-base"]);
        assert!(rows[4]["version"].as_str().unwrap().starts_with("7.2.<span style=\"color:#da4453"));
    }

    #[test]
    fn summary_counts_and_recent_important_news() {
        let text = system_update_text(&sample(), &[], Manager::Pacman);
        assert!(text.contains("• 2 repository packages: a full system upgrade") && text.contains("• 1 AUR package: you review each recipe before it is built\n") && text.contains("• 1 Flatpak app\n"));
        assert!(text.contains("• HowlStore 9.9.9 from GitHub") && !text.contains("News since"));
        assert!(system_update_text(&[], &[], Manager::Pacman).contains("• The system: syncs the package databases"));
        let day = |d: u32| NaiveDate::from_ymd_opt(2026, 11, d).unwrap();
        let item = |title: &str, d: u32, important: bool| NewsItem {
            source: "Arch Linux".into(),
            title: title.into(),
            important,
            date: Some(day(d).and_hms_opt(12, 0, 0).unwrap().and_utc().fixed_offset()),
            ..Default::default()
        };
        let news = [item("new", 10, true), item("minor", 9, false), item("old", 4, true)];
        assert_eq!(news_since(&news, Some(day(5)), day(17)), ["• Arch Linux: new"]);
        assert_eq!(news_since(&news, None, day(17)).len(), 2); // Two weeks back without a last update
        assert!(system_update_text(&[], &news_since(&news, Some(day(5)), day(17)), Manager::Pacman)
            .contains("News since your last update:\n• Arch Linux: new\nOpen the News page"));
    }

    #[test]
    fn system_update_runs_every_part_in_one_script() {
        let job = system_update_job(&sample(), "/usr/bin/howlstore", &arch());
        assert_eq!((job["lane"].as_str().unwrap(), job["title"].as_str().unwrap(), job["program"].as_str().unwrap()), ("exclusive", "System Update", "bash"));
        assert_eq!(strings(&job["steps"]), ["System packages", "Cache and services", "Flatpak apps", "AppImages", "Orphan packages", "HowlStore"]);
        let args = strings(&job["args"]);
        assert_eq!(&args[2..], ["howl-store-update", "/usr/bin/howlstore", "abc\thttps://x/Eden.AppImage\t\tabc"]);
        // Every step's name is printed, so the progress can follow it; the root helper prints "Cache and services"
        for step in strings(&job["steps"]).into_iter().filter(|s| s != "Cache and services") {
            assert!(args[1].contains(&format!("==> {step}")), "{step}");
        }
    }

    #[test]
    fn single_updates() {
        let entries = sample();
        let flatpak = update_one_job(&entries[2], "w", Family::Arch).unwrap();
        assert_eq!((flatpak["lane"].as_str().unwrap(), flatpak["program"].as_str().unwrap()), ("flatpak", "flatpak"));
        assert_eq!(strings(&flatpak["args"]), ["update", "-y", "--noninteractive", "org.kde.krita"]);
        let image = update_one_job(&entries[4], "w", Family::Arch).unwrap();
        assert_eq!((image["lane"].as_str().unwrap(), strings(&image["steps"])), ("appimage", vec!["AppImages".to_string()]));
        let store = update_one_job(&entries[5], "w", Family::Arch).unwrap();
        assert_eq!((store["title"].as_str().unwrap(), store["lane"].as_str().unwrap()), ("Update HowlStore", "exclusive"));
        assert!(update_one_job(&entries[0], "w", Family::Arch).is_none());
    }

    /// Runs a job with stand-ins for pkexec, pacman, flatpak and systemctl that record their arguments.
    fn run_with_stubs(job: &Value) -> String {
        let bin = tempfile::tempdir().unwrap();
        for (name, body) in [
            ("pkexec", "p=$1; shift; echo \"pkexec ${p##*/} $*\" >> \"$LOG\"; exec \"$p\" \"$@\""),
            ("pacman", "echo \"pacman $*\" >> \"$LOG\""),
            ("flatpak", "echo \"flatpak $*\" >> \"$LOG\""),
            ("systemctl", "echo \"systemctl $*\" >> \"$LOG\""),
        ] {
            let path = bin.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let log = bin.path().join("log");
        let status = Command::new(job["program"].as_str().unwrap())
            .args(strings(&job["args"]))
            .env("PATH", format!("{}:{}", bin.path().display(), std::env::var("PATH").unwrap_or_default()))
            .env("LOG", &log)
            .status()
            .unwrap();
        assert!(status.success());
        std::fs::read_to_string(log).unwrap_or_default()
    }

    #[test]
    fn removals() {
        let krita = app("org.kde.krita", "Krita", "Flatpak");
        assert_eq!(
            run_with_stubs(&removal_job(&krita, true, Manager::Pacman).unwrap()),
            "flatpak uninstall -y --noninteractive org.kde.krita\nflatpak uninstall -y --noninteractive --unused\n"
        );
        assert_eq!(run_with_stubs(&removal_job(&krita, false, Manager::Pacman).unwrap()), "flatpak uninstall -y --noninteractive org.kde.krita\n");
        let yay = removal_job(&app("yay", "Yay", "AUR / local"), false, Manager::Pacman).unwrap();
        assert_eq!((yay["lane"].as_str().unwrap(), strings(&yay["args"])[1..].to_vec()), ("pacman", vec!["remove".to_string(), "yay".into()]));
        assert_eq!(strings(&removal_job(&app("yay", "Yay", "Arch"), true, Manager::Pacman).unwrap()["args"])[2], "--unused");
        let pk = removal_job(&app("vim-enhanced", "Vim", "Arch"), true, Manager::PackageKit).unwrap();
        assert_eq!(
            (pk["program"].as_str().unwrap(), strings(&pk["args"])),
            ("pkcon", ["remove", "-y", "--plain", "--autoremove", "--", "vim-enhanced"].map(String::from).to_vec())
        );
        assert!(removal_job(&app("krita", "Krita", "Flatpak"), false, Manager::Pacman).is_err()); // Not a full application ID
        assert!(
            removal_job(&app("--all", "x", "Arch"), false, Manager::Pacman).is_err() && removal_job(&app("x", "x", "Other"), false, Manager::Pacman).is_err()
        );
        assert_eq!(removal_option(&krita), Some("Also remove runtimes no other app uses"));
        assert_eq!(removal_option(&app("t", "T", "AppImage")), None);
    }

    #[test]
    fn orphans_and_services() {
        let job = orphan_removal_job(&["libfoo".into(), "$(rm -rf ~)".into(), "bar".into()]).unwrap();
        assert_eq!(strings(&job["args"])[1..], ["remove", "--unused", "libfoo", "bar"]);
        assert_eq!(run_with_stubs(&job), "pkexec howlstore-root remove --unused libfoo bar\npacman -Rns --noconfirm -- libfoo bar\n");
        assert!(orphan_removal_job(&["--x".into()]).is_none());
        let restart = restart_services_job(&["bluetooth.service".into(), "x;rm.service".into(), "--now.service".into()]).unwrap();
        assert_eq!(restart["title"].as_str().unwrap(), "Restart services");
        assert_eq!(run_with_stubs(&restart), "pkexec howlstore-root restart bluetooth.service\nsystemctl restart -- bluetooth.service\n");
        assert!(restart_services_job(&[]).is_none());
        assert!(risky_service("dbus-broker.service") && risky_service("user@1000.service") && !risky_service("bluetooth.service"));
    }
}
