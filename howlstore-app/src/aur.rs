//! The step between "Install" on an AUR package, or an AUR update, and the build. The packages and every AUR package they
//! need are downloaded and shown one at a time; nothing is built until each is approved, and the build uses exactly the
//! files that were read. A package approved before shows what changed since.

#[cxx_qt::bridge]
pub mod qobject {
    unsafe extern "C++" {
        include!("cxx-qt-lib/qstring.h");
        type QString = cxx_qt_lib::QString;
    }

    #[auto_cxx_name]
    extern "RustQt" {
        #[qobject]
        #[qml_element]
        /// Downloading or reading build files
        #[qproperty(bool, busy)]
        /// JSON {who, facts, flags: [{level, text}], text, needs: [...]} of the package to approve; empty when nothing waits.
        /// `level` is "danger", "warning" or "note"; flags come most serious first.
        #[qproperty(QString, review)]
        type AurReview = super::AurReviewRust;

        /// Starts the review of AUR package `name`. `title` names the app in the operation's title.
        #[qinvokable]
        fn start(self: Pin<&mut AurReview>, name: &QString, title: &QString, reinstall: bool);

        /// Starts the review of the AUR updates `names` (JSON array). `devel`: also the development (-git) packages paru
        /// finds new commits for.
        #[qinvokable]
        fn start_updates(self: Pin<&mut AurReview>, names: &QString, devel: bool);

        /// The person read the shown recipe: review the next package, or hand over the build.
        #[qinvokable]
        fn approve(self: Pin<&mut AurReview>);

        #[qinvokable]
        fn cancel(self: Pin<&mut AurReview>);

        #[qsignal]
        fn failed(self: Pin<&mut AurReview>, title: QString, message: QString);

        /// The operation JSON for `store.queueJob("pacman", spec)`.
        #[qsignal]
        fn build_ready(self: Pin<&mut AurReview>, spec: QString);
    }

    impl cxx_qt::Threading for AurReview {}
}

use core::pin::Pin;
use cxx_qt::{CxxQtType, Threading};
use cxx_qt_lib::QString;
use howlstore_core::aur::{aur_build_order, aur_build_script, chroot_pacman_conf, dependency_name, srcinfo_dependencies};
use howlstore_core::review::{load_reviewed, review_flags, review_unchanged, save_reviewed, sort_flags, AurInfo, Flag, Level, ReviewSnapshot};
use howlstore_system::activity::find_executable;
use howlstore_system::aur_remote::{aur_info, missing_from_repos, prepare_aur, PreparedReview};
use howlstore_system::{command, paths, update_check::System};
use serde_json::json;
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::time::Duration;

/// More than this many AUR packages for one install is a sign to build by hand.
const MOST_PACKAGES: usize = 8;

struct Current {
    name: String,
    base: String,
    prepared: PreparedReview,
    aur_names: Vec<String>,
}

struct Plan {
    /// The packages asked for; the others are AUR packages they need
    roots: Vec<String>,
    title: String,
    reinstall: bool,
    update: bool,
    /// Each package to review, and the one that needs it (`None` for one asked for)
    queue: VecDeque<(String, Option<String>)>,
    seen: Vec<String>,
    needs: HashMap<String, Vec<String>>,
    files: HashMap<String, ReviewSnapshot>,
    current: Option<Current>,
}

#[derive(Default)]
pub struct AurReviewRust {
    busy: bool,
    review: QString,
    plan: Option<Plan>,
    /// Build folders of operations already handed over; they must outlive the build.
    building: Vec<ReviewSnapshot>,
}

fn reviewed_dir() -> std::path::PathBuf {
    paths::app_data().join("reviewed")
}

fn date(seconds: Option<i64>) -> Option<String> {
    seconds.map(howlstore_system::http::iso_date)
}

fn facts(info: &AurInfo) -> String {
    let mut lines = vec![format!("Package: {}{}", info.name, if info.base != info.name { format!(" (built from {})", info.base) } else { String::new() })];
    lines.push(format!("Maintainer: {}", if info.maintainer.is_empty() { "none (orphaned)" } else { &info.maintainer }));
    lines.push(format!("Votes: {} · popularity {:.2}", info.votes, info.popularity));
    if let Some(d) = date(info.first_submitted) {
        lines.push(format!("First submitted: {d}"));
    }
    if let Some(d) = date(info.last_modified) {
        lines.push(format!("Last updated: {d}"));
    }
    if let Some(d) = date(info.out_of_date) {
        lines.push(format!("Flagged out of date: {d}"));
    }
    lines.join("\n")
}

