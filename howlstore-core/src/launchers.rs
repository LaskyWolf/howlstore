//! Menu entries (.desktop files) the user can start, the quoting their Exec lines need, and how a version change is
//! shown.

use crate::catalog::letter_or_number;
use std::collections::HashSet;
use std::path::Path;

/// A menu entry (.desktop file) the user can start.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Launcher {
    pub id: String,
    pub name: String,
    pub comment: String,
    pub icon: String,
    pub exec: String,
    pub path: String,
    pub flatpak: bool,
}

/// A file name without its last extension, like QFileInfo::completeBaseName: "org.a.B.desktop" -> "org.a.B".
pub(crate) fn complete_base_name(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').map_or(name, |(base, _)| base).to_string()
}

/// `None` when the entry is hidden, is not an application, is for another desktop, or only starts a Steam game.
/// `language` is a locale name like "it_IT".
pub fn parse_launcher(path: &str, text: &[u8], language: &str) -> Option<Launcher> {
    let entry = DesktopEntry::read(text, language);
    if !entry.startable() || !entry.for_kde() {
        return None;
    }
    let DesktopEntry { name, comment, local_name, local_comment, icon, exec, .. } = entry;
    let name = if local_name.is_empty() { name } else { local_name };
    if name.is_empty() {
        return None;
    }
    Some(Launcher {
        id: complete_base_name(path),
        name,
        comment: if local_comment.is_empty() { comment } else { local_comment },
        icon,
        exec,
        path: path.into(),
        flatpak: path.contains("/flatpak/exports/"),
    })
}

/// The keys of a [Desktop Entry] group that decide whether and how a launcher is shown.
#[derive(Default)]
struct DesktopEntry {
    /// "[it_IT]" and "[it]": the tags of names in the user's language
    local_key: String,
    short_key: String,
    name: String,
    comment: String,
    local_name: String,
    local_comment: String,
    icon: String,
    exec: String,
    kind: String,
    only_show_in: String,
    hidden: bool,
}

impl DesktopEntry {
    fn read(text: &[u8], language: &str) -> Self {
        let short_language = language.split('_').next().unwrap_or("");
        let mut entry = DesktopEntry { local_key: format!("[{language}]"), short_key: format!("[{short_language}]"), ..Default::default() };
        for (key, value) in entry_pairs(text) {
            entry.set(&key, value);
        }
        entry
    }

    fn set(&mut self, key: &str, value: String) {
        match key {
            "Name" => self.name = value,
            _ if self.localized(key, "Name", &self.local_name) => self.local_name = value,
            "Comment" => self.comment = value,
            _ if self.localized(key, "Comment", &self.local_comment) => self.local_comment = value,
            "Icon" => self.icon = value,
            "Exec" => self.exec = value,
            "Type" => self.kind = value,
            "OnlyShowIn" => self.only_show_in = value,
            "NoDisplay" | "Hidden" => self.hidden |= value.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }

    /// True when key is `field` in the user's language. "Name[it_IT]" always wins; "Name[it]" only fills an empty
    /// `current`.
    fn localized(&self, key: &str, field: &str, current: &str) -> bool {
        key.strip_prefix(field).is_some_and(|tag| tag == self.local_key || (tag == self.short_key && current.is_empty()))
    }

    /// A visible application that starts something other than a Steam game; games are managed by Steam.
    fn startable(&self) -> bool {
        !self.hidden && self.kind == "Application" && !self.exec.is_empty() && !self.exec.contains("steam://rungameid")
    }

    fn for_kde(&self) -> bool {
        self.only_show_in.is_empty() || self.only_show_in.split(';').any(|desktop| desktop == "KDE")
    }
}

/// The trimmed `key=value` lines of the [Desktop Entry] group, in order. Comments and other groups are skipped.
fn entry_pairs(text: &[u8]) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut in_entry = false;
    for raw in text.split(|&b| b == b'\n') {
        let line = String::from_utf8_lossy(raw);
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=').filter(|(key, _)| !key.is_empty()) {
            pairs.push((key.trim().to_string(), value.trim().to_string()));
        }
    }
    pairs
}

