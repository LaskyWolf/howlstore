//! `howlstore-root serve` runs this as root, started by `pkexec` from the store. It serves the store's root steps for
//! ten minutes, or until the store closes its stdin or ends. It prints `ready SECONDS` once callers can connect.
//! Its stdin carries the store's allowances: it runs only the steps of jobs the store started, each once.

use howlstore_core::keeper::{parse_uids, socket_path, LIFETIME};
use howlstore_system::keeper::{follow_orders, Allowances, Keeper};
use std::fs;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// The store's executable as a caller must show it. Every build accepts only the installed store.
const STORE: &str = "/usr/bin/howl-store";
const RUN_DIR: &str = "/run/howlstore";

fn fail(reason: &str) -> ExitCode {
    eprintln!("howlstore-keeper: {reason}");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    // Before any thread starts: files made from here on are private
    unsafe { libc::umask(0o077) };
    if unsafe { libc::geteuid() } != 0 {
        return fail("must run as root, through pkexec");
    }
    let Some(uid) = std::env::var("PKEXEC_UID").ok().and_then(|v| v.parse::<u32>().ok()) else {
        return fail("PKEXEC_UID is missing: start me with pkexec");
    };
    let store_pid = unsafe { libc::getppid() } as u32;
    let Ok(exe) = fs::read_link(format!("/proc/{store_pid}/exe")) else { return fail("cannot see the process that started me") };
    let store_exe = PathBuf::from(exe.to_string_lossy().trim_end_matches(" (deleted)"));
    if store_exe != std::path::Path::new(STORE) {
        return fail(&format!("started by {}, not by {STORE}", store_exe.display()));
    }
    // From status, not the owner of /proc/<pid>: the store makes itself non-dumpable, which hands that folder to root
    let uids = fs::read_to_string(format!("/proc/{store_pid}/status")).ok().and_then(|s| parse_uids(&s));
    if uids != Some([uid; 4]) {
        return fail("the process that started me belongs to another user");
    }
    let Ok(me) = std::env::current_exe() else { return fail("cannot find my own path") };
    let helper = me.with_file_name("howlstore-root");
    let _ = fs::DirBuilder::new().mode(0o755).create(RUN_DIR);
    match fs::symlink_metadata(RUN_DIR) {
        Ok(m) if m.is_dir() && m.uid() == 0 && m.permissions().mode() & 0o022 == 0 => {}
        _ => return fail(&format!("{RUN_DIR} must be a directory that only root can change")),
    }
    // The umask above made it 0700; the user must pass through it to reach their socket
    if let Err(e) = fs::set_permissions(RUN_DIR, fs::Permissions::from_mode(0o755)) {
        return fail(&format!("cannot open {RUN_DIR} to its users: {e}"));
    }
    let keeper = Keeper { helper, uid, store_pid, store_exe, socket: socket_path(uid), lifetime: LIFETIME };
    // The store sends allowances on our stdin while it wants us; closing it ("Lock now", or the store quitting) stops us
    let stop = Arc::new(AtomicBool::new(false));
    let allowed = Arc::new(Allowances::default());
    let (flag, orders) = (stop.clone(), allowed.clone());
    std::thread::spawn(move || follow_orders(std::io::stdin().lock(), &orders, &flag));
    let served = keeper.serve(&stop, &allowed, || {
        let mut out = std::io::stdout();
        let _ = writeln!(out, "ready {}", LIFETIME.as_secs());
        let _ = out.flush();
    });
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(&e.to_string()),
    }
}