/// A package younger than this has had little time to be looked at by others.
const NEW_PACKAGE_DAYS: i64 = 14;

/// Flags from what the AUR knows about the package: nobody maintains it, it is flagged out of date, or it is brand new.
/// `now`: seconds since the Unix epoch.
fn info_flags(info: &AurInfo, now: i64) -> Vec<Flag> {
    let mut flags = Vec::new();
    if info.maintainer.is_empty() {
        flags.push(Flag::new(Level::Warning, "No one maintains this package (orphaned): nobody checks changes to it.".into()));
    }
    if let Some(d) = date(info.out_of_date) {
        flags.push(Flag::new(Level::Note, format!("Flagged out of date on {d}: it may build an old version.")));
    }
    if let Some(first) = info.first_submitted.filter(|first| now - first < NEW_PACKAGE_DAYS * 86_400) {
        let text =
            format!("First submitted on {}, less than {NEW_PACKAGE_DAYS} days ago: few people have looked at it yet.", date(Some(first)).unwrap_or_default());
        flags.push(Flag::new(Level::Warning, text));
    }
    flags
}

fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// `diff -u` of two texts; empty when they are the same or diff is missing.
fn unified_diff(old: &str, new: &str) -> String {
    let Ok(dir) = tempfile::tempdir() else { return String::new() };
    let (a, b) = (dir.path().join("approved"), dir.path().join("current"));
    if std::fs::write(&a, old).is_err() || std::fs::write(&b, new).is_err() {
        return String::new();
    }
    command::run("diff", &["-u", &a.to_string_lossy(), &b.to_string_lossy()], Duration::from_secs(5)).stdout
}

/// Downloads and reads one package's build files: everything the review dialog shows. Errors are (title, message).
fn prepare(name: &str, who: &str, failure: &str) -> Result<(Current, serde_json::Value), (String, String)> {
    let info = aur_info(&System, name).map_err(|e| (failure.to_string(), format!("{who}: {e}")))?;
    let prepared = prepare_aur(&System, &paths::cache(), &info.base).map_err(|e| (format!("Cannot review {name}"), e))?;
    let srcinfo = prepared.snapshot.path().and_then(|p| std::fs::read_to_string(p.join(".SRCINFO")).ok()).unwrap_or_default();
    let dependencies = srcinfo_dependencies(&srcinfo);
    let refs: Vec<&str> = dependencies.iter().map(String::as_str).collect();
    let mut aur_names: Vec<String> = Vec::new();
    for missing in missing_from_repos(&System, &refs) {
        let dependency = dependency_name(&missing).to_string();
        if !aur_names.contains(&dependency) {
            aur_names.push(dependency);
        }
    }
    let text = match load_reviewed(&reviewed_dir(), &info.base) {
        Some((_, previous)) if !previous.is_empty() => match unified_diff(&previous, &prepared.recipe) {
            changes if changes.is_empty() => format!("No changes since you approved this recipe last time.\n\n{}", prepared.recipe),
            changes => format!("Changes since you approved this recipe last time:\n\n{changes}\n\n══════ Full recipe ══════\n{}", prepared.recipe),
        },
        _ => prepared.recipe.clone(),
    };
    let mut flags = info_flags(&info, now());
    flags.extend(review_flags(&prepared.recipe, &info.url));
    sort_flags(&mut flags);
    let shown = json!({ "who": who, "facts": facts(&info), "flags": flags, "text": text, "needs": aur_names });
    Ok((Current { name: name.to_string(), base: info.base, prepared, aur_names }, shown))
}

impl qobject::AurReview {
    fn start(mut self: Pin<&mut Self>, name: &QString, title: &QString, reinstall: bool) {
        if self.rust().busy || self.rust().plan.is_some() || !self.as_mut().has_chroot_tools() {
            return;
        }
        self.begin(vec![name.to_string()], title.to_string(), reinstall, false);
    }

