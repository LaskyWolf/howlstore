//! The unlocked root helper's socket: the root side ([`Keeper::serve`]) and the store side ([`request`], [`Unlock`]).
//!
//! A request carries the arguments of one `howlstore-root` verb and the caller's stdout and stderr, so the helper's
//! output lands in the job's log as with pkexec. The keeper answers one byte, `R` (it runs the request) or `N` (not
//! served: the caller asks with pkexec instead), and after `R` the helper's exit code.
//!
//! What runs: only a request that matches an allowance the store sent for a job it started ([`Order`] lines on the
//! keeper's stdin, which only the store holds), and each allowance once. Who may ask: a process of the same user,
//! running the store's executable, that descends from the store through processes of that user only. Code of the user
//! that runs somewhere below the store can at most use an allowance before the job it was meant for.

use howlstore_core::keeper::{decode, descends_from, encode, parse_stat, parse_uids, socket_path, Allow, Order, MAX_REQUEST_BYTES};
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const RUNS: u8 = b'R';
const NOT_SERVED: u8 = b'N';
/// A whole request must arrive within this time
const REQUEST_TIME: Duration = Duration::from_secs(5);
/// Requests handled at once; more connections are closed, and their callers ask with pkexec
const MAX_CONNECTIONS: usize = 8;
/// Allowances waiting at once; the store has a handful of jobs at most
const MAX_ALLOWANCES: usize = 256;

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

/// The requests the store expects, each serving one request.
#[derive(Debug, Default)]
pub struct Allowances(Mutex<Vec<(u64, Allow)>>);

impl Allowances {
    pub fn apply(&self, order: Order) {
        let mut list = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match order {
            Order::Allow { job, step } if list.len() < MAX_ALLOWANCES => list.push((job, step)),
            Order::Allow { .. } => {}
            Order::Forget { job } => list.retain(|(owner, _)| *owner != job),
        }
    }

    /// True when an allowance matches `args`; that allowance is used up.
    pub fn take(&self, args: &[String]) -> bool {
        let mut list = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let found = list.iter().position(|(_, allow)| allow.matches(args));
        found.map(|at| list.remove(at)).is_some()
    }
}

/// Reads the store's orders, one JSON line each, until the store closes the pipe ("Lock now", or the store quit); then
/// sets `stop`. Lines that are not orders are skipped.
pub fn follow_orders(input: impl BufRead, allowed: &Allowances, stop: &AtomicBool) {
    for line in input.lines().map_while(Result::ok) {
        if let Ok(order) = serde_json::from_str(&line) {
            allowed.apply(order);
        }
    }
    stop.store(true, Ordering::SeqCst);
}

