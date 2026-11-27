//! The unlocked root helper's socket: the root side ([`Keeper::serve`]) and the store side ([`request`]).
//!
//! A request carries the arguments of one `howlstore-root` verb and the caller's stdout and stderr, so the helper's
//! output lands in the job's log as with pkexec. The keeper answers one byte, `R` (it runs the request) or `N` (not
//! served: the caller asks with pkexec instead), and after `R` the helper's exit code.
//!
//! Who may ask: a process of the same user, running the store's own executable, that descends from the store process
//! that started the keeper through processes of that user only. Another program of the user cannot become a child of the
//! store, so it cannot pass.

use howlstore_core::keeper::{decode, descends_from, encode, parse_stat, socket_path, MAX_REQUEST_BYTES};
use std::fs;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const RUNS: u8 = b'R';
const NOT_SERVED: u8 = b'N';

#[derive(Debug, Clone)]
pub struct Keeper {
    /// `howlstore-root`, run for every request
    pub helper: PathBuf,
    /// The user the store runs as
    pub uid: u32,
    /// The store process; callers must descend from it, and the keeper closes when it ends
    pub store_pid: u32,
    /// The executable a caller must run
    pub store_exe: PathBuf,
    pub socket: PathBuf,
    pub lifetime: Duration,
}

/// Parent pid and start time of a running process.
fn stat(pid: u32) -> Option<(u32, u64)> {
    parse_stat(&fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// (pid, uid) of the process at the other end of the socket, from the kernel.
fn peer(stream: &UnixStream) -> io::Result<(u32, u32)> {
    let mut cred: libc::ucred = unsafe { std::mem::zeroed() };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: cred and len describe a writable ucred, as SO_PEERCRED expects
    let done = unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut cred).cast(), &mut len) };
    if done != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((cred.pid as u32, cred.uid))
}

/// Sends `data` with open file descriptors attached (SCM_RIGHTS): the receiver gets its own copies of them.
fn send_with_fds(stream: &UnixStream, data: &[u8], fds: &[RawFd]) -> io::Result<()> {
    let bytes = std::mem::size_of_val(fds);
    // SAFETY: CMSG_* only compute sizes and offsets inside `control`, which is CMSG_SPACE long
    let space = unsafe { libc::CMSG_SPACE(bytes as u32) } as usize;
    let mut control = vec![0u8; space];
    let mut iov = libc::iovec { iov_base: data.as_ptr() as *mut _, iov_len: data.len() };
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = space as _;
    let sent = unsafe {
        let cmsg = libc::CMSG_FIRSTHDR(&msg);
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(bytes as u32) as _;
        std::ptr::copy_nonoverlapping(fds.as_ptr(), libc::CMSG_DATA(cmsg).cast::<RawFd>(), fds.len());
        libc::sendmsg(stream.as_raw_fd(), &msg, libc::MSG_NOSIGNAL)
    };
    if sent < 0 {
        return Err(io::Error::last_os_error());
    }
    (&*stream).write_all(&data[sent as usize..])
}

/// Reads into `buf` and takes the file descriptors that came with those bytes. Every one received is owned, so extra
/// ones are closed.
fn receive_with_fds(stream: &UnixStream, buf: &mut [u8]) -> io::Result<(usize, Vec<OwnedFd>)> {
    let space = unsafe { libc::CMSG_SPACE((8 * std::mem::size_of::<RawFd>()) as u32) } as usize;
    let mut control = vec![0u8; space];
    let mut iov = libc::iovec { iov_base: buf.as_mut_ptr().cast(), iov_len: buf.len() };
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = space as _;
    // SAFETY: msg points at buf and control, both alive for the call
    let read = unsafe { libc::recvmsg(stream.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC) };
    if read < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut fds = Vec::new();
    unsafe {
        let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
        while !cmsg.is_null() {
            if (*cmsg).cmsg_level == libc::SOL_SOCKET && (*cmsg).cmsg_type == libc::SCM_RIGHTS {
                let count = ((*cmsg).cmsg_len as usize - libc::CMSG_LEN(0) as usize) / std::mem::size_of::<RawFd>();
                let data = libc::CMSG_DATA(cmsg).cast::<RawFd>();
                for i in 0..count {
                    fds.push(OwnedFd::from_raw_fd(data.add(i).read_unaligned()));
                }
            }
            cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
        }
    }
    if msg.msg_flags & libc::MSG_CTRUNC != 0 {
        return Err(io::Error::other("too many file descriptors"));
    }
    Ok((read as usize, fds))
}

