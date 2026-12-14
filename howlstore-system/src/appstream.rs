//! AppStream catalogues: the descriptions, icons and screenshots of apps, published by the system (Arch's
//! `archlinux-appstream-data`, Fedora's `appstream-data`, Debian's DEP-11 files in [`crate::dep11`]),
//! by every Flatpak remote, and by HowlStore itself for apps nobody else describes.
//!
//! The files are read as a stream: Flathub's catalogue is about 50 MB of XML, and a tree of it would need several
//! hundred megabytes.

use flate2::read::GzDecoder;
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Icon {
    /// "cached", "stock" or "remote"
    pub kind: String,
    pub width: u32,
    /// File name for cached icons, theme name for stock icons, address for remote icons.
    pub value: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Image {
    /// "source" or "thumbnail"
    pub kind: String,
    pub width: u32,
    pub height: u32,
    pub url: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    /// Seconds since 1970; 0 when the release has no date.
    pub timestamp: i64,
    /// AppStream markup (`<p>`, `<ul>`, `<li>`, `<em>`, `<code>`).
    pub description: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Component {
    pub id: String,
    /// The catalogue it comes from: "archlinux-arch-extra", a Flatpak remote such as "flathub", or "howlstore".
    pub origin: String,
    pub name: String,
    pub summary: String,
    /// AppStream markup.
    pub description: String,
    pub pkgnames: Vec<String>,
    /// "app/org.kde.krita/x86_64/stable"
    pub flatpak_bundle: Option<String>,
    /// (kind, address): homepage, bugtracker, help, donation, translate, vcs-browser, contribute, faq
    pub urls: Vec<(String, String)>,
    pub categories: Vec<String>,
    pub keywords: Vec<String>,
    pub desktop_id: Option<String>,
    /// Newest first.
    pub releases: Vec<Release>,
    pub icons: Vec<Icon>,
    /// One list of images per screenshot, the default screenshot first.
    pub screenshots: Vec<Vec<Image>>,
    /// The folder holding this catalogue's cached icons by size ("64x64/name.png").
    pub icon_root: Option<PathBuf>,
}

impl Component {
    /// The cached icon file, the 64-pixel one or larger when there is one.
    pub fn cached_icon(&self) -> Option<PathBuf> {
        let root = self.icon_root.as_ref()?;
        let mut found = None;
        for icon in self.icons.iter().filter(|icon| icon.kind == "cached" && !icon.value.contains('/')) {
            let path = root.join(format!("{0}x{0}", icon.width)).join(&icon.value);
            if path.exists() {
                found = Some(path);
                if icon.width >= 64 {
                    break;
                }
            }
        }
        found
    }

    /// For catalogues without icon files (Debian's, by default): the largest https icon, else the theme icon name.
    pub fn fallback_icon(&self) -> Option<&str> {
        let remote = self.icons.iter().filter(|i| i.kind == "remote" && i.value.starts_with("https://")).max_by_key(|i| i.width);
        // A stock icon is a theme name; a path or address there would make the window load a file or a page
        let stock = self.icons.iter().find(|i| i.kind == "stock" && !i.value.contains('/') && !i.value.contains(':'));
        remote.or(stock).map(|i| i.value.as_str())
    }

    /// Up to `limit` https screenshot addresses, each the image closest to 900 × 500.
    pub fn screenshot_urls(&self, limit: usize) -> Vec<String> {
        self.screenshots
            .iter()
            .filter_map(|images| {
                images.iter().filter(|image| image.url.starts_with("https://")).min_by_key(|image| {
                    if image.width == 0 {
                        u32::MAX - 1
                    } else {
                        image.width.abs_diff(900) + image.height.abs_diff(500)
                    }
                })
            })
            .take(limit)
            .map(|image| image.url.clone())
            .collect()
    }

    /// Splits the Flatpak bundle "app/org.kde.krita/x86_64/stable" into ID and branch.
    pub fn flatpak_ref(&self) -> Option<(String, String)> {
        let parts: Vec<&str> = self.flatpak_bundle.as_deref()?.split('/').collect();
        let (id, branch) = if parts.first() == Some(&"app") { (parts.get(1), parts.get(3)) } else { (parts.first(), parts.get(2)) };
        Some((id?.to_string(), branch.copied().unwrap_or("").to_string())).filter(|(id, _)| !id.is_empty())
    }
}

/// How well an `xml:lang` value fits the user's language: "it_IT" for the locale "it_IT.UTF-8" beats "it", which
/// beats no language at all; other languages are skipped.
#[derive(Debug, Clone)]
pub struct Language {
    full: String,
    short: String,
}

impl Language {
    pub fn new(locale: &str) -> Self {
        let full = locale.split(['.', '@']).next().unwrap_or("").to_string();
        let short = full.split('_').next().unwrap_or("").to_string();
        Self { full, short }
    }

    pub fn from_environment() -> Self {
        let locale = ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(|v| std::env::var(v).ok().filter(|s| !s.is_empty())).unwrap_or_default();
        Self::new(&locale)
    }

    /// "it_IT", the form desktop files use for translated names.
    pub fn code(&self) -> &str {
        &self.full
    }

    /// 0 = not this language; otherwise higher is better.
    pub(crate) fn score(&self, lang: Option<&str>) -> u8 {
        match lang {
            None | Some("") => 1,
            Some(l) if !self.full.is_empty() && l == self.full => 3,
            Some(l) if !self.short.is_empty() && l == self.short => 2,
            _ => 0,
        }
    }
}

fn attribute(element: &BytesStart, name: &[u8]) -> Option<String> {
    element.attributes().flatten().find(|a| a.key.as_ref() == name).and_then(|a| a.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok()).map(|v| v.into_owned())
}

/// A localised value: the best-scoring candidate wins, the first one on a tie.
#[derive(Default)]
struct Localised {
    value: String,
    score: u8,
}

impl Localised {
    fn offer(&mut self, score: u8, value: String) {
        if score > self.score {
            self.score = score;
            self.value = value;
        }
    }
}

/// Reads a catalogue file, gzipped or not. `icon_root` is where its cached icons are.
pub fn read_catalogue(path: &Path, icon_root: Option<PathBuf>, language: &Language) -> Result<Vec<Component>, String> {
    let file = fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let reader: Box<dyn Read> = if path.extension().is_some_and(|e| e == "gz") { Box::new(GzDecoder::new(file)) } else { Box::new(file) };
    let name = path.to_string_lossy();
    let found = if name.ends_with(".yml") || name.ends_with(".yml.gz") {
        crate::dep11::parse_dep11(BufReader::new(reader), language)
    } else {
        parse_catalogue(BufReader::new(reader), language).map_err(|e| e.to_string())
    };
    let found = found.map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(found.into_iter().map(|c| Component { icon_root: icon_root.clone(), ..c }).collect())
}

/// Writes the XML of an element's children back as text: the markup of descriptions.
fn inner_markup<R: BufRead>(reader: &mut Reader<R>, buf: &mut Vec<u8>, language: &Language) -> Result<String, quick_xml::Error> {
    let mut markup = Markup::default();
    loop {
        buf.clear();
        let event = reader.read_event_into(buf)?;
        if !matches!(event, Event::Text(_) | Event::GeneralRef(_)) {
            markup.end_run();
        }
        match event {
            Event::Start(e) => markup.open(&e, language),
            Event::Empty(e) => markup.push(&format!("<{}/>", String::from_utf8_lossy(e.name().as_ref()))),
            Event::End(_) if markup.depth == 0 => return Ok(markup.finish()),
            Event::End(e) => markup.close(&String::from_utf8_lossy(e.name().as_ref())),
            // Kept escaped, as the result is markup. Text and entities (`&amp;`) come as separate events, so they are
            // gathered and their whitespace squeezed when the run ends.
            Event::Text(t) => markup.gather(&String::from_utf8_lossy(t.as_ref())),
            Event::GeneralRef(r) => markup.gather(&format!("&{};", String::from_utf8_lossy(r.as_ref()))),
            Event::CData(t) => markup.push(&quick_xml::escape::escape(String::from_utf8_lossy(t.as_ref()).as_ref())),
            Event::Eof => return Ok(markup.finish()),
            _ => {}
        }
    }
}

/// The markup [`inner_markup`] writes, while it reads.
#[derive(Default)]
struct Markup {
    text: String,
    /// How many elements are open
    depth: usize,
    /// The depth of the paragraph in another language being skipped, if any
    skip_depth: Option<usize>,
    /// Text not yet added to the markup
    run: String,
}

impl Markup {
    fn shown(&self) -> bool {
        self.skip_depth.is_none()
    }

    fn push(&mut self, markup: &str) {
        if self.shown() {
            self.text.push_str(markup);
        }
    }

    fn gather(&mut self, text: &str) {
        if self.shown() {
            self.run.push_str(text);
        }
    }

    /// Adds the gathered text with its whitespace squeezed, keeping one space before what follows.
    fn end_run(&mut self) {
        if self.run.is_empty() {
            return;
        }
        let words = self.run.split_whitespace().collect::<Vec<_>>().join(" ");
        if !words.is_empty() {
            // "<em>b</em> c": the space after a closed element separates words
            if self.run.starts_with(char::is_whitespace) && self.after_closed_element() {
                self.text.push(' ');
            }
            self.text.push_str(&words);
            if self.run.ends_with(char::is_whitespace) {
                self.text.push(' ');
            }
        }
        self.run.clear();
    }

    /// The markup so far ends with an end tag or an empty element, not an opening tag.
    fn after_closed_element(&self) -> bool {
        self.text.rfind('<').is_some_and(|i| self.text[i..].starts_with("</") || self.text.ends_with("/>"))
    }

    fn open(&mut self, element: &BytesStart, language: &Language) {
        self.depth += 1;
        if self.shown() && language.score(attribute(element, b"xml:lang").as_deref()) == 0 {
            self.skip_depth = Some(self.depth);
        }
        self.push(&format!("<{}>", String::from_utf8_lossy(element.name().as_ref())));
    }

    fn close(&mut self, name: &str) {
        self.push(&format!("</{name}>"));
        if self.skip_depth == Some(self.depth) {
            self.skip_depth = None;
        }
        self.depth -= 1;
    }

    fn finish(&self) -> String {
        self.text.trim().to_string()
    }
}

fn text_of<R: BufRead>(reader: &mut Reader<R>, buf: &mut Vec<u8>) -> Result<String, quick_xml::Error> {
    let mut text = String::new();
    let mut depth = 0usize;
    loop {
        buf.clear();
        match reader.read_event_into(buf)? {
            Event::Start(_) => depth += 1,
            Event::End(_) if depth == 0 => return Ok(text.trim().to_string()),
            Event::End(_) => depth -= 1,
            Event::Text(t) => text.push_str(&t.decode().unwrap_or_default()),
            Event::GeneralRef(r) => text.push_str(&howlstore_core::news::entity(&r).unwrap_or_default()),
            Event::CData(t) => text.push_str(&String::from_utf8_lossy(t.as_ref())),
            Event::Eof => return Ok(text.trim().to_string()),
            _ => {}
        }
    }
}

/// Skips the rest of the element whose start was just read.
fn skip<R: BufRead>(reader: &mut Reader<R>, buf: &mut Vec<u8>) -> Result<(), quick_xml::Error> {
    let mut depth = 0usize;
    loop {
        buf.clear();
        match reader.read_event_into(buf)? {
            Event::Start(_) => depth += 1,
            Event::End(_) if depth == 0 => return Ok(()),
            Event::End(_) => depth -= 1,
            Event::Eof => return Ok(()),
            _ => {}
        }
    }
}

pub fn parse_catalogue<R: BufRead>(input: R, language: &Language) -> Result<Vec<Component>, quick_xml::Error> {
    let mut reader = Reader::from_reader(input);
    let mut buf = Vec::new();
    let mut origin = String::new();
    let mut components = Vec::new();
    loop {
        buf.clear();
        let event = reader.read_event_into(&mut buf)?;
        match event {
            Event::Start(e) if e.name().as_ref() == b"components" => origin = attribute(&e, b"origin").unwrap_or_default(),
            Event::Start(e) if e.name().as_ref() == b"component" => {
                let kind = attribute(&e, b"type").unwrap_or_default();
                let mut scratch = Vec::new();
                let component = parse_component(&mut reader, &mut scratch, language)?;
                if kind == "desktop-application" || kind == "desktop" {
                    components.push(Component { origin: origin.clone(), ..component });
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(components)
}

fn parse_component<R: BufRead>(reader: &mut Reader<R>, buf: &mut Vec<u8>, language: &Language) -> Result<Component, quick_xml::Error> {
    let mut draft = Draft::default();
    loop {
        buf.clear();
        match reader.read_event_into(buf)?.into_owned() {
            Event::Start(e) => draft.read(reader, buf, &e, language)?,
            Event::End(_) | Event::Eof => return Ok(draft.finish()),
            _ => {}
        }
    }
}

/// The elements whose whole content is one text.
const TEXT_ELEMENTS: [&[u8]; 8] = [b"id", b"name", b"summary", b"pkgname", b"bundle", b"url", b"launchable", b"icon"];

/// A component while it is read: the localised fields keep the value in the best-fitting language.
#[derive(Default)]
struct Draft {
    c: Component,
    name: Localised,
    summary: Localised,
    description: Localised,
    keywords: Vec<(u8, String)>,
}

impl Draft {
    /// Reads the element whose start `e` was just read.
    fn read<R: BufRead>(&mut self, reader: &mut Reader<R>, buf: &mut Vec<u8>, e: &BytesStart, language: &Language) -> Result<(), quick_xml::Error> {
        let score = language.score(attribute(e, b"xml:lang").as_deref());
        match e.name().as_ref() {
            b"description" => self.description.offer(score, inner_markup(reader, buf, language)?),
            b"categories" => self.c.categories = list(reader, buf, b"category", language)?.into_iter().map(|(_, v)| v).collect(),
            b"keywords" => self.keywords.extend(list(reader, buf, b"keyword", language)?),
            b"releases" => self.c.releases = releases(reader, buf, language)?,
            b"screenshots" => self.c.screenshots = screenshots(reader, buf)?,
            tag if TEXT_ELEMENTS.contains(&tag) => {
                let value = text_of(reader, buf)?;
                self.set_text(tag, e, score, value);
            }
            _ => skip(reader, buf)?,
        }
        Ok(())
    }

    /// Stores the text of one of the [`TEXT_ELEMENTS`].
    fn set_text(&mut self, tag: &[u8], e: &BytesStart, score: u8, value: String) {
        let kind = attribute(e, b"type");
        let c = &mut self.c;
        match tag {
            b"id" => c.id = value,
            b"name" => self.name.offer(score, value),
            b"summary" => self.summary.offer(score, value),
            b"pkgname" => c.pkgnames.push(value),
            b"url" => c.urls.push((kind.unwrap_or_default(), value)),
            b"bundle" if kind.as_deref() == Some("flatpak") => c.flatpak_bundle = Some(value),
            // The first launcher only
            b"launchable" if kind.as_deref() == Some("desktop-id") && c.desktop_id.is_none() => c.desktop_id = Some(value),
            b"icon" => {
                let width = attribute(e, b"width").and_then(|w| w.parse().ok()).unwrap_or(0);
                c.icons.push(Icon { kind: kind.unwrap_or_default(), width, value });
            }
            _ => {}
        }
    }

    fn finish(self) -> Component {
        // Keywords in the user's language when there are any, otherwise the untranslated ones
        let best = self.keywords.iter().map(|(score, _)| *score).max().unwrap_or(0);
        let keywords = self.keywords.into_iter().filter(|(score, _)| *score == best && best > 0).map(|(_, k)| k).collect();
        let mut c = Component { name: self.name.value, summary: self.summary.value, description: self.description.value, keywords, ..self.c };
        c.releases.sort_by_key(|r| std::cmp::Reverse(r.timestamp));
        c
    }
}

/// The children named `item` of a list element, with their language score.
fn list<R: BufRead>(reader: &mut Reader<R>, buf: &mut Vec<u8>, item: &[u8], language: &Language) -> Result<Vec<(u8, String)>, quick_xml::Error> {
    let mut values = Vec::new();
    loop {
        buf.clear();
        match reader.read_event_into(buf)?.into_owned() {
            Event::Start(e) if e.name().as_ref() == item => {
                let score = language.score(attribute(&e, b"xml:lang").as_deref());
                let value = text_of(reader, buf)?;
                if score > 0 {
                    values.push((score, value));
                }
            }
            Event::Start(_) => skip(reader, buf)?,
            Event::End(_) | Event::Eof => return Ok(values),
            _ => {}
        }
    }
}

fn releases<R: BufRead>(reader: &mut Reader<R>, buf: &mut Vec<u8>, language: &Language) -> Result<Vec<Release>, quick_xml::Error> {
    let mut found = Vec::new();
    loop {
        buf.clear();
        match reader.read_event_into(buf)?.into_owned() {
            Event::Start(e) if e.name().as_ref() == b"release" => {
                let description = release_notes(reader, buf, language)?;
                found.push(Release { description, ..release_attributes(&e) });
            }
            Event::Empty(e) if e.name().as_ref() == b"release" => found.push(release_attributes(&e)),
            Event::Start(_) => skip(reader, buf)?,
            Event::End(_) | Event::Eof => return Ok(found),
            _ => {}
        }
    }
}

/// A release's version and time, from its "timestamp" or else its "date".
fn release_attributes(e: &BytesStart) -> Release {
    Release {
        version: attribute(e, b"version").unwrap_or_default(),
        timestamp: attribute(e, b"timestamp").and_then(|t| t.parse().ok()).or_else(|| attribute(e, b"date").and_then(|d| date_seconds(&d))).unwrap_or(0),
        description: String::new(),
    }
}

/// The description of the release whose start was just read, in the best-fitting language.
fn release_notes<R: BufRead>(reader: &mut Reader<R>, buf: &mut Vec<u8>, language: &Language) -> Result<String, quick_xml::Error> {
    let mut notes = Localised::default();
    loop {
        buf.clear();
        match reader.read_event_into(buf)?.into_owned() {
            Event::Start(d) if d.name().as_ref() == b"description" => {
                let score = language.score(attribute(&d, b"xml:lang").as_deref());
                notes.offer(score, inner_markup(reader, buf, language)?);
            }
            Event::Start(_) => skip(reader, buf)?,
            Event::End(_) | Event::Eof => return Ok(notes.value),
            _ => {}
        }
    }
}

/// "2024-05-17" (or a longer ISO date) to seconds since 1970, midnight UTC.
pub(crate) fn date_seconds(date: &str) -> Option<i64> {
    let mut parts = date.get(..10)?.split('-').map(|p| p.parse::<i64>().ok());
    let (year, month, day) = (parts.next()??, parts.next()??, parts.next()??);
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    Some((era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468) * 86_400)
}

fn screenshots<R: BufRead>(reader: &mut Reader<R>, buf: &mut Vec<u8>) -> Result<Vec<Vec<Image>>, quick_xml::Error> {
    let mut shots: Vec<(bool, Vec<Image>)> = Vec::new();
    loop {
        buf.clear();
        match reader.read_event_into(buf)?.into_owned() {
            Event::Start(e) if e.name().as_ref() == b"screenshot" => {
                let default = attribute(&e, b"type").as_deref() == Some("default");
                shots.push((default, images(reader, buf)?));
            }
            Event::Start(_) => skip(reader, buf)?,
            Event::End(_) | Event::Eof => {
                shots.sort_by_key(|(default, _)| !default); // Stable: the default first, the rest in their order
                return Ok(shots.into_iter().map(|(_, images)| images).collect());
            }
            _ => {}
        }
    }
}

/// The images of the screenshot whose start was just read.
fn images<R: BufRead>(reader: &mut Reader<R>, buf: &mut Vec<u8>) -> Result<Vec<Image>, quick_xml::Error> {
    let mut images = Vec::new();
    loop {
        buf.clear();
        match reader.read_event_into(buf)?.into_owned() {
            Event::Start(i) if i.name().as_ref() == b"image" => {
                let size = |name: &[u8]| attribute(&i, name).and_then(|w| w.parse().ok()).unwrap_or(0);
                let kind = attribute(&i, b"type").unwrap_or_else(|| "source".into());
                images.push(Image { kind, width: size(b"width"), height: size(b"height"), url: text_of(reader, buf)? });
            }
            Event::Start(_) => skip(reader, buf)?,
            Event::End(_) | Event::Eof => return Ok(images),
            _ => {}
        }
    }
}

/// A catalogue file and where its cached icons are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogueFile {
    pub path: PathBuf,
    /// For OS-style folders the icons are below `icons/<origin>/`, so the origin is added once it is known.
    pub icons: IconLayout,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IconLayout {
    /// `<root>/icons/<origin>/<size>/<file>`: the system catalogue and HowlStore's metadata folders.
    ByOrigin(PathBuf),
    /// `<folder>/icons/<size>/<file>`: a Flatpak remote's catalogue.
    Direct(PathBuf),
}

/// The catalogue files libappstream would load for the OS catalogue and the Flatpak remotes, plus `extra` folders laid
/// out like the OS catalogue (`xml/*.xml`, `icons/<origin>/<size>/`).
pub fn catalogue_files(home: &Path, extra: &[PathBuf]) -> Vec<CatalogueFile> {
    let mut found = Vec::new();
    let os_roots = [
        PathBuf::from("/usr/share/swcatalog"),
        PathBuf::from("/var/cache/swcatalog"),
        PathBuf::from("/var/lib/swcatalog"),
        PathBuf::from("/usr/share/app-info"),
        PathBuf::from("/var/cache/app-info"),
        PathBuf::from("/var/lib/app-info"),
    ];
    for root in os_roots.iter().chain(extra) {
        for folder in ["xml", "xmls", "yaml"] {
            let Ok(entries) = fs::read_dir(root.join(folder)) else { continue };
            let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| is_catalogue(p)).collect();
            paths.sort();
            found.extend(paths.into_iter().map(|path| CatalogueFile { path, icons: IconLayout::ByOrigin(root.join("icons")) }));
        }
    }
    let arch = std::env::consts::ARCH;
    for remote in flatpak_lists(home) {
        let active = remote.join(arch).join("active");
        // The uncompressed file when both exist: no need to unpack it
        if let Some(path) = ["appstream.xml", "appstream.xml.gz"].iter().map(|n| active.join(n)).find(|p| p.exists()) {
            found.push(CatalogueFile { path, icons: IconLayout::Direct(active.join("icons")) });
        }
    }
    found
}

/// The folders of the Flatpak remotes' app lists: the system installation's, then the user's.
fn flatpak_lists(home: &Path) -> Vec<PathBuf> {
    let mut lists = Vec::new();
    for installation in [PathBuf::from("/var/lib/flatpak"), home.join(".local/share/flatpak")] {
        let Ok(remotes) = fs::read_dir(installation.join("appstream")) else { continue };
        let mut remotes: Vec<PathBuf> = remotes.flatten().map(|e| e.path()).collect();
        remotes.sort();
        lists.extend(remotes);
    }
    lists
}

/// When Flatpak last checked one of its app lists online, also when nothing was new. None when it never did.
pub fn flatpak_lists_checked(home: &Path) -> Option<std::time::SystemTime> {
    let stamp = |remote: &PathBuf| fs::metadata(remote.join(std::env::consts::ARCH).join(".timestamp")).and_then(|m| m.modified()).ok();
    flatpak_lists(home).iter().filter_map(stamp).max()
}

fn is_catalogue(path: &Path) -> bool {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    [".xml", ".xml.gz", ".yml", ".yml.gz"].iter().any(|end| name.ends_with(end))
}

/// Every desktop app of every catalogue file. Files that cannot be read are reported, the rest still load.
pub fn load_all(files: &[CatalogueFile], language: &Language) -> (Vec<Component>, Vec<String>) {
    let mut components = Vec::new();
    let mut problems = Vec::new();
    for file in files {
        let direct = match &file.icons {
            IconLayout::Direct(root) => Some(root.clone()),
            IconLayout::ByOrigin(_) => None,
        };
        match read_catalogue(&file.path, direct, language) {
            Ok(mut found) => {
                set_icon_roots(&mut found, &file.icons);
                components.extend(found);
            }
            Err(e) => problems.push(e),
        }
    }
    (components, problems)
}

/// In OS-style folders the icons are below `icons/<origin>/`, so each component's folder follows its origin.
fn set_icon_roots(found: &mut [Component], icons: &IconLayout) {
    let IconLayout::ByOrigin(root) = icons else { return };
    for component in found {
        component.icon_root = Some(root.join(&component.origin));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CATALOGUE: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<components version="1.0" origin="flathub">
  <component type="desktop-application">
    <id>org.kde.krita</id>
    <name>Krita</name>
    <name xml:lang="it">Krita IT</name>
    <name xml:lang="fr">Krita FR</name>
    <summary>Digital Painting</summary>
    <description><p>Paint &amp; draw.</p><ul><li>Brushes</li></ul></description>
    <description xml:lang="pl"><p>Maluj.</p></description>
    <pkgname>krita</pkgname>
    <bundle type="flatpak">app/org.kde.krita/x86_64/stable</bundle>
    <url type="homepage">https://krita.org</url>
    <url type="bugtracker">https://bugs.kde.org</url>
    <launchable type="desktop-id">org.kde.krita.desktop</launchable>
    <icon type="stock">krita</icon>
    <icon type="cached" width="64" height="64">org.kde.krita.png</icon>
    <categories><category>Graphics</category></categories>
    <keywords><keyword>paint</keyword><keyword xml:lang="it">dipingere</keyword></keywords>
    <releases>
      <release version="5.1" timestamp="1600000000"/>
      <release version="5.2" date="2024-05-17"><description><p>Faster.</p></description></release>
    </releases>
    <screenshots>
      <screenshot><image type="source">https://x/other.png</image></screenshot>
      <screenshot type="default">
        <image type="thumbnail" width="224" height="126">https://x/small.png</image>
        <image type="thumbnail" width="1248" height="702">https://x/big.png</image>
        <image type="source" width="1920" height="1080">https://x/source.png</image>
      </screenshot>
    </screenshots>
  </component>
  <component type="runtime"><id>org.kde.Platform</id><name>Runtime</name></component>
  <component type="desktop"><id>legacy.desktop</id><name>Legacy</name></component>
</components>"#;

    #[test]
    fn components_with_their_language() {
        let it = parse_catalogue(CATALOGUE.as_bytes(), &Language::new("it_IT.UTF-8")).unwrap();
        assert_eq!(it.len(), 2); // The runtime is not an app
        let krita = &it[0];
        assert_eq!((krita.id.as_str(), krita.origin.as_str(), krita.name.as_str()), ("org.kde.krita", "flathub", "Krita IT"));
        assert_eq!(krita.description, "<p>Paint &amp; draw.</p><ul><li>Brushes</li></ul>");
        assert_eq!(krita.keywords, ["dipingere"]);
        let en = parse_catalogue(CATALOGUE.as_bytes(), &Language::new("en_US.UTF-8")).unwrap();
        assert_eq!((en[0].name.as_str(), en[0].keywords.as_slice()), ("Krita", ["paint".to_string()].as_slice()));
        assert_eq!(en[1].name, "Legacy");
    }

    #[test]
    fn description_markup_keeps_the_users_language() {
        let xml = "<description>\n  <p>One  &amp;\n two </p><p xml:lang=\"de\">Eins <em>x</em></p><p>A <em>b</em> c<![CDATA[<d>]]></p><br/>\n</description><after/>";
        let mut reader = Reader::from_reader(xml.as_bytes());
        let mut buf = Vec::new();
        reader.read_event_into(&mut buf).unwrap(); // <description>
        let markup = inner_markup(&mut reader, &mut buf, &Language::new("it_IT")).unwrap();
        assert_eq!(markup, "<p>One &amp; two </p><p>A <em>b</em> c&lt;d&gt;</p><br/>");
    }

    #[test]
    fn bundle_links_releases_and_screenshots() {
        let krita = parse_catalogue(CATALOGUE.as_bytes(), &Language::new("C")).unwrap().remove(0);
        assert_eq!(krita.flatpak_ref(), Some(("org.kde.krita".into(), "stable".into())));
        assert_eq!(krita.desktop_id.as_deref(), Some("org.kde.krita.desktop"));
        assert_eq!(krita.urls[1], ("bugtracker".into(), "https://bugs.kde.org".into()));
        assert_eq!(krita.categories, ["Graphics"]);
        assert_eq!(krita.releases[0].version, "5.2"); // Newest first, by date
        assert_eq!(krita.releases[0].timestamp, 1_715_904_000);
        assert_eq!(krita.releases[0].description, "<p>Faster.</p>");
        assert_eq!(krita.screenshot_urls(4), ["https://x/big.png", "https://x/other.png"]); // Default first, closest to 900 × 500
        let runtime = Component { flatpak_bundle: Some("runtime/org.kde.Platform/x86_64/6.8".into()), ..Default::default() };
        assert_eq!(runtime.flatpak_ref(), Some(("runtime".into(), "x86_64".into())));
        // Same split as libappstream's callers
    }

    #[test]
    fn cached_icons_and_catalogue_folders() {
        let root = tempfile::tempdir().unwrap();
        let xml = root.path().join("xml");
        fs::create_dir_all(&xml).unwrap();
        fs::write(xml.join("howlstore.xml"), CATALOGUE.replace("origin=\"flathub\"", "origin=\"howlstore\"")).unwrap();
        fs::create_dir_all(root.path().join("icons/howlstore/64x64")).unwrap();
        fs::write(root.path().join("icons/howlstore/64x64/org.kde.krita.png"), b"png").unwrap();
        let files: Vec<CatalogueFile> =
            catalogue_files(Path::new("/nonexistent"), &[root.path().to_path_buf()]).into_iter().filter(|f| f.path.starts_with(root.path())).collect();
        assert_eq!(files.len(), 1);
        let (components, problems) = load_all(&files, &Language::new("C"));
        assert!(problems.is_empty());
        assert_eq!(components[0].cached_icon(), Some(root.path().join("icons/howlstore/64x64/org.kde.krita.png")));
        assert_eq!(components[1].cached_icon(), None);
    }

    #[test]
    fn gzipped_catalogue() {
        use flate2::{write::GzEncoder, Compression};
        use std::io::Write;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("extra.xml.gz");
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        gz.write_all(CATALOGUE.as_bytes()).unwrap();
        fs::write(&path, gz.finish().unwrap()).unwrap();
        assert_eq!(read_catalogue(&path, None, &Language::new("C")).unwrap().len(), 2);
        assert!(read_catalogue(&dir.path().join("missing.xml"), None, &Language::new("C")).is_err());
    }
}