/// Every visible launcher in these folders and their subfolders. Like the menu, the first folder that has an ID wins,
/// so a user entry hides the system one. Hidden files and folders and linked folders are skipped, as Qt's directory
/// iterator does.
pub fn scan_launchers(dirs: &[&Path], language: &str) -> Vec<Launcher> {
    fn walk(dir: &Path, found: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        let mut entries: Vec<_> = entries.flatten().filter(|e| !e.file_name().to_string_lossy().starts_with('.')).collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                walk(&path, found);
            } else if path.is_file() && entry.file_name().to_string_lossy().to_lowercase().ends_with(".desktop") {
                found.push(path);
            }
        }
    }
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for dir in dirs {
        let mut files = Vec::new();
        walk(dir, &mut files);
        for path in files {
            let id = path.strip_prefix(dir).unwrap_or(&path).to_string_lossy().replace('/', "-");
            if !seen.insert(id) {
                continue;
            }
            let Ok(text) = std::fs::read(&path) else { continue };
            if let Some(launcher) = parse_launcher(&path.to_string_lossy(), &text, language) {
                result.push(launcher);
            }
        }
    }
    result
}

/// The program an AppImage launcher starts, without quotes and arguments.
pub fn launcher_program(exec: &str) -> String {
    let trimmed = exec.trim();
    match trimmed.strip_prefix('"') {
        Some(rest) => rest.split('"').next().unwrap_or("").to_string(),
        None => trimmed.split(' ').next().unwrap_or("").to_string(),
    }
}

/// A path as one quoted argument of a desktop file's Exec line. Exec first unescapes the value, then parses quoted
/// arguments, so backslashes and the characters special inside quotes are escaped twice.
pub fn desktop_quote(path: &str) -> String {
    let mut quoted = path.replace('\\', r"\\\\");
    for c in ['"', '`', '$'] {
        quoted = quoted.replace(c, &format!(r"\\{c}"));
    }
    format!("\"{}\"", quoted.replace('%', "%%"))
}

