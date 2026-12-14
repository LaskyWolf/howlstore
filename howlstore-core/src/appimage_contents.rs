//! What an AppImage says about itself: the menu entry and the icon inside its SquashFS image. The file is only read,
//! never run, and everything in it comes from its publisher: sizes are limited and text is cleaned.

use crate::appimage::{is_elf64_le, le_number};
use crate::launchers::{complete_base_name, launcher_program};
use backhand::{FilesystemReader, InnerNode, SquashfsFileReader};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};

const MAX_FILES: u32 = 200_000;
const MAX_ENTRY: u64 = 64 * 1024;
const MAX_ICON: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Contents {
    pub name: String,
    pub comment: String,
    /// As in a desktop file: "Game;Emulator;"
    pub categories: String,
    pub version: String,
    /// What the desktop matches the app's windows with
    pub window_class: String,
    /// The icon's bytes and "png" or "svg"
    pub icon: Option<(Vec<u8>, &'static str)>,
    /// Names its settings, data and cache folders may have
    pub names: Vec<String>,
}

/// A value that fits one line of a desktop file: no control characters or backslashes (its escapes), at most `limit`
/// characters.
pub(crate) fn clean(text: &str, limit: usize) -> String {
    let text: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(limit).collect();
    text.replace('\\', "_").trim().to_string()
}

/// The unlocalized value of a key in the [Desktop Entry] group; empty when absent.
pub(crate) fn entry_value(text: &str, key: &str) -> String {
    let mut in_entry = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
        } else if let Some((found, value)) = line.split_once('=').filter(|_| in_entry) {
            if found.trim() == key {
                return value.trim().to_string();
            }
        }
    }
    String::new()
}

/// Where the SquashFS image starts: right after the ELF runtime, whose section table ends it.
fn payload_offset(file: &mut File) -> Option<u64> {
    let mut head = [0u8; 64];
    file.read_exact(&mut head).ok()?;
    if !is_elf64_le(&head) {
        return None;
    }
    let offset = le_number(&head, 0x28, 8).checked_add(le_number(&head, 0x3A, 2) * le_number(&head, 0x3C, 2))?;
    let mut start = [0u8; 8];
    file.seek(SeekFrom::Start(offset)).ok()?;
    file.read_exact(&mut start).ok()?;
    let files = u32::from_le_bytes(start[4..].try_into().ok()?);
    (&start[..4] == b"hsqs" && files <= MAX_FILES).then_some(offset)
}

/// "png" or "svg" and how well the icon suits a list and a menu (its size up to 512 pixels). `None` for anything else.
fn icon_kind(bytes: &[u8]) -> Option<(&'static str, u32)> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.get(12..16) == Some(b"IHDR") {
        let side = |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
        let (width, height) = (side(16)?, side(20)?);
        let usable = (1..=4096).contains(&width) && (1..=4096).contains(&height);
        return usable.then(|| ("png", width.min(height).min(512)));
    }
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(4096)]).into_owned();
    // Below a 256-pixel PNG: Qt draws only part of SVG
    (head.trim_start_matches('\u{feff}').trim_start().starts_with('<') && head.contains("<svg")).then_some(("svg", 255))
}

/// An absolute path inside the image. ".." never leaves its root.
fn inside(base: &Path, target: &Path) -> PathBuf {
    let mut path = PathBuf::from("/");
    for part in base.join(target).components() {
        match part {
            Component::Normal(name) => path.push(name),
            Component::ParentDir => {
                path.pop();
            }
            _ => {}
        }
    }
    path
}

enum Node<'a> {
    File(&'a SquashfsFileReader),
    Link(&'a Path),
}

/// The file a path names, through at most eight links.
// ponytail: follows links to files, not folders inside a path; resolve every part if an AppImage needs it
fn resolve<'a>(nodes: &HashMap<&Path, Node<'a>>, path: &Path) -> Option<&'a SquashfsFileReader> {
    let mut path = path.to_path_buf();
    for _ in 0..8 {
        match nodes.get(path.as_path())? {
            Node::File(file) => return Some(file),
            Node::Link(target) => path = inside(path.parent()?, target),
        }
    }
    None
}

