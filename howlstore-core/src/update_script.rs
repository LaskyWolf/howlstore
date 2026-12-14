//! The bash script of an update run: which steps it has, in which order, and the root helper steps it asks for.

use crate::distro::Family;
use crate::updates::release_package;
use regex::Regex;
use std::sync::LazyLock;

const RELEASE_DOWNLOAD_PREFIX: &str = "https://github.com/LaskyWolf/howlstore/releases/download/";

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

/// PackageKit asks for the password itself; exit code 5 means there was nothing to do.
const PACKAGEKIT_UPGRADE: &str = "pkcon refresh --plain; pkcon update -y --plain; code=$?; [ $code -eq 0 ] || [ $code -eq 5 ] || { echo '==> The system upgrade failed, so nothing else was updated.'; exit 1; }\n";

/// One root session for the upgrade and what follows it, so the password is asked once. The helper prints the
/// "Cache and services" step itself; if it does not get through the upgrade the whole run stops.
const ARCH_UPGRADE: &str = "pkexec \"$HOWLSTORE_ROOT\" upgrade || { echo '==> The system upgrade failed, so nothing else was updated.'; exit 1; }\n";

const FLATPAK_UPDATE: &str = "flatpak update -y --noninteractive || { echo '==> The Flatpak update failed.'; fail=1; }\n";

/// Each AppImage downloads under its old name over https only, must match the SHA-1 its .zsync file gave, is imported
/// as the new copy, and the old copy goes away.
const APP_IMAGES_UPDATE: &str = "tmp=$(mktemp -d); trap 'rm -rf \"$tmp\"' EXIT\n\
     for item in \"$@\"; do\n\
     \x20 IFS=$'\\t' read -r id url sha1 name <<<\"$item\"\n\
     \x20 echo \"Downloading $name\"; mkdir -p \"$tmp/$id\"; file=\"$tmp/$id/${name//\\//_}.AppImage\"\n\
     \x20 if curl -fsSL --proto =https --proto-redir =https -o \"$file\" \"$url\" && [ \"$(sha1sum < \"$file\" | cut -d' ' -f1)\" = \"$sha1\" ] \\\n\
     \x20   && \"$exe\" --import-appimage \"$file\" --replaces \"$id\"; then echo \"Updated $name\"; else echo \"Could not update $name\"; fail=1; fi\n\
     done\n";

/// Only reported: removing them is the user's call.
const ORPHANS_REPORT: &str = "orphans=$(pacman -Qdtq 2>/dev/null); if [ -n \"$orphans\" ]; then echo 'Orphan packages (nothing needs them any more):'; echo \"$orphans\"; echo 'Remove them with: sudo pacman -Rns $(pacman -Qdtq)'; else echo 'No orphan packages.'; fi\n";

/// Outside Arch there is no building: PackageKit installs the local file over the older version and asks for the
/// password itself.
const PACKAGEKIT_SELF_INSTALL: &str = "else\n\
     \x20 echo 'No package was built for this release: download it from https://github.com/LaskyWolf/howlstore/releases'; files=()\n\
     fi\n\
     if [ ${#files[@]} -gt 0 ]; then pkcon install-local -y --plain \"${files[0]}\"; code=$?; else code=1; fi\n\
     if [ $code -eq 0 ] || [ $code -eq 5 ]; then echo 'HowlStore updated.'; else echo '==> The HowlStore update failed.'; fail=1; fi\n";

/// The script being written and the names of its steps.
struct Script {
    text: String,
    names: Vec<String>,
}

impl Script {
    /// A step: its name printed as "==> <name>", then its commands.
    fn step(&mut self, name: &str, commands: &str) {
        self.names.push(name.to_string());
        self.text.push_str(&format!("echo '==> {name}'\n"));
        self.text.push_str(commands);
    }
}

/// The bash script of an update run and the names of its steps. `$1` is the store's program (it imports the AppImages),
/// the other arguments are "id<TAB>url<TAB>name" per AppImage. Each step prints "==> <name>" first. A failed system
/// upgrade stops everything; a failed AUR, Flatpak, AppImage or HowlStore step is reported and the script goes on,
/// ending with status 1.
pub fn update_script(plan: &UpdatePlan) -> (String, Vec<String>) {
    let mut script = Script { text: String::from("fail=0\nexe=\"$1\"; shift\n"), names: Vec::new() };
    if plan.system {
        system_step(&mut script, plan.family);
    }
    if plan.flatpak {
        script.step("Flatpak apps", FLATPAK_UPDATE);
    }
    if plan.app_images {
        script.step("AppImages", APP_IMAGES_UPDATE);
    }
    if plan.system && plan.family == Family::Arch {
        script.step("Orphan packages", ORPHANS_REPORT);
    }
    if let Some(commands) = self_update_step(plan) {
        script.step("HowlStore", &commands);
    }
    script.text.push_str("exit $fail\n");
    (script.text, script.names)
}

fn system_step(script: &mut Script, family: Family) {
    if family != Family::Arch {
        script.step("System packages", PACKAGEKIT_UPGRADE);
        return;
    }
    script.step("System packages", ARCH_UPGRADE);
    script.names.push("Cache and services".into()); // Printed by the root helper
}

/// The commands that install a newer HowlStore: the package built for the release when its checksum matches, else
/// (Arch only) one built here from the archive. `None` when the address is not one of the project's own release
/// archives (it goes into the script) or the system has no release package.
fn self_update_step(plan: &UpdatePlan) -> Option<String> {
    static ARCHIVE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^https://github\.com/LaskyWolf/howlstore/archive/refs/tags/v[0-9.]+\.tar\.gz$").unwrap());
    let url = plan.self_url.as_deref().filter(|url| ARCHIVE.is_match(url))?;
    let package = release_package(plan.family)?;
    let tag = url.rsplit('/').next().unwrap_or_default().trim_end_matches(".tar.gz");
    let download = format!(
        "dir=$(mktemp -d); pkg=\"$dir/{package}\"; built='{RELEASE_DOWNLOAD_PREFIX}{tag}/{package}'\n\
         if curl -fsSL -o \"$pkg\" \"$built\" && curl -fsSL -o \"$pkg.sha256\" \"$built.sha256\"; then\n\
         \x20 if (cd \"$dir\" && sha256sum -c --status {package}.sha256); then echo 'Downloaded the package built for this release.'; files=(\"$pkg\")\n\
         \x20 else echo 'The downloaded package does not match its checksum, so it is not installed.'; files=(); fi\n"
    );
    let install = if plan.family == Family::Arch { arch_self_install(url) } else { PACKAGEKIT_SELF_INSTALL.to_string() };
    Some(format!("{download}{install}rm -rf \"$dir\"\n"))
}

/// Without a built package, Arch builds one from the release archive; the root helper installs it.
fn arch_self_install(url: &str) -> String {
    format!(
        "else\n\
         \x20 echo 'No package built for this release; building it here.'; rm -f \"$pkg\"\n\
         \x20 curl -fsSL '{url}' | tar -xz -C \"$dir\" --strip-components=1 && (cd \"$dir\" && makepkg -sf --noconfirm) && files=(\"$dir\"/howlstore-[0-9]*.pkg.tar.*) || files=()\n\
         fi\n\
         if [ ${{#files[@]}} -gt 0 ] && pkexec \"$HOWLSTORE_ROOT\" install-self \"${{files[0]}}\"; then echo 'HowlStore updated.'; else echo '==> The HowlStore update failed.'; fail=1; fi\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::updates::parse_services_to_restart;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::Command;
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
}
