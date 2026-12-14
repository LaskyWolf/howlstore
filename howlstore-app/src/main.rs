mod aur;
mod catalog;
mod dialogs;
mod news;
mod shell;
mod store;
mod system_info;
mod updates;

use howlstore_core::appimage_import::{describe_imported, import_app_image, remove_app_image, replace_app_image};
use howlstore_core::updates::UpdateEntry;
use std::path::Path;

const USAGE: &str = "Usage: howl-store [LINK]
Software store and system updater for CachyOS and Arch.

  LINK                          an appstream: link, a .flatpakref or .flatpak file, or an app name to open
  --import-appimage PATH        copy an AppImage into the app menu and exit (used by the install window); repeatable
  --replaces ID                 with --import-appimage: the id of the imported AppImage this file updates
  --remove-appimage PATH LAUNCHER
                                remove an AppImage and its launcher and exit (used by the remove window)
  --describe-appimages          give AppImages imported by older versions their own name and icon and exit
  --updates                     open on the Updates page
  --check-updates               check for updates without opening a window, print how many there are and show a notification
  --tray                        stay in the system tray and check for updates every 6 hours (started at login)
  --root-client HELPER VERB...  run one root helper step through the unlocked helper, else through pkexec (used by jobs)
  -h, --help                    show this help";

/// The helper run of an AppImage install: copies each file and prints the step lines the install window follows.
fn import(files: &[String], replaces: Option<&str>) -> i32 {
    let data_root = howlstore_system::paths::data_home();
    let mut failures = 0;
    for file in files {
        println!("==> Copying {}", Path::new(file).file_name().map(|n| n.to_string_lossy()).unwrap_or_default());
        let result = match replaces {
            Some(id) => replace_app_image(Path::new(file), id, &data_root),
            None => import_app_image(Path::new(file), &data_root),
        };
        match result {
            Ok(_) => println!("==> Adding to the app menu"),
            Err(error) => {
                println!("error: {error}");
                failures += 1;
            }
        }
    }
    i32::from(failures > 0)
}

/// The helper run of an AppImage removal. A file the user keeps elsewhere goes to the trash, not away for good.
fn remove(path: &str, launcher: &str) -> i32 {
    let trash = |file: &Path| std::process::Command::new("gio").args(["trash", "--"]).arg(file).status().is_ok_and(|s| s.success());
    let (data_root, home) = (howlstore_system::paths::data_home(), howlstore_system::paths::home());
    match remove_app_image(Path::new(path), Path::new(launcher), &data_root, &home, trash) {
        Ok(()) => {
            println!("Removed {path}");
            0
        }
        Err(error) => {
            println!("error: {error}");
            1
        }
    }
}

/// The `pkexec` of the store's jobs: while the store is unlocked, its root helper runs the step without a password.
/// Anything else, or a helper that does not serve this caller, goes to the real pkexec unchanged.
fn root_client(args: &[String]) -> i32 {
    use std::os::unix::process::CommandExt;
    if args.len() > 1 && args[0] == howlstore_core::jobs::root_helper() {
        if let Some(code) = howlstore_system::keeper::request(&args[1..]) {
            return code;
        }
    }
    let error = std::process::Command::new("/usr/bin/pkexec").args(args).exec();
    eprintln!("howl-store: cannot start pkexec: {error}");
    127
}

/// This executable; after an upgrade replaced it, the path of the new file.
fn this_program() -> String {
    std::env::current_exe().map(|p| p.to_string_lossy().trim_end_matches(" (deleted)").to_string()).unwrap_or_else(|_| "howl-store".into())
}

/// The notification text: "3 updates available", "linux, firefox, mesa and 2 more". None: nothing to update.
fn notice(entries: &[UpdateEntry]) -> Option<(String, String)> {
    let count = entries.len();
    if count == 0 {
        return None;
    }
    let title = if count == 1 { "1 update available".to_string() } else { format!("{count} updates available") };
    let names: Vec<&str> = entries.iter().take(3).map(|e| e.name.as_str()).collect();
    let more = if count > 3 { format!(" and {} more", count - 3) } else { String::new() };
    Some((title, names.join(", ") + &more))
}