/// Names the app's own folders may have. Names that many apps share, and the store's own, are left out.
fn folder_names(name: &str, desktop_id: &str, exec: &str, window_class: &str, icon: &str) -> Vec<String> {
    const SHARED: [&str; 18] = [
        "apprun", "app", "application", "bash", "default", "electron", "env", "howlstore", "icon", "java", "launcher", "logo", "main", "python",
        "python3", "run", "start", "wine",
    ];
    let program = launcher_program(exec);
    let program = program.rsplit('/').next().unwrap_or_default();
    let mut names: Vec<String> = Vec::new();
    for found in [name, desktop_id, program, window_class, icon] {
        let key = found.to_lowercase();
        if !found.is_empty() && !found.contains('/') && !SHARED.contains(&key.as_str()) && !names.iter().any(|n| n.to_lowercase() == key) {
            names.push(found.to_string());
        }
    }
    names
}

/// The SquashFS image inside an AppImage file.
fn open_image(path: &Path) -> Option<FilesystemReader<'static>> {
    let mut file = File::open(path).ok()?;
    let offset = payload_offset(&mut file)?;
    file.rewind().ok()?;
    FilesystemReader::from_reader_with_offset(BufReader::new(file), offset).ok()
}

/// The image's files and links by path, and the reader that gives their bytes.
struct Image<'a, 'b> {
    reader: &'a FilesystemReader<'b>,
    nodes: HashMap<&'a Path, Node<'a>>,
}

impl<'a, 'b> Image<'a, 'b> {
    fn new(reader: &'a FilesystemReader<'b>) -> Self {
        let mut nodes = HashMap::new();
        for node in reader.files() {
            match &node.inner {
                InnerNode::File(file) => nodes.insert(node.fullpath.as_path(), Node::File(file)),
                InnerNode::Symlink(link) => nodes.insert(node.fullpath.as_path(), Node::Link(link.link.as_path())),
                _ => None,
            };
        }
        Self { reader, nodes }
    }

    /// The bytes of the file a path names; `None` when it is missing or larger than `limit`.
    fn content(&self, path: &Path, limit: u64) -> Option<Vec<u8>> {
        let file = resolve(&self.nodes, path)?;
        if file.file_len() as u64 > limit {
            return None;
        }
        let mut bytes = Vec::new();
        self.reader.file(file).reader().take(limit).read_to_end(&mut bytes).ok()?;
        Some(bytes)
    }

    /// The menu entry: the first .desktop file at the top of the image.
    fn menu_entry(&self) -> Option<&'a Path> {
        let top_desktop = |p: &&Path| p.parent() == Some(Path::new("/")) && p.extension().is_some_and(|e| e == "desktop");
        self.nodes.keys().copied().filter(top_desktop).min()
    }

    /// Every picture named like the icon (at most 32), and the one AppImage tools use. The best usable one wins; on a
    /// tie, the first.
    fn best_icon(&self, icon_name: &str) -> Option<(Vec<u8>, &'static str)> {
        let named = |p: &&Path| p.extension().is_some_and(|e| e == "png" || e == "svg") && p.file_stem().is_some_and(|stem| *stem == *icon_name);
        let mut pictures: Vec<&Path> = self.nodes.keys().copied().filter(named).collect();
        pictures.sort();
        pictures.truncate(32);
        pictures.push(Path::new("/.DirIcon"));
        let mut best = 0;
        let mut icon = None;
        for bytes in pictures.into_iter().filter_map(|p| self.content(p, MAX_ICON)) {
            if let Some((kind, score)) = icon_kind(&bytes).filter(|(_, score)| *score > best) {
                (best, icon) = (score, Some((bytes, kind)));
            }
        }
        icon
    }
}

fn read(path: &Path) -> Option<Contents> {
    let reader = open_image(path)?;
    let image = Image::new(&reader);
    let desktop = image.menu_entry()?;
    let entry = String::from_utf8_lossy(&image.content(desktop, MAX_ENTRY)?).into_owned();
    let value = |key: &str, limit: usize| clean(&entry_value(&entry, key), limit);
    let name = value("Name", 60); // Also the name of a downloaded update, so it must fit a file name
    if name.is_empty() {
        return None;
    }
    let desktop_id = clean(&complete_base_name(&desktop.to_string_lossy()), 200);
    let (class, icon_name) = (value("StartupWMClass", 200), value("Icon", 200));
    Some(Contents {
        names: folder_names(&name, &desktop_id, &entry_value(&entry, "Exec"), &class, &icon_name),
        name,
        comment: value("Comment", 300),
        categories: value("Categories", 300),
        version: value("X-AppImage-Version", 60),
        window_class: if class.is_empty() { desktop_id } else { class }, // Wayland windows usually carry the entry's ID
        icon: image.best_icon(&icon_name),
    })
}