    fn start_updates(mut self: Pin<&mut Self>, names: &QString, devel: bool) {
        if self.rust().busy || self.rust().plan.is_some() || !self.as_mut().has_chroot_tools() {
            return;
        }
        let names: Vec<String> = serde_json::from_str(&names.to_string()).unwrap_or_default();
        self.as_mut().set_busy(true);
        let thread = self.qt_thread();
        std::thread::spawn(move || {
            let mut roots: Vec<String> = names.into_iter().filter(|n| howlstore_core::packages::valid_package_name(n)).collect();
            if devel {
                // paru asks each development package's project for new commits; their version alone does not change
                let out = command::run("paru", &["-Qua", "--devel"], Duration::from_secs(300));
                for entry in howlstore_core::updates::parse_arch_updates(&out.stdout, "AUR") {
                    if !roots.contains(&entry.id) {
                        roots.push(entry.id);
                    }
                }
            }
            let _ = thread.queue(move |mut review| {
                review.as_mut().set_busy(false);
                if !roots.is_empty() {
                    // Development packages without new commits leave nothing to do
                    review.begin(roots, "AUR packages".into(), false, true);
                }
            });
        });
    }

    /// The tools that build in a clean chroot; tells the person what to install when one is missing.
    fn has_chroot_tools(self: Pin<&mut Self>) -> bool {
        if ["mkarchroot", "makechrootpkg", "arch-nspawn"].iter().all(|tool| find_executable(tool).is_some()) {
            return true;
        }
        self.failed(
            QString::from("Clean chroot tools missing"),
            QString::from("AUR packages are built in a clean chroot with the tools of the devtools package.\n\nInstall it, then try again:\n\nsudo pacman -S --needed devtools"),
        );
        false
    }

    fn begin(mut self: Pin<&mut Self>, roots: Vec<String>, title: String, reinstall: bool, update: bool) {
        self.as_mut().rust_mut().plan = Some(Plan {
            queue: roots.iter().map(|r| (r.clone(), None)).collect(),
            seen: roots.clone(),
            roots,
            title,
            reinstall,
            update,
            needs: HashMap::new(),
            files: HashMap::new(),
            current: None,
        });
        self.next();
    }

    /// Reviews the next queued package, or hands over the build when none is left.
    fn next(mut self: Pin<&mut Self>) {
        let step = {
            let mut rust = self.as_mut().rust_mut();
            rust.plan.as_mut().map(|plan| {
                plan.queue.pop_front().map(|(name, parent)| {
                    let who = parent.map_or_else(|| name.clone(), |parent| format!("{name} (needed by {parent})"));
                    let failure = if plan.update { "Cannot update the AUR packages".to_string() } else { format!("Cannot install {}", plan.title) };
                    (name, who, failure)
                })
            })
        };
        let Some(step) = step else { return };
        let Some((name, who, failure)) = step else {
            self.build();
            return;
        };
        self.as_mut().set_busy(true);
        let thread = self.qt_thread();
        std::thread::spawn(move || {
            let result = prepare(&name, &who, &failure);
            let _ = thread.queue(move |mut review| {
                review.as_mut().set_busy(false);
                if review.rust().plan.is_none() {
                    return; // Cancelled meanwhile
                }
                match result {
                    Ok((current, shown)) => {
                        review.as_mut().rust_mut().plan.as_mut().expect("checked").current = Some(current);
                        review.set_review(QString::from(&shown.to_string()));
                    }
                    Err((title, message)) => {
                        review.as_mut().rust_mut().plan = None;
                        review.failed(QString::from(&title), QString::from(&message));
                    }
                }
            });
        });
    }

    fn approve(mut self: Pin<&mut Self>) {
        let Some(current) = self.as_mut().rust_mut().plan.as_mut().and_then(|p| p.current.take()) else { return };
        self.as_mut().set_review(QString::default());
        if let Err(message) = review_unchanged(&current.prepared.snapshot) {
            self.as_mut().rust_mut().plan = None;
            self.failed(QString::from("Build files changed"), QString::from(&message));
            return;
        }
        save_reviewed(&reviewed_dir(), &current.base, &current.prepared.commit, &current.prepared.recipe);
        let too_many = {
            let mut rust = self.as_mut().rust_mut();
            let plan = rust.plan.as_mut().expect("checked above");
            for need in &current.aur_names {
                if !plan.seen.contains(need) {
                    plan.seen.push(need.clone());
                    plan.queue.push_back((need.clone(), Some(current.name.clone())));
                }
            }
            plan.needs.insert(current.name.clone(), current.aur_names);
            plan.files.insert(current.name, current.prepared.snapshot);
            // The packages asked for do not count: an update can list many
            (plan.seen.len() - plan.roots.len() > MOST_PACKAGES).then(|| plan.title.clone())
        };
        if let Some(what) = too_many {
            self.as_mut().rust_mut().plan = None;
            self.failed(
                QString::from("Too many AUR dependencies"),
                QString::from(&format!("{what} need more than {MOST_PACKAGES} other AUR packages. Build them by hand.")),
            );
            return;
        }
        self.next();
    }

