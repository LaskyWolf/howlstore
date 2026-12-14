//! The object the QML pages talk to. Lists go to QML as JSON text: QML parses it into plain arrays, which keeps the
//! bridge small. Slow work runs on a thread and hands its result back to the window's thread.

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
        /// JSON array of the operations of this session
        #[qproperty(QString, activity)]
        #[qproperty(bool, busy)]
        /// JSON array of installed apps
        #[qproperty(QString, installed)]
        #[qproperty(bool, installed_loading)]
        /// Problems of the last loads, one per line
        #[qproperty(QString, problems)]
        /// While one password unlocks the store: when that ends, in milliseconds since 1970; otherwise 0
        #[qproperty(i64, unlocked_until)]
        type Store = super::StoreRust;

        /// Reads the jobs' new output and starts what the queue allows; QML calls it while `busy` or unlocked.
        #[qinvokable]
        fn tick(self: Pin<&mut Store>);

        /// Takes a waiting operation out of the queue. False once it has started.
        #[qinvokable]
        fn cancel(self: Pin<&mut Store>, id: i32) -> bool;

        #[qinvokable]
        fn clear_ended(self: Pin<&mut Store>);

        /// Ends the unlock now: the next operation that needs root asks for the password again.
        #[qinvokable]
        fn lock(self: Pin<&mut Store>);

        /// The whole output of one operation so far.
        #[qinvokable]
        fn job_log(self: &Store, id: i32) -> QString;

        #[qinvokable]
        fn load_installed(self: Pin<&mut Store>);

        /// Queues a package operation. `lane`: "exclusive", "pacman", "flatpak" or "appimage". `spec`: JSON
        /// {"title", "program", "args": [...], "steps": [...] (optional), "cwd" (optional), "stepMarkers": [...] (optional,
        /// one text per step that shows the step was reached)}. Returns the operation's id,
        /// or 0 when it was refused; `notice` then says why.
        #[qinvokable]
        fn queue_job(self: Pin<&mut Store>, lane: &QString, spec: &QString) -> i32;

        /// Once per run: when the running kernel's files are gone (a new kernel was installed), a desktop notification
        /// offers a restart; `reboot_asked` follows when the person picks it, `reboot_needed` when no notification can be shown.
        #[qinvokable]
        fn check_reboot(self: Pin<&mut Store>);

        #[qinvokable]
        fn reboot(self: &Store);

        #[qsignal]
        fn reboot_asked(self: Pin<&mut Store>);

        #[qsignal]
        fn reboot_needed(self: Pin<&mut Store>);

        /// The operation that copies AppImages into the app menu, for `queueJob("appimage", ...)`. `files`: JSON array of paths.
        #[qinvokable]
        fn import_app_images_job(self: &Store, files: &QString) -> QString;

        /// A message for the person: a refused operation and the like.
        #[qsignal]
        fn notice(self: Pin<&mut Store>, text: QString);

        #[qsignal]
        fn job_ended(self: Pin<&mut Store>, id: i32, code: i32);
    }

    impl cxx_qt::Threading for Store {}
}

use core::pin::Pin;
use cxx_qt::{CxxQtType, Threading};
use cxx_qt_lib::QString;
use howlstore_core::appimage_import::has_undescribed;
use howlstore_core::jobs::JobSpec;
use howlstore_core::queue::Lane;
use howlstore_system::activity::{lane_name, Activity, Status};
use howlstore_system::keeper::{Unlock, UnlockEvent};
use howlstore_system::{installed, paths, update_check::System};
use serde_json::json;

pub struct StoreRust {
    activity: QString,
    busy: bool,
    installed: QString,
    installed_loading: bool,
    problems: QString,
    unlocked_until: i64,
    jobs: Activity,
    reboot_checked: bool,
    /// The running unlock: asking for the password, or serving
    unlock: Option<Unlock>,
    /// The unlocked helper failed to start in this run: root steps ask with pkexec one by one
    keeper_failed: bool,
}

