//! The rules of the unlocked root helper ("keeper"). One password starts it as root for [`LIFETIME`]; during that time
//! the store's own jobs reach `howlstore-root` through its socket instead of asking again. Each request must match an
//! [`Allow`] the store sent for a job it started, and each allowance serves one request. This module holds what can be
//! checked without the system: the request format, the allowances, and the family tree of processes.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

/// How long one password unlocks the store.
pub const LIFETIME: Duration = Duration::from_secs(600);

/// Installed next to `howlstore-root`.
pub const KEEPER: &str = "/usr/lib/howlstore/howlstore-keeper";

/// The verbs of `howlstore-root` a request may use. `serve` is left out: the keeper never starts another keeper.
pub const VERBS: &[&str] = &["install", "remove", "install-files", "install-self", "upgrade", "restart", "flatpak-files"];

const MAX_ARGS: usize = 1000;
const MAX_ARG_BYTES: usize = 4096;
pub const MAX_REQUEST_BYTES: usize = 256 * 1024;

/// The folder of the `pkexec` stand-in that jobs run while the keeper is in use. It belongs to root, like everything
/// else in a job's PATH then.
pub const SHIM_DIR: &str = "/usr/lib/howlstore/bin";

/// A job's PATH while the keeper is in use: root-owned folders only, so nothing the user can write replaces a program.
pub fn job_path(shim_dir: &str) -> String {
    format!("{shim_dir}:/usr/local/sbin:/usr/local/bin:/usr/bin")
}

/// One root step the store expects from a job it started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Allow {
    /// Exactly these arguments of `howlstore-root`
    Exact(Vec<String>),
    /// `verb`, flags from `flags`, then one or more files: absolute paths without `.` or `..`, each inside one of `dirs`
    /// (anywhere when `dirs` is empty). For steps whose files a script names at run time.
    Files { verb: String, flags: Vec<String>, dirs: Vec<String> },
}

impl Allow {
    pub fn matches(&self, args: &[String]) -> bool {
        match self {
            Allow::Exact(expected) => expected == args,
            Allow::Files { verb, flags, dirs } => {
                let Some((first, rest)) = args.split_first() else { return false };
                // Checked as text: Path::components would drop "." and "//" silently
                let plain = |file: &str| file.strip_prefix('/').is_some_and(|rest| rest.split('/').all(|part| !matches!(part, "" | "." | "..")));
                let inside = |file: &str| dirs.is_empty() || dirs.iter().any(|dir| file.starts_with(&format!("{}/", dir.trim_end_matches('/'))));
                first == verb
                    && rest.iter().any(|a| !a.starts_with("--"))
                    && rest.iter().all(|a| if a.starts_with("--") { flags.contains(a) } else { plain(a) && inside(a) })
            }
        }
    }
}

/// What the store tells its keeper, one JSON line each, over the keeper's stdin: only the store holds that pipe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Order {
    /// Job `job` starts and will ask for `step`
    Allow { job: u64, step: Allow },
    /// Job `job` ended: its unused allowances go
    Forget { job: u64 },
}

/// The four user ids (real, effective, saved, filesystem) from the text of `/proc/<pid>/status`. It stays readable when
/// the process is not dumpable, unlike the owner of `/proc/<pid>`.
pub fn parse_uids(status: &str) -> Option<[u32; 4]> {
    let line = status.lines().find_map(|l| l.strip_prefix("Uid:"))?;
    let ids: Vec<u32> = line.split_whitespace().map(|n| n.parse().ok()).collect::<Option<_>>()?;
    ids.try_into().ok()
}

/// The socket of a user's keeper. `/run/howlstore` belongs to root; the socket belongs to the user, mode 0600.
pub fn socket_path(uid: u32) -> PathBuf {
    PathBuf::from(format!("/run/howlstore/keeper-{uid}.sock"))
}