/// The check the tray runs. It skips AppImages, which need a download each; the store checks
/// them when it opens. The same list never notifies twice. A click on the notification opens the Updates page.
fn check_updates() -> i32 {
    use howlstore_system::update_check::{check_all, System};
    let found = check_all(&System, &Default::default(), &[], env!("CARGO_PKG_VERSION"), howlstore_system::system::current());
    // The store shows this list when it opens, instead of checking again; a source that failed leaves it to the store
    if found.problems.is_empty() {
        let _ = howlstore_system::update_check::save_found(&howlstore_system::update_check::saved_path(), &found.entries);
    }
    // The tray reads this line
    println!("{}", found.entries.len());
    let _ = std::io::Write::flush(&mut std::io::stdout());
    // No session bus (an SSH shell, a container): nothing can show the notification, and notify-send --wait would wait forever
    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
        return 0;
    }
    let list: String = found.entries.iter().map(|e| format!("{} {} {}\n", e.source, e.id, e.to)).collect();
    let seen = howlstore_system::paths::cache().join("notified-updates");
    if std::fs::read_to_string(&seen).is_ok_and(|old| old == list) {
        return 0;
    }
    let _ = std::fs::create_dir_all(howlstore_system::paths::cache());
    let _ = std::fs::write(&seen, &list);
    let Some((title, body)) = notice(&found.entries) else { return 0 };
    // --wait keeps the click working and prints the action picked
    let picked = std::process::Command::new("notify-send")
        .args(["--app-name=HowlStore", "--icon=io.github.laskywolf.HowlStore-symbolic", "--hint=string:desktop-entry:io.github.laskywolf.HowlStore"])
        .args(["--action=default=Show updates", "--action=open=Show updates", "--wait", &title, &body])
        .output();
    if let Ok(out) = picked {
        if matches!(String::from_utf8_lossy(&out.stdout).trim(), "default" | "open") {
            let _ = std::process::Command::new(this_program()).arg("--updates").spawn();
        }
    }
    0
}

fn main() {
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("Run HowlStore as your normal user. Package managers request elevation when needed.");
        std::process::exit(1);
    }
    // Other processes of the user can no longer attach a debugger or write into the store's memory, so they cannot make
    // it start root jobs while it is unlocked. Its jobs are separate programs and stay dumpable.
    unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|a| a == "--root-client") {
        std::process::exit(root_client(&args[1..]));
    }
    howlstore_system::paths::move_from_woofstore();
    let (mut files, mut replaces, mut link) = (Vec::new(), None, String::new());
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return;
            }
            "--check-updates" => std::process::exit(check_updates()),
            "--tray" => std::process::exit(shell::ffi::run_tray(&this_program())),
            "--updates" => link = "howlstore:updates".to_string(),
            "--remove-appimage" if i + 2 < args.len() => std::process::exit(remove(&args[i + 1], &args[i + 2])),
            "--remove-appimage" => {
                eprintln!("--remove-appimage needs a path and a launcher\n\n{USAGE}");
                std::process::exit(2);
            }
            "--describe-appimages" => {
                describe_imported(&howlstore_system::paths::data_home());
                std::process::exit(0);
            }
            "--import-appimage" | "--replaces" if i + 1 >= args.len() => {
                eprintln!("{} needs a value\n\n{USAGE}", args[i]);
                std::process::exit(2);
            }
            "--import-appimage" => {
                files.push(args[i + 1].clone());
                i += 1;
            }
            "--replaces" => {
                replaces = Some(args[i + 1].clone());
                i += 1;
            }
            other if other.starts_with("--") => {
                eprintln!("Unknown option {other}\n\n{USAGE}");
                std::process::exit(2);
            }
            other if link.is_empty() => link = other.to_string(),
            _ => {}
        }
        i += 1;
    }
    if !files.is_empty() {
        std::process::exit(import(&files, replaces.as_deref()));
    }
    std::process::exit(shell::ffi::run_shell("qrc:/qt/qml/org/howlstore/app/qml/Main.qml", &link));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str) -> UpdateEntry {
        UpdateEntry { id: name.into(), name: name.into(), from: "1".into(), to: "2".into(), source: "Arch".into(), ..Default::default() }
    }

    #[test]
    fn notice_names_the_first_three() {
        assert_eq!(notice(&[]), None);
        assert_eq!(notice(&[entry("linux")]), Some(("1 update available".into(), "linux".into())));
        let five: Vec<_> = ["linux", "firefox", "mesa", "kio", "qt6-base"].map(entry).into();
        assert_eq!(notice(&five), Some(("5 updates available".into(), "linux, firefox, mesa and 2 more".into())));
    }
}