/// Parent pid and start time of a running process.
fn stat(pid: u32) -> Option<(u32, u64)> {
    parse_stat(&fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// The user ids of a process, from `/proc/<pid>/status` (it stays readable when the process is not dumpable).
fn uids(pid: u32) -> Option<[u32; 4]> {
    parse_uids(&fs::read_to_string(format!("/proc/{pid}/status")).ok()?)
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

/// A pidfd of the process at the other end (SO_PEERPIDFD, Linux 6.5 and newer). Unlike a pid it can never name
/// another process later. None on older kernels.
fn peer_pidfd(stream: &UnixStream) -> Option<OwnedFd> {
    let mut fd: libc::c_int = -1;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: fd and len describe a writable int, as SO_PEERPIDFD expects
    let done = unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERPIDFD, (&raw mut fd).cast(), &mut len) };
    // SAFETY: on success the kernel gave us this new descriptor
    (done == 0 && fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
}

/// The pid a pidfd names while that process runs; -1 once it ended.
fn pidfd_pid(fd: &OwnedFd) -> Option<i64> {
    let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", fd.as_raw_fd())).ok()?;
    info.lines().find_map(|l| l.strip_prefix("Pid:")).and_then(|n| n.trim().parse().ok())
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

/// Fills `buf` before `deadline`, however the caller splits its bytes.
fn read_before(stream: &UnixStream, buf: &mut [u8], deadline: Instant) -> io::Result<()> {
    let mut done = 0;
    while done < buf.len() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        stream.set_read_timeout(Some(left))?;
        match (&*stream).read(&mut buf[done..]) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => done += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

impl Keeper {
    /// Listens until `stop` is set, the lifetime is over or the store process ends. `ready` runs once the socket
    /// accepts calls. A request runs only if `allowed` holds an allowance for it and the keeper still serves when the
    /// request has arrived. Requests that started run to their end before this returns.
    pub fn serve(&self, stop: &AtomicBool, allowed: &Allowances, ready: impl FnOnce()) -> io::Result<()> {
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
        let serving = || !stop.load(Ordering::SeqCst) && Instant::now() < deadline && stat(self.store_pid).is_some_and(|(_, start)| start == store_start);
        let active = AtomicUsize::new(0);
        thread::scope(|scope| {
            let (serving, active) = (&serving, &active);
            while serving() {
                match listener.accept() {
                    Ok((stream, _)) if active.load(Ordering::SeqCst) < MAX_CONNECTIONS => {
                        active.fetch_add(1, Ordering::SeqCst);
                        scope.spawn(move || {
                            self.answer(stream, allowed, serving);
                            active.fetch_sub(1, Ordering::SeqCst);
                        });
                    }
                    Ok(_) => {} // Too many at once: dropped, the caller asks with pkexec
                    Err(_) => thread::sleep(Duration::from_millis(100)),
                }
            }
            // From now on callers find no socket and ask with pkexec. A newer keeper may own the path: leave its socket.
            drop(listener);
            if fs::metadata(&self.socket).is_ok_and(|m| m.ino() == inode) {
                let _ = fs::remove_file(&self.socket);
            }
        });
        Ok(())
    }

    fn answer(&self, stream: UnixStream, allowed: &Allowances, serving: &dyn Fn() -> bool) {
        let _ = stream.set_nonblocking(false);
        let verdict = self.admit(&stream, Instant::now() + REQUEST_TIME).and_then(|(args, out, err)| {
            // Checked again now that the whole request is here: Lock, the time limit or the store's end may have come
            if !serving() {
                return Err("the unlock ended".into());
            }
            if !allowed.take(&args) {
                return Err(format!("HowlStore did not start a step {}", args.first().map(String::as_str).unwrap_or("")));
            }
            Ok((args, out, err))
        });
        match verdict {
            Ok((args, out, err)) => {
                if (&stream).write_all(&[RUNS]).is_err() {
                    return;
                }
                let code = self.run(&args, out, err);
                let _ = (&stream).write_all(&code.to_le_bytes());
            }
            Err(reason) => {
                eprintln!("howlstore-keeper: not served: {reason}");
                let _ = (&stream).write_all(&[NOT_SERVED]);
            }
        }
    }

    /// Checks the caller, then reads its request and its stdout and stderr before `deadline`.
    fn admit(&self, stream: &UnixStream, deadline: Instant) -> Result<(Vec<String>, OwnedFd, OwnedFd), String> {
        let (pid, uid) = peer(stream).map_err(|e| e.to_string())?;
        let pidfd = peer_pidfd(stream);
        if uid != self.uid {
            return Err(format!("process {pid} belongs to another user"));
        }
        if fs::read_link(format!("/proc/{pid}/exe")).ok().as_deref() != Some(self.store_exe.as_path()) {
            return Err(format!("process {pid} is not HowlStore"));
        }
        // Every link up to the store must be the user's, with no other user id. Code that runs under a root process,
        // such as a PKGBUILD that makechrootpkg reads through sudo during an AUR build, cannot borrow the unlock.
        let users_parent = |p: u32| if uids(p) == Some([self.uid; 4]) { stat(p).map(|(parent, _)| parent) } else { None };
        if !descends_from(pid, self.store_pid, users_parent) {
            return Err(format!("process {pid} was not started by this HowlStore"));
        }
        let mut header = [0u8; 4];
        stream.set_read_timeout(Some(deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1)))).map_err(|e| e.to_string())?;
        let (got, fds) = receive_with_fds(stream, &mut header).map_err(|e| e.to_string())?;
        read_before(stream, &mut header[got..], deadline).map_err(|e| e.to_string())?;
        let length = u32::from_le_bytes(header) as usize;
        if length > MAX_REQUEST_BYTES {
            return Err("request too long".into());
        }
        let mut payload = vec![0u8; length];
        read_before(stream, &mut payload, deadline).map_err(|e| e.to_string())?;
        let [out, err]: [OwnedFd; 2] = fds.try_into().map_err(|_| "expected stdout and stderr".to_string())?;
        // The process checked above still runs, so its pid was not handed to another one in between
        if pidfd.is_some_and(|fd| pidfd_pid(&fd) != Some(pid as i64)) {
            return Err(format!("process {pid} ended"));
        }
        Ok((decode(&payload)?, out, err))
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

/// The store's end of the keeper's stdin: [`Order`]s go in, one JSON line each. Closing it stops the keeper. Clones
/// share the pipe, so the activity can send orders while the store holds the unlock.
#[derive(Clone)]
pub struct Orders(Arc<Mutex<Option<Box<dyn Write + Send>>>>);

impl Orders {
    pub fn new(pipe: impl Write + Send + 'static) -> Self {
        Self(Arc::new(Mutex::new(Some(Box::new(pipe)))))
    }

    /// False once the pipe is closed or broken.
    pub fn send(&self, order: &Order) -> bool {
        let mut pipe = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some(writer) = pipe.as_mut() else { return false };
        let line = serde_json::to_string(order).expect("plain data") + "\n";
        let sent = writer.write_all(line.as_bytes()).and_then(|_| writer.flush()).is_ok();
        if !sent {
            *pipe = None;
        }
        sent
    }

    pub fn close(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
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
    orders: Orders,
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
        let orders = Orders::new(child.stdin.take().expect("piped"));
        let (send, lines) = std::sync::mpsc::channel();
        thread::spawn(move || {
            for line in io::BufReader::new(stdout).lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    return;
                }
            }
        });
        Ok(Self { child, orders, lines, ready: false })
    }

    /// Where the activity sends the allowances of the jobs it starts.
    pub fn orders(&self) -> Orders {
        self.orders.clone()
    }

    pub fn lock(&mut self) {
        self.orders.close();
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

impl Drop for Unlock {
    fn drop(&mut self) {
        self.orders.close(); // The keeper sees its stdin close and stops
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    struct Running {
        stop: Arc<AtomicBool>,
        allowed: Arc<Allowances>,
        handle: thread::JoinHandle<io::Result<()>>,
    }

    impl Running {
        fn allow(&self, job: u64, args: &[&str]) {
            self.allowed.apply(Order::Allow { job, step: Allow::Exact(args.iter().map(|s| s.to_string()).collect()) });
        }
        fn close(self) {
            self.stop.store(true, Ordering::SeqCst);
            self.handle.join().unwrap().unwrap();
        }
    }

    /// Starts the keeper on a thread and waits until it listens.
    fn start(keeper: &Keeper) -> Running {
        let stop = Arc::new(AtomicBool::new(false));
        let allowed = Arc::new(Allowances::default());
        let (tx, rx) = std::sync::mpsc::channel();
        let (k, s, a) = (keeper.clone(), stop.clone(), allowed.clone());
        let handle = thread::spawn(move || k.serve(&s, &a, || tx.send(()).unwrap()));
        rx.recv_timeout(Duration::from_secs(5)).expect("the keeper listens");
        Running { stop, allowed, handle }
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
    fn serves_allowed_requests_with_their_output() {
        let setup = setup(Duration::from_secs(30));
        let keeper = start(&setup.keeper);
        let mode = fs::metadata(&setup.keeper.socket).unwrap().mode();
        assert_eq!(mode & 0o777, 0o600, "only its user can open the socket");
        keeper.allow(1, &["install", "krita"]);
        keeper.allow(2, &["upgrade"]);
        let (code, output) = ask(&setup, &["install", "krita"]);
        assert_eq!(code, Some(0));
        assert_eq!(output, format!("ran install krita as {} in /\nwarning\n", setup.keeper.uid));
        assert_eq!(ask(&setup, &["upgrade"]).0, Some(3));
        keeper.close();
        assert!(!setup.keeper.socket.exists());
    }

    #[test]
    fn a_request_the_store_did_not_allow_is_not_served() {
        let setup = setup(Duration::from_secs(30));
        let keeper = start(&setup.keeper);
        assert_eq!(ask(&setup, &["install", "krita"]), (None, String::new()));
        keeper.allow(1, &["install", "krita"]);
        assert_eq!(ask(&setup, &["install", "gimp"]), (None, String::new()), "only the exact step");
        assert_eq!(ask(&setup, &["install", "krita"]).0, Some(0));
        assert_eq!(ask(&setup, &["install", "krita"]), (None, String::new()), "an allowance serves once");
        // A job that ended withdraws what it did not use
        keeper.allow(2, &["upgrade"]);
        keeper.allowed.apply(Order::Forget { job: 2 });
        assert_eq!(ask(&setup, &["upgrade"]), (None, String::new()));
        keeper.close();
    }

    #[test]
    fn verbs_the_helper_does_not_know_are_not_served() {
        let setup = setup(Duration::from_secs(30));
        let keeper = start(&setup.keeper);
        keeper.allow(1, &["serve"]);
        // The store's side never sends these; a raw request does
        let stream = UnixStream::connect(&setup.keeper.socket).unwrap();
        let out = setup.dir.path().join("refused");
        let file = fs::File::create(&out).unwrap();
        let payload = b"serve\0";
        let mut message = (payload.len() as u32).to_le_bytes().to_vec();
        message.extend_from_slice(payload);
        send_with_fds(&stream, &message, &[file.as_raw_fd(), file.as_raw_fd()]).unwrap();
        let mut answer = Vec::new();
        (&stream).read_to_end(&mut answer).unwrap();
        assert_eq!(answer, [NOT_SERVED]);
        assert_eq!(fs::read_to_string(&out).unwrap(), "");
        keeper.close();
    }

    /// Connects and sends the first bytes of a request for `args`; the caller sends the rest later.
    fn half_request(setup: &Setup, args: &[&str]) -> (UnixStream, Vec<u8>, fs::File) {
        let stream = UnixStream::connect(&setup.keeper.socket).unwrap();
        let file = fs::File::create(setup.dir.path().join("trickle")).unwrap();
        let payload = encode(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap();
        let mut message = (payload.len() as u32).to_le_bytes().to_vec();
        message.extend_from_slice(&payload);
        let rest = message.split_off(6);
        send_with_fds(&stream, &message, &[file.as_raw_fd(), file.as_raw_fd()]).unwrap();
        (stream, rest, file)
    }

    fn finish(stream: &UnixStream, rest: &[u8]) -> Vec<u8> {
        (&*stream).write_all(rest).unwrap();
        let mut answer = Vec::new();
        (&*stream).read_to_end(&mut answer).unwrap();
        answer
    }

    #[test]
    fn a_request_that_ends_after_lock_does_not_run() {
        let setup = setup(Duration::from_secs(30));
        let keeper = start(&setup.keeper);
        keeper.allow(1, &["install", "krita"]);
        let (stream, rest, _file) = half_request(&setup, &["install", "krita"]);
        thread::sleep(Duration::from_millis(200));
        keeper.stop.store(true, Ordering::SeqCst); // Lock
        thread::sleep(Duration::from_millis(300));
        assert_eq!(finish(&stream, &rest), [NOT_SERVED]);
        keeper.handle.join().unwrap().unwrap();
        assert_eq!(fs::read_to_string(setup.dir.path().join("trickle")).unwrap(), "");
    }

    #[test]
    fn a_request_that_ends_after_the_time_limit_does_not_run() {
        let setup = setup(Duration::from_millis(300));
        let keeper = start(&setup.keeper);
        keeper.allow(1, &["install", "krita"]);
        let (stream, rest, _file) = half_request(&setup, &["install", "krita"]);
        thread::sleep(Duration::from_millis(600));
        assert_eq!(finish(&stream, &rest), [NOT_SERVED]);
        keeper.handle.join().unwrap().unwrap();
        assert_eq!(fs::read_to_string(setup.dir.path().join("trickle")).unwrap(), "");
    }

    #[test]
    fn a_request_has_one_deadline_however_it_trickles() {
        let (mine, theirs) = UnixStream::pair().unwrap();
        let writer = thread::spawn(move || {
            for _ in 0..10 {
                if (&theirs).write_all(&[0]).is_err() {
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
        });
        let started = Instant::now();
        let mut buf = [0u8; 10];
        let read = read_before(&mine, &mut buf, Instant::now() + Duration::from_millis(350));
        // A socket read timeout reports WouldBlock; the deadline check reports TimedOut
        assert!(matches!(read.unwrap_err().kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock));
        assert!(started.elapsed() < Duration::from_millis(600));
        drop(mine);
        writer.join().unwrap();
    }

    #[test]
    fn other_programs_and_strangers_are_sent_to_pkexec() {
        // Another program
        let mut program = setup(Duration::from_secs(30));
        program.keeper.store_exe = "/usr/bin/howl-store-not-this".into();
        let keeper = start(&program.keeper);
        keeper.allow(1, &["install", "krita"]);
        assert_eq!(ask(&program, &["install", "krita"]), (None, String::new()));
        keeper.close();
        // Not started by the store: here the "store" is a sibling process
        let mut sibling = Command::new("sleep").arg("30").spawn().unwrap();
        let mut stranger = setup(Duration::from_secs(30));
        stranger.keeper.store_pid = sibling.id();
        let keeper = start(&stranger.keeper);
        keeper.allow(1, &["install", "krita"]);
        assert_eq!(ask(&stranger, &["install", "krita"]), (None, String::new()));
        // The store ends: the keeper closes by itself
        sibling.kill().unwrap();
        sibling.wait().unwrap();
        let closed = Instant::now();
        keeper.handle.join().unwrap().unwrap();
        assert!(closed.elapsed() < Duration::from_secs(2) && !keeper.stop.load(Ordering::SeqCst));
    }

    #[test]
    fn closes_when_its_time_is_up() {
        let setup = setup(Duration::from_millis(400));
        let started = Instant::now();
        let keeper = start(&setup.keeper);
        keeper.allow(1, &["install", "krita"]);
        keeper.allow(2, &["install", "krita"]);
        assert_eq!(ask(&setup, &["install", "krita"]).0, Some(0));
        keeper.handle.join().unwrap().unwrap();
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(400) && took < Duration::from_secs(2), "{took:?}");
        assert!(!setup.keeper.socket.exists());
        assert_eq!(ask(&setup, &["install", "krita"]), (None, String::new())); // Nothing ran: the caller uses pkexec
    }

    #[test]
    fn a_request_that_started_runs_to_its_end_after_closing() {
        let setup = setup(Duration::from_millis(300));
        fs::write(&setup.keeper.helper, "#!/bin/sh\nsleep 1; echo slow done\n").unwrap();
        let keeper = start(&setup.keeper);
        keeper.allow(1, &["upgrade"]);
        assert_eq!(ask(&setup, &["upgrade"]), (Some(0), "slow done\n".into()));
        keeper.handle.join().unwrap().unwrap();
    }

    #[test]
    fn orders_come_one_per_line_until_the_store_closes_the_pipe() {
        let allowed = Allowances::default();
        let stop = AtomicBool::new(false);
        let step = Allow::Exact(vec!["upgrade".into()]);
        let lines = format!("{}\nnot an order\n{}\n", serde_json::to_string(&Order::Allow { job: 4, step: step.clone() }).unwrap(), serde_json::to_string(&Order::Allow { job: 5, step }).unwrap());
        follow_orders(lines.as_bytes(), &allowed, &stop);
        assert!(stop.load(Ordering::SeqCst));
        allowed.apply(Order::Forget { job: 4 });
        assert!(allowed.take(&["upgrade".into()]), "job 5 still holds one");
        assert!(!allowed.take(&["upgrade".into()]));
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
        let dir = tempfile::tempdir().unwrap();
        let heard = dir.path().join("orders");
        let script = format!("echo ready 600; cat > '{}'", heard.display());
        let mut keeper = Unlock::start_with(Command::new("sh").args(["-c", &script])).unwrap();
        assert_eq!(wait_for(&mut keeper), UnlockEvent::Ready(Duration::from_secs(600)));
        assert_eq!(keeper.poll(), None); // Still serving
        assert!(keeper.orders().send(&Order::Forget { job: 7 }));
        keeper.lock();
        assert!(!keeper.orders().send(&Order::Forget { job: 8 }), "a locked keeper hears nothing");
        assert_eq!(wait_for(&mut keeper), UnlockEvent::Ended);
        assert_eq!(fs::read_to_string(&heard).unwrap(), "{\"forget\":{\"job\":7}}\n");
        let mut cancelled = Unlock::start_with(Command::new("sh").args(["-c", "exit 126"])).unwrap();
        assert_eq!(wait_for(&mut cancelled), UnlockEvent::Refused);
        let mut broken = Unlock::start_with(Command::new("sh").args(["-c", "echo nonsense; exit 2"])).unwrap();
        assert_eq!(wait_for(&mut broken), UnlockEvent::Failed(2));
    }
}
