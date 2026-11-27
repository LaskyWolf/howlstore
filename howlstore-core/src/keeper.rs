//! The rules of the unlocked root helper ("keeper"). One password starts it as root for [`LIFETIME`]; during that time
//! the store's own jobs reach `howlstore-root` through its socket instead of asking again. This module holds what can be
//! checked without the system: the request format, which requests are accepted, and the family tree of processes.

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