impl Default for StoreRust {
    fn default() -> Self {
        let mut jobs = Activity::new(paths::app_data());
        if keeper_installed() {
            jobs.use_keeper(howlstore_core::keeper::SHIM_DIR);
        }
        Self {
            activity: QString::from(&activity_json(&jobs)),
            busy: jobs.busy(),
            installed: QString::from("[]"),
            installed_loading: false,
            problems: QString::default(),
            unlocked_until: 0,
            jobs,
            reboot_checked: false,
            unlock: None,
            keeper_failed: false,
        }
    }
}

impl StoreRust {
    /// Starts the unlock when an operation waits for the password and none runs.
    fn start_unlock(&mut self) {
        if self.unlock.is_some() || !self.jobs.needs_password() {
            return;
        }
        // Started by the store itself, so polkit asks the store's own agent (the password window of the job)
        let started = if self.keeper_failed { None } else { Unlock::start(&howlstore_core::jobs::root_helper()).ok() };
        match started {
            Some(unlock) => self.unlock = Some(unlock),
            None => self.jobs.release(true),
        }
    }

    /// Applies one event of the running unlock. Returns the new `unlockedUntil` when it changes.
    fn follow_unlock(&mut self, event: UnlockEvent) -> Option<i64> {
        match event {
            UnlockEvent::Ready(lasts) => {
                let orders = self.unlock.as_ref().map(Unlock::orders);
                self.jobs.set_unlocked(orders);
                return Some(chrono::Utc::now().timestamp_millis() + lasts.as_millis() as i64);
            }
            UnlockEvent::Refused => {
                self.unlock = None;
                self.jobs.release(false);
            }
            UnlockEvent::Failed(code) => {
                eprintln!("howl-store: the unlocked root helper ended with {code}; each step asks for the password");
                self.unlock = None;
                self.keeper_failed = true;
                self.jobs.release(true);
            }
            UnlockEvent::Ended => {
                self.unlock = None;
                self.jobs.set_unlocked(None);
                return Some(0);
            }
        }
        None
    }
}

fn activity_json(jobs: &Activity) -> String {
    let records: Vec<_> = jobs
        .records()
        .iter()
        .rev() // Newest first
        .map(|r| {
            let (state, code) = match r.status {
                Status::Waiting => ("waiting", 0),
                Status::Password => ("password", 0),
                Status::Running => ("running", 0),
                Status::Ended(code) => (if code == 0 { "done" } else { "failed" }, code),
                Status::Cancelled => ("cancelled", 0),
            };
            let last_line = r.log.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
            json!({
                "id": r.id, "title": r.title, "lane": lane_name(r.lane), "state": state, "code": code,
                "step": r.step(), "steps": r.steps, "lastLine": last_line,
            })
        })
        .collect();
    serde_json::Value::from(records).to_string()
}

fn parse_lane(lane: &str) -> Result<Lane, String> {
    match lane {
        "exclusive" => Ok(Lane::Exclusive),
        "pacman" => Ok(Lane::Pacman),
        "flatpak" => Ok(Lane::Flatpak),
        "appimage" => Ok(Lane::AppImage),
        other => Err(format!("Unknown lane {other}")),
    }
}

/// pkexec of the root helper: that one step, exactly
fn allow_helper_step(spec: &mut JobSpec) {
    let runs_helper = spec.program.as_os_str() == "pkexec" && spec.args.first().is_some_and(|h| *h == howlstore_core::jobs::root_helper());
    if runs_helper && spec.args.len() > 1 {
        spec.root_steps.push(howlstore_core::keeper::Allow::Exact(spec.args[1..].to_vec()));
    }
}