impl Keeper {
    /// Listens until `stop` is set, the lifetime is over or the store process ends. `ready` runs once the socket
    /// accepts calls. Requests already accepted run to their end before this returns.
    pub fn serve(&self, stop: &AtomicBool, ready: impl FnOnce()) -> io::Result<()> {
        let Some((_, store_start)) = stat(self.store_pid) else { return Err(io::Error::other("the store is not running")) };
        let _ = fs::remove_file(&self.socket);
        // Connecting needs write permission. The new socket belongs to root, so only root can connect until it is
        // 0600 and handed to the user. (Not umask: it is shared by every thread of the process.)
        let listener = UnixListener::bind(&self.socket)?;
        fs::set_permissions(&self.socket, fs::Permissions::from_mode(0o600))?;
        std::os::unix::fs::chown(&self.socket, Some(self.uid), None)?;
        let inode = fs::metadata(&self.socket)?.ino();
        listener.set_nonblocking(true)?;
        ready();
        let deadline = Instant::now() + self.lifetime;
        let mut running = Vec::new();
        while !stop.load(Ordering::SeqCst) && Instant::now() < deadline && stat(self.store_pid).is_some_and(|(_, start)| start == store_start) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let this = self.clone();
                    running.push(thread::spawn(move || this.answer(stream)));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(Duration::from_millis(100)),
                Err(_) => thread::sleep(Duration::from_millis(100)),
            }
            running.retain(|job| !job.is_finished());
        }
        // From now on callers find no socket and ask with pkexec. A newer keeper may own the path by now: leave its socket.
        drop(listener);
        if fs::metadata(&self.socket).is_ok_and(|m| m.ino() == inode) {
            let _ = fs::remove_file(&self.socket);
        }
        for job in running {
            let _ = job.join();
        }
        Ok(())
    }

    fn answer(&self, stream: UnixStream) {
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        match self.admit(&stream) {
            Ok((request, out, err)) => {
                if (&stream).write_all(&[RUNS]).is_err() {
                    return;
                }
                let code = match request {
                    Ok(args) => self.run(&args, out, err),
                    Err(reason) => {
                        // A request the helper would refuse as well: answered like the helper, with exit code 2
                        let _ = writeln!(fs::File::from(err), "howlstore-keeper: {reason}");
                        2
                    }
                };
                let _ = (&stream).write_all(&code.to_le_bytes());
            }
            Err(reason) => {
                eprintln!("howlstore-keeper: not served: {reason}");
                let _ = (&stream).write_all(&[NOT_SERVED]);
            }
        }
    }

    /// Checks the caller, then reads its request and its stdout and stderr.
    #[allow(clippy::type_complexity)]
    fn admit(&self, stream: &UnixStream) -> Result<(Result<Vec<String>, String>, OwnedFd, OwnedFd), String> {
        let (pid, uid) = peer(stream).map_err(|e| e.to_string())?;
        if uid != self.uid {
            return Err(format!("process {pid} belongs to another user"));
        }
        if fs::read_link(format!("/proc/{pid}/exe")).ok().as_deref() != Some(self.store_exe.as_path()) {
            return Err(format!("process {pid} is not HowlStore"));
        }
        // Every link up to the store must belong to the user too. Code that runs under a root process, such as a
        // PKGBUILD that makechrootpkg reads through sudo during an AUR build, cannot borrow the unlock.
        let users_parent = |p: u32| match fs::metadata(format!("/proc/{p}")) {
            Ok(m) if m.uid() == self.uid => stat(p).map(|(parent, _)| parent),
            _ => None,
        };
        if !descends_from(pid, self.store_pid, users_parent) {
            return Err(format!("process {pid} was not started by this HowlStore"));
        }
        let mut header = [0u8; 4];
        let (got, fds) = receive_with_fds(stream, &mut header).map_err(|e| e.to_string())?;
        let mut reader = stream;
        reader.read_exact(&mut header[got..]).map_err(|e| e.to_string())?;
        let length = u32::from_le_bytes(header) as usize;
        if length > MAX_REQUEST_BYTES {
            return Err("request too long".into());
        }
        let mut payload = vec![0u8; length];
        reader.read_exact(&mut payload).map_err(|e| e.to_string())?;
        let [out, err]: [OwnedFd; 2] = fds.try_into().map_err(|_| "expected stdout and stderr".to_string())?;
        Ok((decode(&payload), out, err))
    }

    /// Runs the helper as pkexec would: a clean environment that names the user, output to the caller's files.
    fn run(&self, args: &[String], out: OwnedFd, err: OwnedFd) -> i32 {
        let status = Command::new(&self.helper)
            .args(args)
            .env_clear()
            .env("PATH", "/usr/local/sbin:/usr/local/bin:/usr/bin")
            .env("LC_ALL", "C.UTF-8")
            .env("PKEXEC_UID", self.uid.to_string())
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(err))
            .status();
        match status {
            Ok(status) => status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0)),
            Err(e) => {
                eprintln!("howlstore-keeper: cannot start {}: {e}", self.helper.display());
                127
            }
        }
    }
}

