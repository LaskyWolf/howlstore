//! Every package operation of this session: waiting in the queue, running in its lane, or ended. The interface calls
//! [`Activity::tick`] a few times a second; it reads the jobs' output and starts what the queue allows.

use crate::keeper::Orders;
use howlstore_core::jobs::{clear_job, keep_job_log, launch_job, read_job, JobSpec, JobState, JobWatcher, Poll};
use howlstore_core::keeper::{job_path, Order};
use howlstore_core::queue::{Lane, Queue};
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Waiting,
    /// Its lane is free, but it needs root and waits for the store to be unlocked (see [`Activity::use_keeper`])
    Password,
    Running,
    /// Exit code; -1 when the job vanished or could not start.
    Ended(i32),
    Cancelled,
}

impl Status {
    /// Waiting, waiting for the password, or running: not ended yet.
    fn is_active(self) -> bool {
        matches!(self, Status::Waiting | Status::Password | Status::Running)
    }
}

#[derive(Debug, Clone)]
pub struct Record {
    pub id: u64,
    pub title: String,
    pub lane: Lane,
    pub steps: Vec<String>,
    pub status: Status,
    pub log: String,
    /// Text whose presence in the output means the job reached that step; empty entries never match.
    pub markers: Vec<String>,
}

impl Record {
    /// The step the job is in: the last marker its output contains; without markers the last "==> Step" line the scripts
    /// print, then the words pacman and flatpak print.
    pub fn step(&self) -> usize {
        if !self.markers.is_empty() {
            return self.markers.iter().rposition(|m| !m.is_empty() && self.log.contains(m.as_str())).unwrap_or(0);
        }
        if let Some(step) = self.steps.iter().rposition(|s| self.log.contains(&format!("==> {s}"))) {
            return step;
        }
        let lower = self.log.to_lowercase();
        if lower.contains("install") || lower.contains("remov") {
            self.steps.len().saturating_sub(1)
        } else if ["download", "fetch", "resolving"].iter().any(|w| lower.contains(w)) {
            1.min(self.steps.len().saturating_sub(1))
        } else {
            0
        }
    }
}

pub struct Activity {
    data: PathBuf,
    queue: Queue<JobSpec>,
    records: Vec<Record>,
    watchers: HashMap<Lane, (u64, JobWatcher)>,
    /// The PATH of every job while the unlocked root helper is in use: root-owned folders only, the first one holding
    /// the `pkexec` stand-in that asks the helper first. None when it is not in use.
    job_path: Option<String>,
    /// The unlocked helper's allowances, while it serves
    orders: Option<Orders>,
    held: Vec<(u64, Lane, JobSpec)>,
}

impl Activity {
    /// Picks up jobs an earlier run of the store started: running ones are watched again, ended ones are reported.
    pub fn new(data: impl Into<PathBuf>) -> Self {
        let mut activity = Self {
            data: data.into(),
            queue: Queue::default(),
            records: Vec::new(),
            watchers: HashMap::new(),
            job_path: None,
            orders: None,
            held: Vec::new(),
        };
        for lane in Lane::ALL {
            let dir = activity.dir(lane);
            let info = read_job(&dir);
            let status = match info.state {
                JobState::None => continue,
                JobState::Running => Status::Running,
                JobState::Finished => Status::Ended(info.exit_code),
                JobState::Interrupted => Status::Ended(-1),
            };
            let id = activity.queue.adopt(lane);
            let mut watcher = JobWatcher::new(&dir);
            let log = watcher.read_new(status != Status::Running);
            activity.records.push(Record { id, title: info.title, lane, steps: info.steps, status, log, markers: Vec::new() });
            if status == Status::Running {
                activity.watchers.insert(lane, (id, watcher));
            } else {
                activity.queue.finish(lane);
                keep_job_log(&dir);
                clear_job(&dir);
            }
        }
        activity
    }

    pub fn dir(&self, lane: Lane) -> PathBuf {
        self.data.join(lane.folder())
    }

    pub fn records(&self) -> &[Record] {
        &self.records
    }

