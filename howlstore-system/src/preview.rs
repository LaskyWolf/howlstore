//! Asks pacman, without changing anything, which packages an install or removal would touch.

use howlstore_core::distro::Manager;
use howlstore_core::preview::{install_text, parse_changes, unused_option_text, Change};

use crate::update_check::Sources;

/// What `pacman -S --needed name` would install, dependencies included, with download sizes. Reads the sync databases
/// as they are; it needs no password.
pub fn install_changes(sources: &dyn Sources, name: &str) -> Result<Vec<Change>, String> {
    let out = sources.run("pacman", &["-Sp", "--needed", "--print-format", "%n\t%v\t%s", "--", name]);
    if out.code != 0 {
        return Err(out.stderr.trim().to_string());
    }
    Ok(parse_changes(&out.stdout))
}

/// What `pacman -R name` (`-Rs` when `unused`) would remove, with installed sizes from expac.
pub fn removal_changes(sources: &dyn Sources, name: &str, unused: bool) -> Result<Vec<Change>, String> {
    let flag = if unused { "-Rsp" } else { "-Rp" };
    let out = sources.run("pacman", &[flag, "--print-format", "%n", "--", name]);
    if out.code != 0 {
        return Err(out.stderr.trim().to_string());
    }
    let mut args = vec!["-Q", "%n\t%v\t%m"];
    args.extend(out.stdout.lines().filter(|l| !l.is_empty()));
    Ok(parse_changes(&sources.run("expac", &args).stdout))
}

/// The words that ask before installing `name` from the repositories: what comes along and the download size. "" when
/// nothing else comes along, off pacman, or when pacman cannot tell (the install then says why).
pub fn install_question(sources: &dyn Sources, name: &str, manager: Manager) -> String {
    if manager != Manager::Pacman {
        return String::new();
    }
    install_changes(sources, name).map(|changes| install_text(name, &changes)).unwrap_or_default()
}

/// The removal option naming the dependencies `pacman -Rs` would take along; `None` off pacman or when pacman cannot
/// tell, so the caller keeps its plain text.
pub fn unused_option(sources: &dyn Sources, name: &str, manager: Manager) -> Option<String> {
    if manager != Manager::Pacman {
        return None;
    }
    removal_changes(sources, name, true).ok().map(|changes| unused_option_text(name, &changes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::Output;

    struct Fake;
    impl Sources for Fake {
        fn run(&self, program: &str, args: &[&str]) -> Output {
            let stdout = match (program, args.first().copied()) {
                ("pacman", Some("-Sp")) => "gsl\t2.9-1\t100\nkrita\t5.2-1\t900\n",
                ("pacman", Some("-Rsp")) => "app\nmpv\n",
                ("expac", _) => "app\t1-1\t10\nmpv\t2-1\t20\n",
                _ => return Output { code: 1, stdout: String::new(), stderr: "error: target not found: x\n".into() },
            };
            Output { code: 0, stdout: stdout.into(), stderr: String::new() }
        }
        fn get(&self, _: &str, _: u64) -> Result<Vec<u8>, String> {
            Err("offline".into())
        }
    }

    #[test]
    fn asks_pacman_and_expac() {
        assert_eq!(install_changes(&Fake, "krita").unwrap().len(), 2);
        let removed = removal_changes(&Fake, "app", true).unwrap();
        assert_eq!(removed.iter().map(|c| (c.name.as_str(), c.bytes)).collect::<Vec<_>>(), [("app", 10), ("mpv", 20)]);
        assert_eq!(removal_changes(&Fake, "app", false), Err("error: target not found: x".into()));
        assert_eq!(install_question(&Fake, "krita", Manager::Pacman), "Also installs 1 package it needs: gsl. Download: 1000 bytes in all.");
        assert_eq!(install_question(&Fake, "krita", Manager::PackageKit), "");
        assert_eq!(unused_option(&Fake, "app", Manager::Pacman).unwrap(), "Also remove 1 dependency nothing else needs: mpv (frees 20 bytes)");
    }
}
