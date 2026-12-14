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
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(reason) => fail(&reason),
    }
}

/// Every check, in this order, then the service. The first check that fails ends it.
fn run() -> Result<(), String> {
    if unsafe { libc::geteuid() } != 0 {
        return Err("must run as root, through pkexec".into());
    }
    let uid = std::env::var("PKEXEC_UID").ok().and_then(|v| v.parse::<u32>().ok()).ok_or("PKEXEC_UID is missing: start me with pkexec")?;
    let (store_pid, store_exe) = verified_store(uid)?;
    let me = std::env::current_exe().map_err(|_| "cannot find my own path")?;
    let helper = me.with_file_name("howlstore-root");
    prepare_run_dir()?;
    serve(Keeper { helper, uid, store_pid, store_exe, socket: socket_path(uid), lifetime: LIFETIME })
}

/// The process that started me (pkexec hands it over as the parent): its pid and executable, when it is the installed
/// store and runs as `uid` alone.
fn verified_store(uid: u32) -> Result<(u32, PathBuf), String> {
    let store_pid = unsafe { libc::getppid() } as u32;
    let exe = fs::read_link(format!("/proc/{store_pid}/exe")).map_err(|_| "cannot see the process that started me")?;
    let store_exe = PathBuf::from(exe.to_string_lossy().trim_end_matches(" (deleted)"));
    if store_exe != std::path::Path::new(STORE) {
        return Err(format!("started by {}, not by {STORE}", store_exe.display()));
    }
    // From status, not the owner of /proc/<pid>: the store makes itself non-dumpable, which hands that folder to root
    let uids = fs::read_to_string(format!("/proc/{store_pid}/status")).ok().and_then(|s| parse_uids(&s));
    if uids != Some([uid; 4]) {
        return Err("the process that started me belongs to another user".into());
    }
    Ok((store_pid, store_exe))
}

/// Makes [`RUN_DIR`] if needed, refuses it unless it is a real folder only root can change, and opens it to the users.
fn prepare_run_dir() -> Result<(), String> {
    let _ = fs::DirBuilder::new().mode(0o755).create(RUN_DIR);
    let root_only = fs::symlink_metadata(RUN_DIR).is_ok_and(|m| m.is_dir() && m.uid() == 0 && m.permissions().mode() & 0o022 == 0);
    if !root_only {
        return Err(format!("{RUN_DIR} must be a directory that only root can change"));
    }
    // The umask above made it 0700; the user must pass through it to reach their socket
    fs::set_permissions(RUN_DIR, fs::Permissions::from_mode(0o755)).map_err(|e| format!("cannot open {RUN_DIR} to its users: {e}"))
}

/// Serves until the store closes my stdin or the lifetime ends.
fn serve(keeper: Keeper) -> Result<(), String> {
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
    served.map_err(|e| e.to_string())
}