/// Runs one `howlstore-root` request through this user's keeper, with this process's stdout and stderr. None when no
/// keeper serves it: then nothing ran, and the caller asks with pkexec.
pub fn request(args: &[String]) -> Option<i32> {
    request_at(&socket_path(unsafe { libc::getuid() }), args, 1, 2)
}

pub fn request_at(socket: &Path, args: &[String], out: RawFd, err: RawFd) -> Option<i32> {
    let payload = encode(args).ok()?;
    let stream = UnixStream::connect(socket).ok()?;
    let mut message = (payload.len() as u32).to_le_bytes().to_vec();
    message.extend_from_slice(&payload);
    send_with_fds(&stream, &message, &[out, err]).ok()?;
    let mut answer = [0u8; 1];
    let mut reader = &stream;
    if reader.read_exact(&mut answer).is_err() || answer[0] != RUNS {
        return None;
    }
    let mut code = [0u8; 4];
    match reader.read_exact(&mut code) {
        Ok(()) => Some(i32::from_le_bytes(code)),
        Err(_) => {
            eprintln!("howl-store: HowlStore's root helper stopped before the step ended");
            Some(1)
        }
    }
}

/// What became of an unlock, from [`Unlock::poll`].
#[derive(Debug, PartialEq, Eq)]
pub enum UnlockEvent {
    /// The keeper serves requests for this long
    Ready(Duration),
    /// The password was not given (pkexec 126 or 127): nothing that waits for it should run
    Refused,
    /// The keeper could not start; root steps ask with pkexec one by one
    Failed(i32),
    /// A keeper that was ready has closed
    Ended,
}

/// The keeper as the store sees it: `pkexec howlstore-root serve`, started by the store itself so that polkit asks the
/// store's own agent. Closing its stdin (dropping this, or [`Unlock::lock`]) closes it.
pub struct Unlock {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    lines: std::sync::mpsc::Receiver<String>,
    ready: bool,
}

impl Unlock {
    pub fn start(helper: &str) -> io::Result<Self> {
        Self::start_with(Command::new("/usr/bin/pkexec").args([helper, "serve"]))
    }

    pub fn start_with(command: &mut Command) -> io::Result<Self> {
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
        let stdout = child.stdout.take().expect("piped");
        let (send, lines) = std::sync::mpsc::channel();
        thread::spawn(move || {
            for line in io::BufRead::lines(io::BufReader::new(stdout)).map_while(Result::ok) {
                if send.send(line).is_err() {
                    return;
                }
            }
        });
        Ok(Self { stdin: child.stdin.take(), child, lines, ready: false })
    }