/// Accepts a request only when it names one of [`VERBS`] and every argument is plain text of a sensible size.
/// `howlstore-root` then checks the arguments of each verb, exactly as when pkexec starts it.
pub fn validate(args: &[String]) -> Result<(), String> {
    let verb = args.first().ok_or("empty request")?;
    if !VERBS.contains(&verb.as_str()) {
        return Err(format!("unknown request: {verb}"));
    }
    if args.len() > MAX_ARGS {
        return Err("too many arguments".into());
    }
    if let Some(bad) = args.iter().find(|a| a.len() > MAX_ARG_BYTES || a.contains('\0')) {
        return Err(format!("unusable argument: {}", bad.chars().take(40).collect::<String>()));
    }
    Ok(())
}

/// The request as sent: the arguments, each followed by a NUL byte.
pub fn encode(args: &[String]) -> Result<Vec<u8>, String> {
    validate(args)?;
    let mut out = Vec::new();
    for arg in args {
        out.extend_from_slice(arg.as_bytes());
        out.push(0);
    }
    if out.len() > MAX_REQUEST_BYTES {
        return Err("request too long".into());
    }
    Ok(out)
}

/// The arguments of a received request, checked with [`validate`].
pub fn decode(data: &[u8]) -> Result<Vec<String>, String> {
    if data.len() > MAX_REQUEST_BYTES || data.last() != Some(&0) {
        return Err("malformed request".into());
    }
    let args = data[..data.len() - 1]
        .split(|&b| b == 0)
        .map(|part| String::from_utf8(part.to_vec()).map_err(|_| "request is not UTF-8".to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    validate(&args)?;
    Ok(args)
}

/// Parent pid and start time (clock ticks since boot) from the text of `/proc/<pid>/stat`. The program name in
/// parentheses may itself hold spaces and parentheses, so the fields are counted from the last `)`.
pub fn parse_stat(stat: &str) -> Option<(u32, u64)> {
    let rest = &stat[stat.rfind(')')? + 1..];
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // After the name: state (3), ppid (4) ... starttime (22); counted from 3
    Some((fields.get(1)?.parse().ok()?, fields.get(19)?.parse().ok()?))
}

/// True when `pid` is `ancestor` or one of its children, grandchildren and so on. `parent` gives a process's parent
/// pid. A process cannot choose its parent, so another program of the same user cannot pass as a job of the store.
pub fn descends_from(pid: u32, ancestor: u32, parent: impl Fn(u32) -> Option<u32>) -> bool {
    let mut current = pid;
    for _ in 0..512 {
        if current == ancestor {
            return true;
        }
        match parent(current) {
            Some(next) if next != 0 && next != current => current = next,
            _ => return false,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn only_the_root_helpers_verbs_pass() {
        for ok in [
            &["install", "krita"][..],
            &["upgrade"],
            &["install-files", "--needed", "/tmp/a.pkg.tar.zst", "--deps", "/tmp/b.pkg.tar.zst"],
            &["restart", "a.service"],
        ] {
            assert_eq!(validate(&args(ok)), Ok(()), "{ok:?}");
        }
        for refused in [&[][..], &["serve"], &["sh", "-c", "id"], &["/bin/sh"], &["Install", "x"], &["install", "a\0b"]] {
            assert!(validate(&args(refused)).is_err(), "{refused:?}");
        }
        assert!(validate(&args(&["install", &"x".repeat(MAX_ARG_BYTES + 1)])).is_err());
        let many: Vec<String> = std::iter::once("remove".to_string()).chain((0..MAX_ARGS).map(|i| format!("p{i}"))).collect();
        assert!(validate(&many).is_err());
    }

    #[test]
    fn requests_round_trip_and_bad_bytes_are_refused() {
        let sent = args(&["install-files", "/home/u/My Packages/a b.pkg.tar.zst", "--deps", "/x/ü.pkg.tar.zst"]);
        assert_eq!(decode(&encode(&sent).unwrap()).unwrap(), sent);
        assert_eq!(decode(b"upgrade\0").unwrap(), args(&["upgrade"]));
        assert!(decode(b"upgrade").is_err()); // No final NUL
        assert!(decode(b"").is_err());
        assert!(decode(b"serve\0").is_err());
        assert!(decode(b"install\0\xff\0").is_err());
        assert!(decode(&vec![b'a'; MAX_REQUEST_BYTES + 1]).is_err());
        assert!(encode(&args(&["serve"])).is_err());
    }

    #[test]
    fn stat_is_read_from_the_last_parenthesis() {
        let stat = "4242 (odd) name (x)) S 1000 4242 4242 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 3 0 987654 1000 200";
        assert_eq!(parse_stat(stat), Some((1000, 987654)));
        assert_eq!(parse_stat("1 (systemd)"), None);
        assert_eq!(parse_stat("garbage"), None);
    }

    #[test]
    fn allowances_match_only_their_step() {
        let exact = Allow::Exact(args(&["install", "--needed", "krita"]));
        assert!(exact.matches(&args(&["install", "--needed", "krita"])));
        assert!(!exact.matches(&args(&["install", "krita"])));
        assert!(!exact.matches(&args(&["remove", "krita"])));
        let built = Allow::Files { verb: "install-files".into(), flags: args(&["--needed", "--deps"]), dirs: args(&["/home/u/.cache/HowlStore/aur-build/foo/"]) };
        let dir = "/home/u/.cache/HowlStore/aur-build/foo";
        assert!(built.matches(&args(&["install-files", "--needed", &format!("{dir}/foo-1-x86_64.pkg.tar.zst")])));
        assert!(built.matches(&args(&["install-files", &format!("{dir}/a.pkg.tar.zst"), "--deps", &format!("{dir}/sub/b.pkg.tar.zst")])));
        for refused in [
            vec!["install-files".to_string()],
            args(&["install-files", "--needed"]),
            args(&["install-files", "/home/u/evil.pkg.tar.zst"]),
            args(&["install-files", &format!("{dir}/../../evil.pkg.tar.zst")]),
            args(&["install-files", &format!("{dir}/./a.pkg.tar.zst")]),
            args(&["install-files", "/home/u/.cache/HowlStore/aur-build/foobar/a.pkg.tar.zst"]),
            args(&["install-files", "--overwrite=*", &format!("{dir}/a.pkg.tar.zst")]),
            args(&["install-self", &format!("{dir}/a.pkg.tar.zst")]),
            args(&["install-files", "relative.pkg.tar.zst"]),
        ] {
            assert!(!built.matches(&refused), "{refused:?}");
        }
        let anywhere = Allow::Files { verb: "install-self".into(), flags: vec![], dirs: vec![] };
        assert!(anywhere.matches(&args(&["install-self", "/tmp/tmp.x/howlstore-2.pkg.tar.zst"])));
        assert!(!anywhere.matches(&args(&["install-self", "/tmp/../etc/x"])));
        let order = Order::Allow { job: 3, step: built.clone() };
        assert_eq!(serde_json::from_str::<Order>(&serde_json::to_string(&order).unwrap()).unwrap(), order);
    }

    #[test]
    fn uids_come_from_status() {
        assert_eq!(parse_uids("Name:\tx\nUid:\t1000\t1000\t1000\t1000\nGid:\t1\n"), Some([1000; 4]));
        assert_eq!(parse_uids("Uid:\t1000\t0\t0\t0\n"), Some([1000, 0, 0, 0]));
        assert_eq!(parse_uids("Uid:\t1000\n"), None);
        assert_eq!(parse_uids("Gid:\t1\n"), None);
    }

    #[test]
    fn only_descendants_count() {
        // 1 init ── 100 store ── 200 job runner ── 300 script ── 400 client;  1 ── 500 other program
        let parents = [(100, 1), (200, 100), (300, 200), (400, 300), (500, 1)];
        let parent = |pid| parents.iter().find(|(p, _)| *p == pid).map(|(_, up)| *up);
        assert!(descends_from(400, 100, parent));
        assert!(descends_from(100, 100, parent));
        assert!(!descends_from(500, 100, parent));
        assert!(!descends_from(1, 100, parent));
        assert!(!descends_from(999, 100, parent)); // Gone
        assert!(!descends_from(7, 100, |_| Some(7))); // A loop ends
    }
}