/// Like QString::toHtmlEscaped.
fn html_escaped(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Both versions as rich text with only the part that changed coloured: the old one red, the new one green.
pub fn version_diff(from: &str, to: &str) -> (String, String) {
    let wrap = |text: &[char], color: &str| {
        if text.is_empty() {
            return String::new();
        }
        format!("<span style=\"color:{color}; font-weight:600\">{}</span>", html_escaped(&text.iter().collect::<String>()))
    };
    let (from, to): (Vec<char>, Vec<char>) = (from.chars().collect(), to.chars().collect());
    let mut prefix = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    // Do not cut a number in half: step back to the start of the version part that differs.
    let continues = |at: usize| from.get(at).is_some_and(|&c| letter_or_number(c)) || to.get(at).is_some_and(|&c| letter_or_number(c));
    while prefix > 0 && letter_or_number(from[prefix - 1]) && continues(prefix) {
        prefix -= 1;
    }
    // Everything from the first difference to the end is coloured, so "2.5.2-1.1" and "2.5.3-1.1" differ from the "2" on.
    let head = html_escaped(&from[..prefix].iter().collect::<String>());
    (head.clone() + &wrap(&from[prefix..], "#da4453"), head + &wrap(&to[prefix..], "#27ae60"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use regex::Regex;

    #[test]
    fn desktop_quoting() {
        assert_eq!(desktop_quote("/tmp/my app%20.AppImage"), "\"/tmp/my app%%20.AppImage\"");
        assert_eq!(desktop_quote("/tmp/a$b`c\"d\\e"), "\"/tmp/a\\\\$b\\\\`c\\\\\"d\\\\\\\\e\"");
        assert_eq!(launcher_program("\"/opt/My App.AppImage\" %U"), "/opt/My App.AppImage");
        assert_eq!(launcher_program("  /opt/a.AppImage --x"), "/opt/a.AppImage");
    }

    #[test]
    fn launchers() {
        let mpv = parse_launcher(
            "/usr/share/applications/mpv.desktop",
            b"[Desktop Entry]\nType=Application\nName=mpv\nName[it]=Lettore mpv\nComment=Video player\nExec=mpv %U\nIcon=mpv\n[Desktop Action x]\nName=Other\n",
            "it_IT",
        )
        .unwrap();
        assert!(mpv.name == "Lettore mpv" && mpv.comment == "Video player" && mpv.id == "mpv" && !mpv.flatpak);
        assert!(!parse_launcher("/x/org.a.B.desktop", b"[Desktop Entry]\nType=Application\nName=B\nExec=b", "en_US").unwrap().flatpak);
        assert!(
            parse_launcher("/v/flatpak/exports/share/applications/org.a.B.desktop", b"[Desktop Entry]\nType=Application\nName=B\nExec=b", "en_US")
                .unwrap()
                .flatpak
        );
        assert_eq!(parse_launcher("/x/org.a.B.desktop", b"[Desktop Entry]\nType=Application\nName=B\nExec=b", "en_US").unwrap().id, "org.a.B");
        assert_eq!(parse_launcher("/x/h.desktop", b"[Desktop Entry]\nType=Application\nName=H\nExec=h\nNoDisplay=true", "en_US"), None); // hidden
        assert_eq!(parse_launcher("/x/l.desktop", b"[Desktop Entry]\nType=Link\nName=L\nExec=l", "en_US"), None); // not an application
        assert_eq!(parse_launcher("/x/g.desktop", b"[Desktop Entry]\nType=Application\nName=G\nOnlyShowIn=GNOME;", "en_US"), None); // no Exec, other desktop
        assert_eq!(parse_launcher("/x/s.desktop", b"[Desktop Entry]\nType=Application\nName=Game\nExec=steam steam://rungameid/1", "en_US"), None);
        // Steam game
    }

    #[test]
    fn launcher_keys() {
        let entry = |extra: &str| format!("[Desktop Entry]\nType=Application\nExec=x\nName=N\nComment=C\n{extra}");
        let parse = |extra: &str| parse_launcher("/x/a.desktop", entry(extra).as_bytes(), "it_IT");
        let names = parse("Name[it_IT]=Full\nName[it]=Short\nComment[it]=Uno\nComment[it]=Due\n# Name=Comment\n=x\n").unwrap();
        assert_eq!((names.name.as_str(), names.comment.as_str()), ("Full", "Uno"));
        assert_eq!(parse("OnlyShowIn=GNOME;KDE;\nIcon=i\n").unwrap().icon, "i");
        assert_eq!(parse("Hidden=TRUE\n"), None);
        assert_eq!(parse_launcher("/x/a.desktop", b"[Desktop Entry]\nType=Application\nExec=x\nName[it]=\n", "it_IT"), None);
    }

    #[test]
    fn scanning_prefers_the_first_folder() {
        let (user, system) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let entry = |name: &str| format!("[Desktop Entry]\nType=Application\nName={name}\nExec=x\n");
        std::fs::write(user.path().join("a.desktop"), entry("User A")).unwrap();
        std::fs::create_dir(system.path().join("kde")).unwrap();
        std::fs::write(system.path().join("a.desktop"), entry("System A")).unwrap();
        std::fs::write(system.path().join("kde/b.desktop"), entry("B")).unwrap();
        std::fs::write(system.path().join(".hidden.desktop"), entry("Hidden")).unwrap();
        let found = scan_launchers(&[user.path(), system.path()], "en_US");
        let names: Vec<&str> = found.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["User A", "B"]);
    }

    #[test]
    fn version_changes() {
        let plain = |html: &str| Regex::new("<[^>]*>").unwrap().replace_all(html, "").into_owned();
        let kernel = version_diff("7.2.9-2", "7.2.11-1");
        assert!(plain(&kernel.0) == "7.2.9-2" && plain(&kernel.1) == "7.2.11-1" && kernel.0.starts_with("7.2.<span") && kernel.1.contains(">11-1<"));
        assert_eq!(version_diff("5.2.9", "5.3.0").1, "5.<span style=\"color:#27ae60; font-weight:600\">3.0</span>");
        let longer = version_diff("1.10", "1.1"); // Whole numbers change, never half a number
        assert!(longer.0.contains(">10<") && longer.1.contains(">1<"));
        assert_eq!(version_diff("262.1", "262.1.1").0, "262.1");
        assert!(version_diff("262.1", "262.1.1").1.contains(">.1<"));
        assert_eq!(plain(&version_diff("2.5.2-1.1", "2.5.3-1.1").1), "2.5.3-1.1");
        assert!(version_diff("2.5.2-1.1", "2.5.3-1.1").1.contains(">3-1.1<"));
        assert_eq!(version_diff("2.0", "2.0").0, "2.0");
    }
}