    pub fn lock(&mut self) {
        self.stdin = None;
    }

    pub fn poll(&mut self) -> Option<UnlockEvent> {
        while let Ok(line) = self.lines.try_recv() {
            let seconds = line.strip_prefix("ready ").and_then(|n| n.trim().parse().ok());
            if let (false, Some(seconds)) = (self.ready, seconds) {
                self.ready = true;
                return Some(UnlockEvent::Ready(Duration::from_secs(seconds)));
            }
        }
        let status = self.child.try_wait().ok()??;
        Some(match (self.ready, status.code()) {
            (true, _) => UnlockEvent::Ended,
            (false, Some(126 | 127)) => UnlockEvent::Refused,
            (false, code) => UnlockEvent::Failed(code.unwrap_or(-1)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    struct Setup {
        dir: tempfile::TempDir,
        keeper: Keeper,
    }

    fn setup(lifetime: Duration) -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let helper = dir.path().join("howlstore-root");
        fs::write(&helper, "#!/bin/sh\necho \"ran $* as $PKEXEC_UID in $(pwd)\"; echo \"warning\" >&2; [ \"$1\" = upgrade ] && exit 3; exit 0\n").unwrap();
        fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();
        let keeper = Keeper {
            helper,
            uid: unsafe { libc::getuid() },
            store_pid: std::process::id(),
            store_exe: fs::read_link("/proc/self/exe").unwrap(),
            socket: dir.path().join("keeper.sock"),
            lifetime,
        };
        Setup { dir, keeper }
    }

    /// Starts the keeper on a thread and waits until it listens.
    fn start(keeper: &Keeper) -> (Arc<AtomicBool>, thread::JoinHandle<io::Result<()>>) {
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = std::sync::mpsc::channel();
        let (k, s) = (keeper.clone(), stop.clone());
        let handle = thread::spawn(move || k.serve(&s, || tx.send(()).unwrap()));
        rx.recv_timeout(Duration::from_secs(5)).expect("the keeper listens");
        (stop, handle)
    }

    /// Sends a request and returns the answer with what the helper wrote.
    fn ask(setup: &Setup, args: &[&str]) -> (Option<i32>, String) {
        let path = setup.dir.path().join("output");
        let file = fs::File::create(&path).unwrap();
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        let code = request_at(&setup.keeper.socket, &args, file.as_raw_fd(), file.as_raw_fd());
        (code, fs::read_to_string(&path).unwrap())
    }

    #[test]
    fn serves_the_stores_requests_with_their_output() {
        let setup = setup(Duration::from_secs(30));
        let (stop, handle) = start(&setup.keeper);
        let mode = fs::metadata(&setup.keeper.socket).unwrap().mode();
        assert_eq!(mode & 0o777, 0o600, "only its user can open the socket");
        let (code, output) = ask(&setup, &["install", "krita"]);
        assert_eq!(code, Some(0));
        assert_eq!(output, format!("ran install krita as {} in /\nwarning\n", setup.keeper.uid));
        assert_eq!(ask(&setup, &["upgrade"]).0, Some(3));
        stop.store(true, Ordering::SeqCst);
        handle.join().unwrap().unwrap();
        assert!(!setup.keeper.socket.exists());
    }

    #[test]
    fn refuses_other_verbs_like_the_helper_does() {
        let setup = setup(Duration::from_secs(30));
        let (stop, handle) = start(&setup.keeper);
        // The store's side never sends these; a raw request does
        let stream = UnixStream::connect(&setup.keeper.socket).unwrap();
        let out = setup.dir.path().join("refused");
        let file = fs::File::create(&out).unwrap();
        let payload = b"serve\0";
        let mut message = (payload.len() as u32).to_le_bytes().to_vec();
        message.extend_from_slice(payload);
        send_with_fds(&stream, &message, &[file.as_raw_fd(), file.as_raw_fd()]).unwrap();
        let mut answer = [0u8; 5];
        (&stream).read_exact(&mut answer).unwrap();
        assert_eq!(answer, [RUNS, 2, 0, 0, 0]);
        assert_eq!(fs::read_to_string(&out).unwrap(), "howlstore-keeper: unknown request: serve\n");
        stop.store(true, Ordering::SeqCst);
        handle.join().unwrap().unwrap();
    }

    #[test]
    fn other_programs_and_strangers_are_sent_to_pkexec() {
        // Another program
        let mut program = setup(Duration::from_secs(30));
        program.keeper.store_exe = "/usr/bin/howl-store-not-this".into();
        let (stop, handle) = start(&program.keeper);
        assert_eq!(ask(&program, &["install", "krita"]), (None, String::new()));
        stop.store(true, Ordering::SeqCst);
        handle.join().unwrap().unwrap();
        // Not started by the store: here the "store" is a sibling process
        let mut sibling = Command::new("sleep").arg("30").spawn().unwrap();
        let mut stranger = setup(Duration::from_secs(30));
        stranger.keeper.store_pid = sibling.id();
        stranger.keeper.store_exe = fs::read_link("/proc/self/exe").unwrap();
        let (stop, handle) = start(&stranger.keeper);
        assert_eq!(ask(&stranger, &["install", "krita"]), (None, String::new()));
        // The store ends: the keeper closes by itself
        sibling.kill().unwrap();
        sibling.wait().unwrap();
        let closed = Instant::now();
        handle.join().unwrap().unwrap();
        assert!(closed.elapsed() < Duration::from_secs(2) && !stop.load(Ordering::SeqCst));
    }

    #[test]
    fn closes_when_its_time_is_up() {
        let setup = setup(Duration::from_millis(400));
        let started = Instant::now();
        let (_stop, handle) = start(&setup.keeper);
        assert_eq!(ask(&setup, &["install", "krita"]).0, Some(0));
        handle.join().unwrap().unwrap();
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(400) && took < Duration::from_secs(2), "{took:?}");
        assert!(!setup.keeper.socket.exists());
        assert_eq!(ask(&setup, &["install", "krita"]), (None, String::new())); // Nothing ran: the caller uses pkexec
    }

    #[test]
    fn a_request_that_started_runs_to_its_end_after_closing() {
        let mut setup = setup(Duration::from_millis(300));
        fs::write(&setup.keeper.helper, "#!/bin/sh\nsleep 1; echo slow done\n").unwrap();
        setup.keeper.lifetime = Duration::from_millis(300);
        let (_stop, handle) = start(&setup.keeper);
        assert_eq!(ask(&setup, &["upgrade"]), (Some(0), "slow done\n".into()));
        handle.join().unwrap().unwrap();
    }

    fn wait_for(unlock: &mut Unlock) -> UnlockEvent {
        let start = Instant::now();
        loop {
            if let Some(event) = unlock.poll() {
                return event;
            }
            assert!(start.elapsed() < Duration::from_secs(5), "no answer");
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn the_store_sees_the_unlock_start_and_end() {
        let mut keeper = Unlock::start_with(Command::new("sh").args(["-c", "echo ready 600; cat >/dev/null"])).unwrap();
        assert_eq!(wait_for(&mut keeper), UnlockEvent::Ready(Duration::from_secs(600)));
        assert_eq!(keeper.poll(), None); // Still serving
        keeper.lock();
        assert_eq!(wait_for(&mut keeper), UnlockEvent::Ended);
        let mut cancelled = Unlock::start_with(Command::new("sh").args(["-c", "exit 126"])).unwrap();
        assert_eq!(wait_for(&mut cancelled), UnlockEvent::Refused);
        let mut broken = Unlock::start_with(Command::new("sh").args(["-c", "echo nonsense; exit 2"])).unwrap();
        assert_eq!(wait_for(&mut broken), UnlockEvent::Failed(2));
    }
}
