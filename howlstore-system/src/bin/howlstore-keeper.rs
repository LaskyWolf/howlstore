//! `howlstore-root serve` runs this as root, started by `pkexec` from the store. It serves the store's root steps for
//! ten minutes, or until the store closes its stdin or ends. It prints `ready SECONDS` once callers can connect.

use howlstore_core::keeper::{socket_path, LIFETIME};
use howlstore_system::keeper::Keeper;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// The store's executable as a caller must show it. Release builds accept only the installed store.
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
    if !cfg!(debug_assertions) && store_exe != std::path::Path::new(STORE) {
        return fail(&format!("started by {}, not by {STORE}", store_exe.display()));
    }
    if fs::metadata(format!("/proc/{store_pid}")).map(|m| m.uid()).ok() != Some(uid) {
        return fail("the process that started me belongs to another user");
    }
    let Ok(me) = std::env::current_exe() else { return fail("cannot find my own path") };
    let helper = me.with_file_name("howlstore-root");
    let _ = fs::DirBuilder::new().mode(0o755).create(RUN_DIR);
    match fs::symlink_metadata(RUN_DIR) {
        Ok(m) if m.is_dir() && m.uid() == 0 && m.permissions().mode() & 0o022 == 0 => {}
        _ => return fail(&format!("{RUN_DIR} must be a directory that only root can change")),
    }
    let keeper = Keeper { helper, uid, store_pid, store_exe, socket: socket_path(uid), lifetime: LIFETIME };
    // The store keeps our stdin open while it wants us; closing it ("Lock now", or the store quitting) stops us
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    std::thread::spawn(move || {
        let mut sink = [0u8; 64];
        while matches!(std::io::stdin().read(&mut sink), Ok(n) if n > 0) {}
        flag.store(true, Ordering::SeqCst);
    });
    let served = keeper.serve(&stop, || {
        let mut out = std::io::stdout();
        let _ = writeln!(out, "ready {}", LIFETIME.as_secs());
        let _ = out.flush();
    });
    match served {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(&e.to_string()),
    }
}