    fn cancel(mut self: Pin<&mut Self>) {
        self.as_mut().rust_mut().plan = None;
        self.set_review(QString::default());
    }

    fn build(mut self: Pin<&mut Self>) {
        let Some(plan) = self.as_mut().rust_mut().plan.take() else { return };
        match build_spec(&plan) {
            Ok(spec) => {
                self.as_mut().rust_mut().building.extend(plan.files.into_values());
                self.build_ready(QString::from(&spec.to_string()));
            }
            Err((title, message)) => self.failed(QString::from(&title), QString::from(&message)),
        }
    }
}

fn build_spec(plan: &Plan) -> Result<serde_json::Value, (String, String)> {
    let mut items = Vec::new();
    let mut order: Vec<String> = Vec::new();
    for root in &plan.roots {
        for name in aur_build_order(root, &plan.needs) {
            if !order.contains(&name) {
                order.push(name);
            }
        }
    }
    for name in order {
        let snapshot = plan.files.get(&name).cloned().unwrap_or_default();
        review_unchanged(&snapshot).map_err(|e| ("Build files changed".to_string(), format!("{name}: {e}")))?;
        items.push(format!("{name}\t{}", snapshot.path().expect("reviewed").display()));
    }
    // The chroot copies your pacman.conf, so multilib and CachyOS repositories resolve; only the exact built packages are installed, as root.
    let chroot = paths::cache().join("chroot");
    let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    let conf = chroot_pacman_conf(&read("/etc/pacman.conf"), read);
    howlstore_system::http::save(&chroot.join("pacman.conf"), conf.as_bytes())
        .map_err(|e| ("Cannot prepare the build".to_string(), format!("Cannot write {}/pacman.conf: {e}", chroot.display())))?;
    let root_dir = plan.files.get(&plan.roots[0]).and_then(ReviewSnapshot::path).unwrap_or_else(|| Path::new("/").to_path_buf());
    // The script installs the files it built, each inside the folder of its package; it names them with realpath
    let folders: Vec<String> = items
        .iter()
        .filter_map(|item| item.split_once('\t'))
        .map(|(_, folder)| std::fs::canonicalize(folder).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| folder.to_string()))
        .collect();
    let root_steps = [howlstore_core::keeper::Allow::Files { verb: "install-files".into(), flags: vec!["--needed".into(), "--deps".into()], dirs: folders }];
    let mut args = vec!["-c".to_string(), aur_build_script().to_string(), "howl-store-aur".into(), plan.roots.join(" ")];
    args.push(if plan.reinstall { String::new() } else { "--needed".into() });
    args.push(chroot.to_string_lossy().into_owned());
    args.extend(items);
    Ok(json!({
        "title": if plan.update && plan.roots.len() == 1 { format!("Update {}", plan.roots[0]) } else if plan.update { "Update AUR packages".to_string() } else { format!("Install {} from the AUR", plan.title) },
        "program": "bash",
        "args": args,
        "cwd": root_dir,
        "steps": ["Prepare", "Download", "Build", "Install"],
        "stepMarkers": ["", "Retrieving sources", "Making package", "Installing package"],
        "rootSteps": root_steps,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_from_aur_info() {
        let day = 86_400;
        let now = 1_800_000_000;
        let fine = AurInfo { maintainer: "someone".into(), first_submitted: Some(now - 400 * day), ..AurInfo::default() };
        assert!(info_flags(&fine, now).is_empty());
        let risky = AurInfo { out_of_date: Some(now - day), first_submitted: Some(now - 3 * day), ..AurInfo::default() };
        let levels: Vec<Level> = info_flags(&risky, now).iter().map(|flag| flag.level).collect();
        assert_eq!(levels, [Level::Warning, Level::Note, Level::Warning]);
        assert!(info_flags(&risky, now)[2].text.starts_with("First submitted on 2027-01-12, less than 14 days ago"));
        // A package without a submission date is not called new.
        assert_eq!(info_flags(&AurInfo { maintainer: "someone".into(), ..AurInfo::default() }, now), []);
    }
}