/// `None` when the file has no readable SquashFS image (type 1 AppImages, damaged files) or no menu entry.
pub fn read_contents(path: &Path) -> Option<Contents> {
    // A damaged image must not take the store down with it
    std::panic::catch_unwind(|| read(path)).ok().flatten()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use backhand::{FilesystemWriter, NodeHeader};
    use std::io::Cursor;

    fn png(side: u32) -> Vec<u8> {
        [b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".as_slice(), &side.to_be_bytes(), &side.to_be_bytes()].concat()
    }

    /// An AppImage whose menu entry and icon are links, as appimagetool makes them.
    pub(crate) fn write_app_image(path: &Path, name: &str) {
        let entry = format!(
            "# made by a tool\n[Desktop Action x]\nName=Wrong\n[Desktop Entry]\nName={name}\nName[it]=Altro\nComment=Plays\\nthings\nExec=lichii %U\n\
             Icon=lichii\nCategories=Game;\nX-AppImage-Version=6.5\n"
        );
        let mut image = FilesystemWriter::default();
        let header = NodeHeader::default();
        image.push_dir_all("usr/share/applications", header).unwrap();
        image.push_dir_all("usr/share/icons", header).unwrap();
        image.push_file(Cursor::new(entry), "usr/share/applications/org.x.lichii.desktop", header).unwrap();
        image.push_file(Cursor::new(png(64)), "usr/share/icons/lichii.png", header).unwrap();
        image.push_file(Cursor::new(png(256)), "real.png", header).unwrap();
        image.push_symlink("usr/share/applications/org.x.lichii.desktop", "org.x.lichii.desktop", header).unwrap();
        image.push_symlink("../../real.png", "lichii.png", header).unwrap(); // Stays inside the image
        image.push_symlink("lichii.png", ".DirIcon", header).unwrap();
        let mut squashfs = Cursor::new(Vec::new());
        image.write(&mut squashfs).unwrap();
        let mut elf = vec![0u8; 64];
        elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        elf[8..11].copy_from_slice(b"AI\x02");
        elf[0x28] = 64; // An empty section table right after the header
        std::fs::write(path, [elf, squashfs.into_inner()].concat()).unwrap();
    }

    #[test]
    fn reads_the_entry_and_the_best_icon_through_links() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("a.AppImage");
        write_app_image(&path, "Tux\tchii");
        let found = read_contents(&path).unwrap();
        assert_eq!((found.name.as_str(), found.comment.as_str(), found.version.as_str()), ("Tux chii", "Plays_nthings", "6.5"));
        assert_eq!((found.categories.as_str(), found.window_class.as_str()), ("Game;", "org.x.lichii"));
        assert_eq!(found.icon, Some((png(256), "png")));
        assert_eq!(found.names, ["Tux chii", "org.x.lichii", "lichii"]);
        // Cut short or not an AppImage at all: nothing, and no panic
        let bytes = std::fs::read(&path).unwrap();
        for length in (0..bytes.len()).step_by(7) {
            std::fs::write(&path, &bytes[..length]).unwrap();
            let _ = read_contents(&path);
        }
        std::fs::write(&path, &bytes[..100]).unwrap();
        assert_eq!(read_contents(&path), None);
    }

    #[test]
    fn an_entry_without_a_name_says_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("a.AppImage");
        write_app_image(&path, " ");
        assert_eq!(read_contents(&path), None);
    }

    #[test]
    fn names_links_and_pictures_are_checked() {
        assert_eq!(folder_names("Eden", "dev.eden", "AppRun --x", "eden", "icon"), ["Eden", "dev.eden"]);
        assert!(folder_names("HowlStore", "electron", "/usr/bin/python3", "", "a/b").is_empty());
        assert_eq!(inside(Path::new("/usr"), Path::new("../../../etc/./x")), Path::new("/etc/x"));
        assert_eq!(icon_kind(&png(1024)), Some(("png", 512)));
        assert_eq!(icon_kind(&png(100_000)), None);
        assert_eq!(icon_kind(b"<?xml version=\"1.0\"?><svg/>"), Some(("svg", 255)));
        assert_eq!(icon_kind(b"#!/bin/sh <svg"), None);
        assert_eq!(clean(" a\nb\\c ", 5), "a b_");
    }
}