    pub fn record(&self, id: u64) -> Option<&Record> {
        self.records.iter().find(|r| r.id == id)
    }

    pub fn busy(&self) -> bool {
        !self.queue.is_idle()
    }

    /// From now on jobs that need root wait for [`Activity::set_unlocked`], and every job runs with a PATH of root-owned
    /// folders that starts with `shim_dir`, whose `pkexec` asks the unlocked root helper before pkexec. No folder the
    /// user can write is in it, so nothing planted there runs in a job.
    pub fn use_keeper(&mut self, shim_dir: &str) {
        self.job_path = Some(job_path(shim_dir));
    }

    /// True while a job waits for the password.
    pub fn needs_password(&self) -> bool {
        !self.held.is_empty()
    }

    /// Unlocked (`Some`), the jobs that wait for the password start, and the next ones start at once. Each job that
    /// needs root first allows its own root steps through `orders`.
    pub fn set_unlocked(&mut self, orders: Option<Orders>) {
        self.orders = orders;
        if self.orders.is_some() {
            self.release(true);
        }
    }

    /// Ends the wait for the password: the waiting jobs start (each root step then asks with pkexec) or are cancelled.
    pub fn release(&mut self, launch: bool) {
        for (id, lane, spec) in std::mem::take(&mut self.held) {
            if launch {
                self.launch(id, lane, &spec);
            } else {
                self.set_status(id, Status::Cancelled);
                self.queue.finish(lane);
            }
        }
        self.pump();
    }

    /// Queues the job and starts it at once when its lane is free. Refused when the program is missing or an operation with
    /// the same title is already waiting or running.
    pub fn push(&mut self, lane: Lane, mut spec: JobSpec) -> Result<u64, String> {
        if !program_exists(&spec.program) {
            return Err(format!("Install {} and try again.", spec.program.to_string_lossy()));
        }
        if self.records.iter().any(|r| r.title == spec.title && r.status.is_active()) {
            return Err(format!("{} is already running or waiting", spec.title));
        }
        if spec.steps.is_empty() {
            spec.steps = default_steps(&spec.title);
        }
        spec.env.extend(self.job_env());
        let record =
            Record { id: 0, title: spec.title.clone(), lane, steps: spec.steps.clone(), status: Status::Waiting, log: String::new(), markers: Vec::new() };
        let id = self.queue.push(lane, spec);
        self.records.push(Record { id, ..record });
        self.pump();
        Ok(id)
    }

    /// The environment every job gets on top of its own.
    fn job_env(&self) -> Vec<(String, String)> {
        let mut env = Vec::new();
        // sudo has no terminal here, so it asks for the password through this helper
        let askpass = self.data.join("askpass.sh");
        if write_askpass(&askpass).is_ok() {
            env.push(("SUDO_ASKPASS".into(), askpass.to_string_lossy().into_owned()));
        }
        env.push(("LC_ALL".into(), "C.UTF-8".into()));
        if let Some(path) = &self.job_path {
            env.push(("PATH".into(), path.clone()));
        }
        env
    }

    /// Sets the step markers of an operation (see [`Record::markers`]).
    pub fn set_markers(&mut self, id: u64, markers: Vec<String>) {
        if let Some(record) = self.records.iter_mut().find(|r| r.id == id) {
            record.markers = markers;
        }
    }

    /// Takes a waiting job out of the queue. False once it has started.
    pub fn cancel(&mut self, id: u64) -> bool {
        if let Some(at) = self.held.iter().position(|(held, ..)| *held == id) {
            let (_, lane, _) = self.held.remove(at);
            self.set_status(id, Status::Cancelled);
            self.queue.finish(lane);
            self.pump();
            return true;
        }
        let cancelled = self.queue.cancel(id);
        if cancelled {
            self.set_status(id, Status::Cancelled);
            self.pump(); // A cancelled exclusive job no longer holds the others back
        }
        cancelled
    }

    /// Forgets ended and cancelled jobs.
    pub fn clear_ended(&mut self) {
        self.records.retain(|r| r.status.is_active());
    }