fn parse_job(lane: &str, spec: &str) -> Result<(Lane, JobSpec), String> {
    let lane = parse_lane(lane)?;
    let value: serde_json::Value = serde_json::from_str(spec).map_err(|e| format!("Invalid operation: {e}"))?;
    let strings = |key: &str| -> Vec<String> { value[key].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect() };
    let text = |key: &str| value[key].as_str().unwrap_or("").to_string();
    let mut spec = JobSpec {
        title: text("title"),
        program: text("program").into(),
        args: strings("args"),
        steps: strings("steps"),
        cwd: Some(text("cwd")).filter(|c| !c.is_empty()).map(Into::into),
        env: Vec::new(),
        root_steps: serde_json::from_value(value["rootSteps"].clone()).unwrap_or_default(),
    };
    allow_helper_step(&mut spec);
    if spec.title.is_empty() || spec.program.as_os_str().is_empty() {
        return Err("Invalid operation: title and program are needed".into());
    }
    Ok((lane, spec))
}

impl qobject::Store {
    fn publish(mut self: Pin<&mut Self>) {
        let text = QString::from(&activity_json(&self.rust().jobs));
        if *self.activity() != text {
            self.as_mut().set_activity(text);
        }
        let busy = self.rust().jobs.busy();
        self.set_busy(busy);
    }

    fn tick(mut self: Pin<&mut Self>) {
        self.as_mut().tick_unlock();
        let ended = self.as_mut().rust_mut().jobs.tick();
        self.as_mut().publish();
        for id in ended {
            let code = match self.rust().jobs.record(id).map(|r| r.status) {
                Some(Status::Ended(code)) => code,
                _ => -1,
            };
            self.as_mut().job_ended(id as i32, code);
        }
    }

    /// Starts the unlock when an operation waits for the password, and follows it.
    fn tick_unlock(mut self: Pin<&mut Self>) {
        let until = {
            let mut rust = self.as_mut().rust_mut();
            let rust = &mut *rust;
            rust.start_unlock();
            let Some(event) = rust.unlock.as_mut().and_then(Unlock::poll) else { return };
            rust.follow_unlock(event)
        };
        if let Some(until) = until {
            self.set_unlocked_until(until);
        }
    }

    fn lock(mut self: Pin<&mut Self>) {
        if let Some(unlock) = self.as_mut().rust_mut().unlock.as_mut() {
            unlock.lock();
        }
    }

    fn cancel(mut self: Pin<&mut Self>, id: i32) -> bool {
        let cancelled = self.as_mut().rust_mut().jobs.cancel(id as u64);
        self.publish();
        cancelled
    }

    fn clear_ended(mut self: Pin<&mut Self>) {
        self.as_mut().rust_mut().jobs.clear_ended();
        self.publish();
    }

    fn queue_job(mut self: Pin<&mut Self>, lane: &QString, spec: &QString) -> i32 {
        let markers = serde_json::from_str::<serde_json::Value>(&spec.to_string())
            .ok()
            .and_then(|v| serde_json::from_value::<Vec<String>>(v["stepMarkers"].clone()).ok());
        let result = parse_job(&lane.to_string(), &spec.to_string()).and_then(|(lane, spec)| self.as_mut().rust_mut().jobs.push(lane, spec));
        if let (Ok(id), Some(markers)) = (&result, markers) {
            self.as_mut().rust_mut().jobs.set_markers(*id, markers);
        }
        self.as_mut().publish();
        match result {
            Ok(id) => id as i32,
            Err(message) => {
                self.notice(QString::from(&message));
                0
            }
        }
    }

    fn check_reboot(mut self: Pin<&mut Self>) {
        if self.rust().reboot_checked || !reboot_needed(howlstore_system::system::current().family) {
            return;
        }
        self.as_mut().rust_mut().reboot_checked = true;
        let thread = self.qt_thread();
        std::thread::spawn(move || {
            // --wait keeps the notification's button working and prints the action picked
            let picked = std::process::Command::new("notify-send")
                .args(["--app-name=HowlStore", "--icon=system-reboot", "--hint=string:desktop-entry:io.github.laskywolf.HowlStore"])
                .args([
                    "--action=restart=Restart now",
                    "--wait",
                    "Restart to finish the update",
                    "A new kernel or system library was installed. Restart when you are ready.",
                ])
                .output();
            let _ = thread.queue(move |store| match picked {
                Ok(out) if out.status.success() => {
                    if String::from_utf8_lossy(&out.stdout).trim() == "restart" {
                        store.reboot_asked();
                    }
                }
                _ => store.reboot_needed(),
            });
        });
    }

