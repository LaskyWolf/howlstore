//! Which system the store runs on, read from /etc/os-release. Arch and the systems built on it use pacman directly;
//! Fedora, Debian and the systems built on them use PackageKit (`pkcon`), which asks for the password itself.

/// How the store installs, removes and updates system packages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Manager {
    Pacman,
    PackageKit,
    /// Neither: only Flatpak and AppImages
    None,
}

/// The package format, for the read-only questions (which package owns a file, what is installed).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Family {
    #[default]
    Arch,
    /// rpm: Fedora, RHEL, openSUSE
    Rpm,
    /// dpkg: Debian, Ubuntu, Mint
    Deb,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Distro {
    pub family: Family,
    pub manager: Manager,
    /// The system's own name, e.g. "Fedora Linux", shown as the source of its packages
    pub name: String,
}

impl Distro {
    pub fn is_arch(&self) -> bool {
        self.family == Family::Arch
    }

    /// The command that installs the descriptions and icons of repository apps; empty when unknown.
    pub fn metadata_command(&self) -> &'static str {
        match self.family {
            Family::Arch => "sudo pacman -S --needed archlinux-appstream-data",
            Family::Rpm => "sudo dnf install appstream-data",
            // apt downloads the catalogue on its next update once appstream is installed
            Family::Deb => "sudo apt install appstream && sudo apt update",
            Family::Other => "",
        }
    }
}

fn value<'a>(os_release: &'a str, key: &str) -> &'a str {
    os_release
        .lines()
        .find_map(|line| line.strip_prefix(key).and_then(|rest| rest.strip_prefix('=')))
        .map(|v| v.trim().trim_matches('"').trim_matches('\''))
        .unwrap_or_default()
}

/// `os_release`: the text of /etc/os-release. `has_pkcon`: PackageKit's command-line tool is installed.
pub fn detect(os_release: &str, has_pkcon: bool) -> Distro {
    let ids: Vec<&str> = std::iter::once(value(os_release, "ID")).chain(value(os_release, "ID_LIKE").split_whitespace()).collect();
    let has = |names: &[&str]| ids.iter().any(|id| names.contains(id));
    let family = if has(&["arch", "cachyos", "manjaro", "endeavouros", "garuda"]) {
        Family::Arch
    } else if has(&["fedora", "rhel", "centos", "suse", "opensuse"]) {
        Family::Rpm
    } else if has(&["debian", "ubuntu"]) {
        Family::Deb
    } else {
        Family::Other
    };
    let manager = match family {
        Family::Arch => Manager::Pacman,
        _ if has_pkcon => Manager::PackageKit,
        _ => Manager::None,
    };
    let name = [value(os_release, "NAME"), value(os_release, "ID")].into_iter().find(|n| !n.is_empty()).unwrap_or("Linux").to_string();
    Distro { family, manager, name }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn systems_and_their_managers() {
        let cachy = detect("NAME=\"CachyOS Linux\"\nID=cachyos\nID_LIKE=arch\n", true);
        assert_eq!((cachy.family, cachy.manager, cachy.name.as_str()), (Family::Arch, Manager::Pacman, "CachyOS Linux"));
        let fedora = detect("NAME=\"Fedora Linux\"\nID=fedora\nVERSION_ID=41\n", true);
        assert_eq!((fedora.family, fedora.manager, fedora.name.as_str()), (Family::Rpm, Manager::PackageKit, "Fedora Linux"));
        let mint = detect("NAME=\"Linux Mint\"\nID=linuxmint\nID_LIKE=\"ubuntu debian\"\n", true);
        assert_eq!((mint.family, mint.manager), (Family::Deb, Manager::PackageKit));
        assert_eq!(detect("ID=debian\n", false).manager, Manager::None, "no PackageKit: Flatpak and AppImages only");
        assert_eq!(detect("ID=nixos\n", true).family, Family::Other);
        assert_eq!(detect("", false).name, "Linux");
    }
}