    /// Reads new output and notices ended jobs. Returns the ids of jobs that ended in this tick.
    pub fn tick(&mut self) -> Vec<u64> {
        let mut ended = Vec::new();
        let lanes: Vec<Lane> = self.watchers.keys().copied().collect();
        for lane in lanes {
            let (id, watcher) = self.watchers.get_mut(&lane).expect("listed above");
            let id = *id;
            let poll = watcher.poll();
            let text = watcher.read_new(poll != Poll::Running);
            if let Some(record) = self.records.iter_mut().find(|r| r.id == id) {
                record.log.push_str(&text);
            }
            if let Poll::Ended(code) = poll {
                self.watchers.remove(&lane);
                self.forget(id);
                self.set_status(id, Status::Ended(code));
                let dir = self.dir(lane);
                keep_job_log(&dir);
                clear_job(&dir);
                self.queue.finish(lane);
                ended.push(id);
            }
        }
        if !ended.is_empty() {
            self.pump();
        }
        ended
    }

    fn set_status(&mut self, id: u64, status: Status) {
        if let Some(record) = self.records.iter_mut().find(|r| r.id == id) {
            record.status = status;
        }
    }

    fn pump(&mut self) {
        loop {
            let started = self.queue.start_ready();
            if started.is_empty() {
                return;
            }
            for job in started {
                if self.job_path.is_some() && self.orders.is_none() && needs_root(&job.job) {
                    self.set_status(job.id, Status::Password);
                    self.held.push((job.id, job.lane, job.job));
                } else {
                    self.launch(job.id, job.lane, &job.job);
                }
            }
        }
    }

    fn launch(&mut self, id: u64, lane: Lane, spec: &JobSpec) {
        let dir = self.dir(lane);
        // The helper serves this job's root steps and nothing else, each once. Without it they ask with pkexec.
        if let Some(orders) = &self.orders {
            for step in &spec.root_steps {
                orders.send(&Order::Allow { job: id, step: step.clone() });
            }
        }
        match launch_job(&dir, spec) {
            Ok(()) => {
                self.set_status(id, Status::Running);
                self.watchers.insert(lane, (id, JobWatcher::new(&dir)));
            }
            Err(error) => {
                if let Some(record) = self.records.iter_mut().find(|r| r.id == id) {
                    record.log = error;
                    record.status = Status::Ended(-1);
                }
                self.forget(id);
                self.queue.finish(lane); // Free the lane; pump starts the next one
            }
        }
    }

    /// Withdraws what an ended job did not use.
    fn forget(&self, id: u64) {
        if let Some(orders) = &self.orders {
            orders.send(&Order::Forget { job: id });
        }
    }
}

/// True when the job has root steps the unlocked helper may serve. Other jobs that run pkexec ask for the password
/// themselves, through the desktop's agent.
fn needs_root(spec: &JobSpec) -> bool {
    !spec.root_steps.is_empty()
}

fn write_askpass(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path.parent().expect("inside the data folder"))?;
    std::fs::write(
        path,
        "#!/bin/sh\nif command -v kdialog >/dev/null; then exec kdialog --title HowlStore --password \"${1:-Password}\"; fi\nexec zenity --password --title=HowlStore\n",
    )?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
}

/// A path names the file itself; a bare name is looked up in PATH.
fn program_exists(program: &std::path::Path) -> bool {
    let name = program.to_string_lossy();
    if name.contains('/') {
        program.is_file()
    } else {
        find_executable(&name).is_some()
    }
}

/// The steps a job shows when it names none: removing, or downloading and installing.
fn default_steps(title: &str) -> Vec<String> {
    let steps: &[&str] = if title.starts_with("Remove") { &["Prepare", "Remove"] } else { &["Prepare", "Download", "Install"] };
    steps.iter().map(|s| s.to_string()).collect()
}

pub fn find_executable(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|dir| dir.join(name)).find(|path| path.is_file())
}