    fn reboot(&self) {
        let _ = std::process::Command::new("systemctl").arg("reboot").spawn();
    }

    fn import_app_images_job(&self, files: &QString) -> QString {
        let files: Vec<String> = serde_json::from_str(&files.to_string()).unwrap_or_default();
        let program = std::env::current_exe().map(|p| p.to_string_lossy().trim_end_matches(" (deleted)").to_string()).unwrap_or_else(|_| "howl-store".into());
        let name = |f: &String| std::path::Path::new(f).file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let title = if files.len() == 1 { format!("Install {}", name(&files[0])) } else { format!("Install {} files", files.len()) };
        let args: Vec<&str> = files.iter().flat_map(|f| ["--import-appimage", f.as_str()]).collect();
        QString::from(
            &json!({
                "title": title, "program": program, "args": args,
                "steps": ["Prepare", "Copy", "Add to menu"], "stepMarkers": ["", "==> Copying", "==> Adding to the app menu"],
            })
            .to_string(),
        )
    }

    fn job_log(&self, id: i32) -> QString {
        QString::from(self.rust().jobs.record(id as u64).map(|r| r.log.as_str()).unwrap_or(""))
    }

    fn load_installed(mut self: Pin<&mut Self>) {
        if self.rust().installed_loading {
            return;
        }
        self.as_mut().set_installed_loading(true);
        let thread = self.qt_thread();
        std::thread::spawn(move || {
            // Reading them in a process of its own: a damaged AppImage cannot take the store down
            if has_undescribed(&howlstore_system::paths::data_home()) {
                let _ = std::process::Command::new("/proc/self/exe").arg("--describe-appimages").status();
            }
            let found = installed::load(&System, howlstore_system::appstream::Language::from_environment().code());
            let apps: Vec<_> = found
                .apps
                .iter()
                .map(|a| {
                    json!({
                        "id": a.id, "name": a.name, "summary": a.summary, "version": a.version, "source": a.source,
                        "icon": a.icon, "launcher": a.launcher, "remote": a.remote, "scope": a.scope, "path": a.path,
                    })
                })
                .collect();
            let text = serde_json::Value::from(apps).to_string();
            let problems = found.problems.join("\n");
            let _ = thread.queue(move |mut store| {
                store.as_mut().set_installed(QString::from(&text));
                store.as_mut().set_problems(QString::from(&problems));
                store.set_installed_loading(false);
            });
        });
    }
}

/// The unlocked root helper serves only the installed store and helper; a build run from the source tree asks with
/// pkexec for each step.
fn keeper_installed() -> bool {
    let exe_named_store = std::env::current_exe().is_ok_and(|exe| exe.file_name().is_some_and(|n| n == "howl-store"));
    exe_named_store
        && std::path::Path::new(howlstore_core::keeper::KEEPER).is_file()
        && std::path::Path::new(howlstore_core::keeper::SHIM_DIR).join("pkexec").is_file()
        && howlstore_core::jobs::root_helper() == "/usr/lib/howlstore/howlstore-root"
}

/// A new kernel or core library waits for a restart. Arch: the running kernel's modules were removed by the upgrade.
/// Debian: the packages wrote /run/reboot-required. Fedora: `needs-restarting -r` (dnf-utils) exits with 1.
fn reboot_needed(family: howlstore_core::distro::Family) -> bool {
    use howlstore_core::distro::Family;
    match family {
        Family::Arch => {
            let release = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
            let modules = std::path::Path::new("/usr/lib/modules");
            modules.is_dir() && !modules.join(release.trim()).join("vmlinuz").exists()
        }
        Family::Deb => std::path::Path::new("/run/reboot-required").exists(),
        Family::Rpm => std::process::Command::new("needs-restarting").arg("-r").output().is_ok_and(|out| out.status.code() == Some(1)),
        Family::Other => false,
    }
}
