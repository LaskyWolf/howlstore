//! AppImages the user imports: a private executable copy named after its SHA-256 and a menu launcher for it, both
//! under the user's data folder, with the name and icon the AppImage has inside.

use crate::appimage::{parse_update_info, update_info_text};
use crate::appimage_contents::{clean, entry_value, read_contents, Contents};
use crate::catalog::App;
use crate::launchers::{complete_base_name, desktop_quote};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

/// An I/O error as Qt words it: without Rust's " (os error N)" suffix.
fn message(error: std::io::Error) -> String {
    let text = error.to_string();
    text.split(" (os error").next().unwrap_or(&text).to_string()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The SHA-256 of a file; `None` when it cannot be read.
pub fn digest_file(path: &Path) -> Option<[u8; 32]> {
    let mut file = File::open(path).ok()?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).ok()?;
    Some(hash.finalize().into())
}

fn app_dir(data_root: &Path) -> PathBuf {
    data_root.join("HowlStore/appimages")
}

fn launcher_path(data_root: &Path, id: &str) -> PathBuf {
    data_root.join("applications").join(format!("howl-store-{id}.desktop"))
}

/// Writes through a temporary file next to path, so path is either complete or untouched (as QSaveFile does).
/// `fill` returns `Err` with a message to abandon the file.
fn save(path: &Path, fill: impl FnOnce(&mut File) -> Result<(), String>) -> Result<(), String> {
    let temporary = path.with_file_name(format!(".{}.part", path.file_name().unwrap_or_default().to_string_lossy()));
    let result = (|| {
        let mut file = File::create(&temporary).map_err(message)?;
        fill(&mut file)?;
        file.sync_all().map_err(message)?;
        fs::rename(&temporary, path).map_err(message)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Copies a type 1 or type 2 AppImage to `<data_root>/HowlStore/appimages/<sha256>.AppImage` (owner-only, executable)
/// and adds `<data_root>/applications/howl-store-<sha256>.desktop`. The source file is left in place. `data_root` is
/// the user's data folder, usually ~/.local/share. Returns the copy's path.
pub fn import_app_image(file: &Path, data_root: &Path) -> Result<PathBuf, String> {
    check_app_image_header(file)?;
    let id = hex(&digest_file(file).ok_or("Could not read the whole AppImage.")?);
    let title = clean(&complete_base_name(&file.to_string_lossy()), 200);
    let dest = prepare_destination(data_root, &id)?;
    // The copy is checked against the hash the id was made from: a file that changed while it was read is not imported.
    let mut source = File::open(file).map_err(message)?;
    save(&dest, |copy| {
        if copy_hashing(&mut source, copy)? != id {
            return Err("The source file changed during import. Try again.".into());
        }
        Ok(())
    })?;
    if fs::set_permissions(&dest, fs::Permissions::from_mode(0o700)).is_err() {
        let _ = fs::remove_file(&dest);
        return Err("Cannot make the imported AppImage executable.".into());
    }
    if describe(&dest, &title, &id, data_root).is_err() {
        let _ = fs::remove_file(&dest);
        remove_icons(data_root, &id);
        return Err("Cannot save the launcher. The imported copy was removed.".into());
    }
    Ok(dest)
}

/// Type 1 and type 2 AppImages are ELF files with "AI" and their type (1 or 2) at byte 8.
fn check_app_image_header(file: &Path) -> Result<(), String> {
    let mut header = Vec::with_capacity(16);
    File::open(file).map_err(message)?.take(16).read_to_end(&mut header).map_err(message)?;
    let app_image = header.len() == 16 && header.starts_with(b"\x7fELF") && &header[8..10] == b"AI" && matches!(header[10], 1 | 2);
    if !app_image {
        return Err("This file is not a type 1 or type 2 AppImage. Select an AppImage from its publisher.".into());
    }
    Ok(())
}

/// Creates the app and launcher folders and returns the path of the copy. Refused: a data folder whose path cannot
/// go on one line of a launcher, and an AppImage whose copy or launcher already exists.
fn prepare_destination(data_root: &Path, id: &str) -> Result<PathBuf, String> {
    if data_root.to_string_lossy().contains(['\n', '\r']) {
        return Err("The application data path contains unsupported characters.".into());
    }
    let folder = app_dir(data_root);
    if fs::create_dir_all(&folder).is_err() || fs::create_dir_all(data_root.join("applications")).is_err() {
        return Err("Cannot create the app or launcher folder.".into());
    }
    let dest = folder.join(format!("{id}.AppImage"));
    if dest.exists() || launcher_path(data_root, id).exists() {
        return Err("This AppImage is already imported, or its destination already exists.".into());
    }
    Ok(dest)
}

/// Copies everything left in `source` to `copy` and returns its SHA-256 in hex.
fn copy_hashing(source: &mut File, copy: &mut File) -> Result<String, String> {
    let mut hash = Sha256::new();
    let mut chunk = vec![0u8; 1024 * 1024];
    loop {
        let read = source.read(&mut chunk).map_err(message)?;
        if read == 0 {
            return Ok(hex(&hash.finalize()));
        }
        hash.update(&chunk[..read]);
        copy.write_all(&chunk[..read]).map_err(message)?;
    }
}

/// The launcher of an AppImage whose contents say nothing. Older versions of the store wrote only this, without DESCRIBED.
fn plain_entry(title: &str, dest: &Path, id: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName={title}\nExec={}\nIcon=application-x-executable\nTerminal=false\nCategories=Utility;\nX-HowlStore-AppImage={id}\n",
        desktop_quote(&dest.to_string_lossy())
    )
}

/// Marks a launcher written after its AppImage was read, so it is read once.
const DESCRIBED: &str = "X-HowlStore-Described=true\n";

fn remove_icons(data_root: &Path, id: &str) {
    for kind in ["png", "svg"] {
        let _ = fs::remove_file(app_dir(data_root).join(format!("{id}.{kind}")));
    }
}

/// Writes the launcher of an imported AppImage, and its icon next to it, from what it says about itself. `title` is its
/// name when it says nothing.
fn describe(dest: &Path, title: &str, id: &str, data_root: &Path) -> Result<(), String> {
    let entry = match read_contents(dest) {
        None => plain_entry(title, dest, id),
        Some(contents) => described_entry(contents, dest, id, data_root),
    };
    save(&launcher_path(data_root, id), |desktop| desktop.write_all((entry + DESCRIBED).as_bytes()).map_err(message))
}

/// The launcher built from what the AppImage says about itself; its icon is saved next to the copy.
fn described_entry(contents: Contents, dest: &Path, id: &str, data_root: &Path) -> String {
    let Contents { name, comment, categories, version, window_class, icon, .. } = contents;
    let mut entry = plain_entry(&name, dest, id);
    if let Some(icon) = icon.and_then(|(bytes, kind)| save_icon(data_root, id, &bytes, kind)) {
        entry = entry.replacen("Icon=application-x-executable", &format!("Icon={}", icon.replace('\\', r"\\")), 1);
    }
    if !categories.is_empty() {
        entry = entry.replacen("Categories=Utility;", &format!("Categories={categories}"), 1);
    }
    for (key, value) in [("Comment", comment), ("StartupWMClass", window_class), ("X-AppImage-Version", version)] {
        if !value.is_empty() {
            entry += &format!("{key}={value}\n");
        }
    }
    entry
}

/// Saves an icon as `<id>.<kind>` beside the imported copies; its path, or `None` when it could not be written.
fn save_icon(data_root: &Path, id: &str, bytes: &[u8], kind: &str) -> Option<String> {
    let path = app_dir(data_root).join(format!("{id}.{kind}"));
    save(&path, |file| file.write_all(bytes).map_err(message)).ok()?;
    Some(path.to_string_lossy().into_owned())
}

/// Imported AppImages whose launcher is still the one an older version of the store wrote. A launcher the user changed
/// is not among them.
fn undescribed(data_root: &Path) -> Vec<App> {
    let mut apps = imported_app_images(data_root);
    apps.retain(|app| fs::read_to_string(&app.launcher).is_ok_and(|text| text == plain_entry(&app.name, Path::new(&app.path), &app.id)));
    apps
}

pub fn has_undescribed(data_root: &Path) -> bool {
    !undescribed(data_root).is_empty()
}

/// Gives AppImages imported by older versions of the store their own name and icon.
pub fn describe_imported(data_root: &Path) {
    for app in undescribed(data_root) {
        let _ = describe(Path::new(&app.path), &app.name, &app.id, data_root);
    }
}

/// Removes an AppImage and its launcher, which is only deleted inside `home`. An imported copy is deleted with its icon;
/// a file the user keeps elsewhere goes to the trash through `trash`.
pub fn remove_app_image(path: &Path, launcher: &Path, data_root: &Path, home: &Path, trash: impl Fn(&Path) -> bool) -> Result<(), String> {
    let imported = plain_path(path) && path.parent() == Some(app_dir(data_root).as_path());
    let removed = if imported { fs::remove_file(path).is_ok() } else { plain_path(path) && trash(path) };
    if !removed {
        return Err(format!("The file could not be deleted: {}", path.display()));
    }
    if imported {
        remove_icons(data_root, &complete_base_name(&path.to_string_lossy()));
    }
    if removable_launcher(launcher, home) {
        let _ = fs::remove_file(launcher);
    }
    Ok(())
}

/// An absolute path without "..", so it cannot climb out of the folder it names.
fn plain_path(path: &Path) -> bool {
    path.is_absolute() && !path.components().any(|part| part == std::path::Component::ParentDir)
}

/// A launcher the store may delete: a plain path to a .desktop file inside `home`.
fn removable_launcher(launcher: &Path, home: &Path) -> bool {
    plain_path(launcher) && launcher.extension().is_some_and(|e| e == "desktop") && launcher.starts_with(home)
}

/// Imports a newer file of an imported AppImage and removes the old copy and its launcher; the old one stays when the
/// import fails.
pub fn replace_app_image(file: &Path, old_id: &str, data_root: &Path) -> Result<PathBuf, String> {
    static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9a-f]{64}$").unwrap());
    if !ID.is_match(old_id) {
        return Err("This is not an imported AppImage.".into());
    }
    let dest = import_app_image(file, data_root)?;
    let _ = fs::remove_file(app_dir(data_root).join(format!("{old_id}.AppImage")));
    let _ = fs::remove_file(launcher_path(data_root, old_id));
    remove_icons(data_root, old_id);
    Ok(dest)
}

/// What the Installed list says when an AppImage cannot be updated here; empty when its publisher names a place to look.
pub fn update_source(path: &Path) -> String {
    let known = update_info_text(path).and_then(|text| parse_update_info(&text)).is_some();
    if known { String::new() } else { "No update source".into() }
}

/// Every imported AppImage, sorted by file name; what it is comes from its launcher.
pub fn imported_app_images(data_root: &Path) -> Vec<App> {
    let folder = app_dir(data_root);
    let Ok(entries) = fs::read_dir(&folder) else { return Vec::new() };
    // Like QDir's listing: visible files only, the pattern and the order ignore case.
    let mut files: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.') && name.to_lowercase().ends_with(".appimage"))
        .collect();
    files.sort_by_key(|name| name.to_lowercase());
    files
        .into_iter()
        .map(|file| {
            let id = complete_base_name(&file);
            let launcher = launcher_path(data_root, &id);
            let text = String::from_utf8_lossy(&fs::read(&launcher).unwrap_or_default()).into_owned();
            let value = |key: &str, fallback: &str| Some(entry_value(&text, key)).filter(|v| !v.is_empty()).unwrap_or_else(|| fallback.into());
            App {
                path: folder.join(&file).to_string_lossy().into_owned(),
                name: value("Name", &id),
                version: value("X-AppImage-Version", ""),
                source: "AppImage".into(),
                remote: update_source(&folder.join(&file)),
                launcher: launcher.to_string_lossy().into_owned(),
                scope: "user".into(),
                summary: value("Comment", "Imported portable app"),
                icon: value("Icon", "application-x-executable").replace(r"\\", "\\"),
                id,
                ..Default::default()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_app_image(path: &Path) -> Vec<u8> {
        let mut bytes = vec![0u8; 64];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[8..11].copy_from_slice(b"AI\x02");
        fs::write(path, &bytes).unwrap();
        bytes
    }

    #[test]
    fn import_copies_and_adds_a_launcher() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("My App%25.AppImage");
        let bytes = fake_app_image(&source);
        let root = temp.path().join("user data");
        let imported = import_app_image(&source, &root).unwrap();
        assert!(fs::metadata(&imported).unwrap().permissions().mode() & 0o777 == 0o700 && source.exists());
        assert_eq!(fs::read(&imported).unwrap(), bytes);
        let apps = imported_app_images(&root);
        assert!(apps.len() == 1 && apps[0].name == "My App%25" && Path::new(&apps[0].path) == imported);
        let launcher = fs::read_to_string(root.join(format!("applications/howl-store-{}.desktop", apps[0].id))).unwrap();
        assert!(launcher.contains(&format!("Exec={}", desktop_quote(&imported.to_string_lossy()))));
        assert_eq!(apps[0].id, hex(&digest_file(&source).unwrap()));
        assert!(import_app_image(&source, &root).unwrap_err().contains("already"));

        let invalid = temp.path().join("fake.AppImage");
        fs::write(&invalid, "#!/bin/sh\necho not an AppImage\n").unwrap();
        assert!(import_app_image(&invalid, &temp.path().join("invalid-data")).is_err());
        assert!(!temp.path().join("invalid-data").exists());
        assert!(import_app_image(&temp.path().join("missing"), &root).unwrap_err().contains("No such file"));
    }

    #[test]
    fn the_name_and_icon_come_from_inside() {
        let temp = tempfile::tempdir().unwrap();
        let (home, root) = (temp.path(), temp.path().join("data"));
        let source = home.join("linux-x64.AppImage");
        crate::appimage_contents::tests::write_app_image(&source, "Tuxchii");
        let imported = import_app_image(&source, &root).unwrap();
        let check = || {
            let app = imported_app_images(&root).remove(0);
            assert_eq!((app.name.as_str(), app.summary.as_str(), app.version.as_str()), ("Tuxchii", "Plays_nthings", "6.5"));
            assert_eq!((app.remote.as_str(), app.icon.as_str()), ("No update source", &*imported.with_extension("png").to_string_lossy()));
            assert!(Path::new(&app.icon).is_file());
            let text = fs::read_to_string(&app.launcher).unwrap();
            assert!(text.contains("\nCategories=Game;\n") && text.contains("\nStartupWMClass=org.x.lichii\n") && text.ends_with(DESCRIBED));
            app
        };
        let app = check();
        // A launcher from an older version is described once; one the user changed is left alone
        let old = plain_entry("linux-x64", &imported, &app.id);
        fs::write(&app.launcher, &old).unwrap();
        assert!(has_undescribed(&root));
        describe_imported(&root);
        assert!(!has_undescribed(&root));
        check();
        let changed = old.replace("Terminal=false", "Terminal=true");
        fs::write(&app.launcher, &changed).unwrap();
        describe_imported(&root);
        assert_eq!(fs::read_to_string(&app.launcher).unwrap(), changed);
        // Replacing and removing take the icon along
        let newer = home.join("new.AppImage");
        crate::appimage_contents::tests::write_app_image(&newer, "Tuxchii 2");
        let second = replace_app_image(&newer, &app.id, &root).unwrap();
        assert!(!Path::new(&app.icon).exists() && second.with_extension("png").is_file());
        let app = imported_app_images(&root).remove(0);
        remove_app_image(&second, Path::new(&app.launcher), &root, home, |_| panic!("an imported copy is deleted")).unwrap();
        assert!(!second.exists() && !Path::new(&app.icon).exists() && !Path::new(&app.launcher).exists());
    }

    #[test]
    fn removal_stays_within_its_places() {
        let temp = tempfile::tempdir().unwrap();
        let (home, root) = (temp.path().join("home"), temp.path().join("home/data"));
        fs::create_dir_all(app_dir(&root)).unwrap();
        let (kept, outside) = (home.join("Own.AppImage"), temp.path().join("other.desktop"));
        fs::write(&kept, "x").unwrap();
        fs::write(&outside, "x").unwrap();
        // A file kept elsewhere is only ever trashed; a launcher outside home stays
        remove_app_image(&kept, &outside, &root, &home, |_| true).unwrap();
        assert!(kept.exists() && outside.exists());
        assert!(remove_app_image(&kept, &outside, &root, &home, |_| false).is_err());
        // Paths that climb out are refused before anything is touched
        let climbing = app_dir(&root).join("../../../Own.AppImage");
        assert!(remove_app_image(&climbing, &outside, &root, &home, |_| true).is_err());
        remove_app_image(&kept, &home.join("../other.desktop"), &root, &home, |_| true).unwrap();
        assert!(kept.exists() && outside.exists());
        // Inside home, only a .desktop file is deleted
        let (launcher, other) = (home.join("own.desktop"), home.join("own.txt"));
        fs::write(&launcher, "x").unwrap();
        fs::write(&other, "x").unwrap();
        remove_app_image(&kept, &other, &root, &home, |_| true).unwrap();
        assert!(other.exists());
        remove_app_image(&kept, &launcher, &root, &home, |_| true).unwrap();
        assert!(!launcher.exists());
        // A relative path is neither deleted nor trashed
        assert!(remove_app_image(Path::new("Own.AppImage"), &launcher, &root, &home, |_| true).is_err());
    }

    #[test]
    fn import_refuses_a_data_path_with_line_breaks() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("Foo.AppImage");
        fake_app_image(&source);
        let root = temp.path().join("bad\ndata");
        assert_eq!(import_app_image(&source, &root).unwrap_err(), "The application data path contains unsupported characters.");
        assert!(!root.exists());
        let short = temp.path().join("short.AppImage");
        fs::write(&short, b"\x7fELF\0\0\0\0AI\x02").unwrap();
        assert!(import_app_image(&short, &temp.path().join("data")).unwrap_err().contains("not a type 1 or type 2"));
    }

    #[test]
    fn replace_removes_the_old_copy() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("data");
        let old = temp.path().join("Foo.AppImage");
        fake_app_image(&old);
        let first = import_app_image(&old, &root).unwrap();
        let old_id = complete_base_name(&first.to_string_lossy());
        let mut newer = fs::read(&old).unwrap();
        newer.push(1);
        fs::write(&old, &newer).unwrap();
        assert!(replace_app_image(&old, "../x", &root).is_err());
        let second = replace_app_image(&old, &old_id, &root).unwrap();
        assert!(!first.exists() && second.exists() && !launcher_path(&root, &old_id).exists());
        assert_eq!(imported_app_images(&root).len(), 1);
    }
}
