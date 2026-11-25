//! The system the store runs on, detected once. HOWLSTORE_OS_RELEASE names another os-release file, to try the
//! Fedora or Debian code paths on any machine.

use howlstore_core::distro::{detect, Distro};
use std::sync::OnceLock;

pub fn current() -> &'static Distro {
    static CURRENT: OnceLock<Distro> = OnceLock::new();
    CURRENT.get_or_init(|| {
        let path = std::env::var("HOWLSTORE_OS_RELEASE").unwrap_or_else(|_| "/etc/os-release".into());
        let text = std::fs::read_to_string(&path).or_else(|_| std::fs::read_to_string("/usr/lib/os-release")).unwrap_or_default();
        detect(&text, crate::activity::find_executable("pkcon").is_some())
    })
}