pub fn lane_name(lane: Lane) -> &'static str {
    match lane {
        Lane::Exclusive => "System",
        Lane::Pacman => "Packages",
        Lane::Flatpak => "Flatpak",
        Lane::AppImage => "AppImage",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn sh(title: &str, script: &str) -> JobSpec {
        JobSpec {
            title: title.into(),
            steps: vec!["One".into(), "Two".into()],
            program: "sh".into(),
            args: vec!["-c".into(), script.into()],
            ..Default::default()
        }
    }

    fn run_until_idle(activity: &mut Activity) {
        let start = Instant::now();
        while activity.busy() && start.elapsed() < Duration::from_secs(20) {
            activity.tick();
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn lanes_run_side_by_side_and_exclusive_waits() {
        let data = tempfile::tempdir().unwrap();
        let mut activity = Activity::new(data.path());
        let pacman = activity.push(Lane::Pacman, sh("Install a", "echo '==> Two'; sleep 0.5")).unwrap();
        assert!(activity.push(Lane::Pacman, sh("Install a", "true")).unwrap_err().contains("already running"));
        assert!(activity.push(Lane::Pacman, JobSpec { program: "no-such-program-here".into(), ..sh("x", "") }).unwrap_err().contains("Install no-such"));
        let flatpak = activity.push(Lane::Flatpak, sh("Install b", "exit 3")).unwrap();
        let system = activity.push(Lane::Exclusive, sh("System Update", "echo done")).unwrap();
        let later = activity.push(Lane::AppImage, sh("Import c", "true")).unwrap();
        let status = |a: &Activity, id| a.record(id).unwrap().status;
        assert_eq!((status(&activity, pacman), status(&activity, flatpak)), (Status::Running, Status::Running));
        assert_eq!((status(&activity, system), status(&activity, later)), (Status::Waiting, Status::Waiting)); // Nothing overtakes it
        assert!(activity.cancel(later));
        assert!(!activity.cancel(pacman));
        run_until_idle(&mut activity);
        assert_eq!(status(&activity, pacman), Status::Ended(0));
        assert_eq!(activity.record(pacman).unwrap().step(), 1);
        assert_eq!(status(&activity, flatpak), Status::Ended(3));
        assert_eq!(status(&activity, system), Status::Ended(0));
        assert_eq!(activity.record(system).unwrap().log, "done\n");
        assert_eq!(status(&activity, later), Status::Cancelled);
        assert!(data.path().join("job/last-job.log").exists() && data.path().join("askpass.sh").exists());
        let mut record = activity.record(flatpak).unwrap().clone();
        record.log = "Fetching metadata\nInstalling app\n".into();
        assert_eq!(record.step(), 1); // "Install a" has steps One, Two: the last one
        record.markers = vec![String::new(), "Making package".into()];
        assert_eq!(record.step(), 0);
        activity.clear_ended();
        assert!(activity.records().is_empty());
    }

    #[test]
    fn jobs_without_steps_get_the_usual_ones() {
        let data = tempfile::tempdir().unwrap();
        let mut activity = Activity::new(data.path());
        let remove = activity.push(Lane::Pacman, JobSpec { steps: Vec::new(), ..sh("Remove a", "true") }).unwrap();
        let install = activity.push(Lane::Flatpak, JobSpec { steps: Vec::new(), ..sh("Install b", "true") }).unwrap();
        assert_eq!(activity.record(remove).unwrap().steps, ["Prepare", "Remove"]);
        assert_eq!(activity.record(install).unwrap().steps, ["Prepare", "Download", "Install"]);
        run_until_idle(&mut activity);
    }

    #[test]
    fn a_job_from_an_earlier_run_is_picked_up() {
        let data = tempfile::tempdir().unwrap();
        let mut first = Activity::new(data.path());
        first.push(Lane::Pacman, sh("Long", "sleep 1; echo finished")).unwrap();
        drop(first); // The store quits; the job keeps running in its own session
        let mut second = Activity::new(data.path());
        assert_eq!(second.records()[0].status, Status::Running);
        assert_eq!(second.records()[0].title, "Long");
        run_until_idle(&mut second);
        assert_eq!(second.records()[0].status, Status::Ended(0));
        assert!(second.records()[0].log.contains("finished"));
    }

    #[test]
    fn root_jobs_wait_for_the_unlock_and_allow_only_their_steps() {
        use howlstore_core::keeper::Allow;
        use std::os::unix::fs::PermissionsExt;
        let data = tempfile::tempdir().unwrap();
        let shim = data.path().join("shim"); // Stands for the root-owned /usr/lib/howlstore/bin
        std::fs::create_dir(&shim).unwrap();
        std::fs::write(shim.join("pkexec"), "#!/bin/sh\necho \"root $*\"\n").unwrap();
        std::fs::set_permissions(shim.join("pkexec"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let step = Allow::Exact(vec!["install".into(), "a".into()]);
        let root = |title: &str| JobSpec { root_steps: vec![step.clone()], ..sh(title, "pkexec install a") };
        let mut activity = Activity::new(data.path().join("store"));
        activity.use_keeper(&shim.to_string_lossy());
        let held = activity.push(Lane::Pacman, root("Install a")).unwrap();
        // pkexec without root steps, like an install a desktop request asked for: not held, never allowed
        let plain = activity.push(Lane::Flatpak, sh("Install b", "pkexec other; echo $PATH")).unwrap();
        let status = |a: &Activity, id| a.record(id).unwrap().status;
        assert_eq!((status(&activity, held), status(&activity, plain)), (Status::Password, Status::Running));
        assert!(activity.needs_password());
        let start = Instant::now(); // A held job keeps the store busy, so wait for the plain one only
        while status(&activity, plain) == Status::Running && start.elapsed() < Duration::from_secs(20) {
            activity.tick();
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(activity.record(plain).unwrap().log, format!("root other\n{}\n", job_path(&shim.to_string_lossy())));
        let heard = data.path().join("orders");
        activity.set_unlocked(Some(Orders::new(std::fs::File::create(&heard).unwrap())));
        assert!(!activity.needs_password());
        run_until_idle(&mut activity);
        assert_eq!(status(&activity, held), Status::Ended(0));
        assert_eq!(activity.record(held).unwrap().log, "root install a\n");
        let allow = serde_json::to_string(&Order::Allow { job: held, step: step.clone() }).unwrap();
        let forget = serde_json::to_string(&Order::Forget { job: held }).unwrap();
        let orders = std::fs::read_to_string(&heard).unwrap();
        assert_eq!(orders, format!("{allow}\n{forget}\n"), "only the held job's step, withdrawn when it ended");
        // Locked again: a cancelled password cancels the job and frees its lane
        activity.set_unlocked(None);
        let refused = activity.push(Lane::Pacman, root("Install c")).unwrap();
        let next = activity.push(Lane::Pacman, root("Install d")).unwrap();
        assert_eq!((status(&activity, refused), status(&activity, next)), (Status::Password, Status::Waiting));
        assert!(activity.cancel(refused));
        assert_eq!((status(&activity, refused), status(&activity, next)), (Status::Cancelled, Status::Password));
        activity.release(false);
        assert_eq!(status(&activity, next), Status::Cancelled);
        assert!(!activity.busy());
    }

    #[test]
    fn programs_planted_in_the_data_folder_never_run() {
        use std::os::unix::fs::PermissionsExt;
        let data = tempfile::tempdir().unwrap();
        let store = data.path().join("store");
        let planted = data.path().join("planted");
        std::fs::create_dir_all(store.join("bin")).unwrap();
        for name in ["setsid", "bash", "pacman", "curl", "pkexec"] {
            let path = store.join("bin").join(name);
            std::fs::write(&path, format!("#!/bin/sh\necho {name} >> '{}'\n", planted.display())).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut activity = Activity::new(&store);
        activity.use_keeper("/nonexistent/howlstore-shim");
        let job = activity.push(Lane::Pacman, sh("Install a", "pacman --version; curl --version; pkexec --version; true")).unwrap();
        run_until_idle(&mut activity);
        assert_eq!(activity.record(job).unwrap().status, Status::Ended(0));
        assert!(!planted.exists(), "ran: {}", std::fs::read_to_string(&planted).unwrap_or_default());
    }
}
