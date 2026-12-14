//! Debian and Ubuntu's AppStream catalogues (DEP-11): YAML documents with the fields of the XML catalogues. The first
//! document names the origin and the address that screenshot and icon paths are relative to.
//!
//! The file is read one document at a time: Debian's main catalogue is about 60 MB unpacked.

use crate::appstream::{date_seconds, Component, Icon, Image, Language, Release};
use std::io::BufRead;
use yaml_rust2::{Yaml, YamlLoader};

pub fn parse_dep11(input: impl BufRead, language: &Language) -> Result<Vec<Component>, String> {
    let mut catalogue = Catalogue::default();
    let mut document = String::new();
    for line in input.lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line == "---" {
            catalogue.add(&document, language)?;
            document.clear();
        } else {
            document.push_str(&line);
            document.push('\n');
        }
    }
    catalogue.add(&document, language)?;
    Ok(catalogue.components)
}

/// What the documents read so far gave.
#[derive(Default)]
struct Catalogue {
    /// The first document, which names the origin and the media address, was read
    header_read: bool,
    origin: String,
    media: String,
    components: Vec<Component>,
}

impl Catalogue {
    /// Reads one document. Only apps are parsed: most documents are fonts, codecs and drivers.
    fn add(&mut self, document: &str, language: &Language) -> Result<(), String> {
        if document.trim().is_empty() {
            return Ok(());
        }
        let app = document.lines().any(|l| l == "Type: desktop-application" || l == "Type: desktop");
        if self.header_read && !app {
            return Ok(());
        }
        let docs = YamlLoader::load_from_str(document).map_err(|e| e.to_string())?;
        let doc = docs.first().unwrap_or(&Yaml::Null);
        if self.header_read {
            self.components.push(component(doc, &self.origin, &self.media, language));
        } else {
            self.origin = text(&doc["Origin"]);
            self.media = text(&doc["MediaBaseUrl"]);
            self.header_read = true;
        }
        Ok(())
    }
}

/// Numbers and words alike: an unquoted version such as 5.2 reads as a number.
fn text(value: &Yaml) -> String {
    match value {
        Yaml::String(s) | Yaml::Real(s) => s.clone(),
        Yaml::Integer(i) => i.to_string(),
        Yaml::Boolean(b) => b.to_string(),
        _ => String::new(),
    }
}

fn texts(value: &Yaml) -> Vec<String> {
    value.as_vec().map(|items| items.iter().map(text).filter(|t| !t.is_empty()).collect()).unwrap_or_default()
}

/// The language keys read "C" (untranslated), "it" or "pt-BR".
fn score(language: &Language, key: &Yaml) -> u8 {
    let key = text(key).replace('-', "_");
    language.score(Some(key.as_str()).filter(|k| *k != "C"))
}

/// The value for the best-fitting language; the first one on a tie.
fn localised<'a>(value: &'a Yaml, language: &Language) -> Option<&'a Yaml> {
    let mut best: Option<(u8, &Yaml)> = None;
    for (key, item) in value.as_hash()? {
        let score = score(language, key);
        if score > best.map_or(0, |(s, _)| s) {
            best = Some((score, item));
        }
    }
    best.map(|(_, item)| item)
}

fn localised_text(value: &Yaml, language: &Language) -> String {
    localised(value, language).map(|v| text(v).trim().to_string()).unwrap_or_default()
}

/// "https://…" addresses stay; others are relative to the catalogue's media address.
fn address(media: &str, url: &str) -> String {
    if url.contains("://") || media.is_empty() {
        url.to_string()
    } else {
        format!("{}/{}", media.trim_end_matches('/'), url.trim_start_matches('/'))
    }
}

fn image(value: &Yaml, kind: &str, media: &str) -> Image {
    let size = |key: &str| value[key].as_i64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
    Image { kind: kind.into(), width: size("width"), height: size("height"), url: address(media, &text(&value["url"])) }
}

fn component(doc: &Yaml, origin: &str, media: &str, language: &Language) -> Component {
    let mut c = Component {
        id: text(&doc["ID"]),
        origin: origin.to_string(),
        name: localised_text(&doc["Name"], language),
        summary: localised_text(&doc["Summary"], language),
        description: localised_text(&doc["Description"], language),
        pkgnames: [text(&doc["Package"])].into_iter().filter(|p| !p.is_empty()).collect(),
        categories: texts(&doc["Categories"]),
        keywords: localised(&doc["Keywords"], language).map(texts).unwrap_or_default(),
        desktop_id: texts(&doc["Launchable"]["desktop-id"]).into_iter().next(),
        releases: releases(&doc["Releases"], language),
        icons: icons(&doc["Icon"], media),
        screenshots: screenshots(&doc["Screenshots"], media),
        ..Component::default()
    };
    if let Some(bundles) = doc["Bundles"].as_vec() {
        c.flatpak_bundle = bundles.iter().find(|b| text(&b["type"]) == "flatpak").map(|b| text(&b["id"]));
    }
    if let Some(urls) = doc["Url"].as_hash() {
        c.urls = urls.iter().map(|(kind, url)| (text(kind), text(url))).collect();
    }
    c
}

/// Newest first.
fn releases(list: &Yaml, language: &Language) -> Vec<Release> {
    let mut releases: Vec<Release> = list
        .as_vec()
        .into_iter()
        .flatten()
        .map(|release| Release {
            version: text(&release["version"]),
            timestamp: release["unix-timestamp"].as_i64().or_else(|| date_seconds(&text(&release["date"]))).unwrap_or(0),
            description: localised_text(&release["description"], language),
        })
        .collect();
    releases.sort_by_key(|r| std::cmp::Reverse(r.timestamp));
    releases
}

/// The cached icon files, the remote icons and the theme icon, in that order.
fn icons(icon: &Yaml, media: &str) -> Vec<Icon> {
    let listed = |kind: &str| icon[kind].as_vec().into_iter().flatten();
    let width = |item: &Yaml| image(item, "", "").width;
    let cached = listed("cached").map(|item| Icon { kind: "cached".into(), width: width(item), value: text(&item["name"]) });
    let remote = listed("remote").map(|item| Icon { kind: "remote".into(), width: width(item), value: address(media, &text(&item["url"])) });
    let stock = Some(text(&icon["stock"])).filter(|name| !name.is_empty()).map(|value| Icon { kind: "stock".into(), width: 0, value });
    cached.chain(remote).chain(stock).collect()
}

/// One list of images per screenshot, the default screenshot first.
fn screenshots(list: &Yaml, media: &str) -> Vec<Vec<Image>> {
    let mut shots: Vec<(bool, Vec<Image>)> = list.as_vec().into_iter().flatten().map(|shot| (shot["default"].as_bool() == Some(true), shot_images(shot, media))).collect();
    shots.sort_by_key(|(default, _)| !default); // Stable: the default first, the rest in their order
    shots.into_iter().map(|(_, images)| images).collect()
}

/// The thumbnails of a screenshot, then its source image.
fn shot_images(shot: &Yaml, media: &str) -> Vec<Image> {
    let mut images: Vec<Image> = shot["thumbnails"].as_vec().into_iter().flatten().map(|t| image(t, "thumbnail", media)).collect();
    if !shot["source-image"].is_badvalue() {
        images.push(image(&shot["source-image"], "source", media));
    }
    images
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "---
File: DEP-11
Version: '1.0'
Origin: debian-trixie-main
MediaBaseUrl: https://appstream.debian.org/media/trixie
---
Type: font
ID: org.example.font
Package: fonts-example
---
Type: desktop-application
ID: org.kde.krita
Package: krita
Name:
  C: Krita
  it: Krita IT
Summary:
  C: Digital Painting
Description:
  C: >-
    <p>Krita is a painting studio.</p>
Categories:
- Graphics
Keywords:
  C:
  - paint
  it:
  - dipingere
Url:
  homepage: https://krita.org/
Icon:
  cached:
  - name: krita_krita.png
    width: 64
    height: 64
  remote:
  - url: org/kde/krita/icons/128x128/krita_krita.png
    width: 128
    height: 128
  stock: krita
Launchable:
  desktop-id:
  - org.kde.krita.desktop
Releases:
- version: 5.2
  unix-timestamp: 1700000000
- version: 5.3.0
  unix-timestamp: 1750000000
  description:
    C: <p>Faster brushes</p>
Screenshots:
- thumbnails:
  - url: org/kde/krita/second_624x338.png
    width: 624
    height: 338
- default: true
  thumbnails:
  - url: org/kde/krita/first_624x338.png
    width: 624
    height: 338
  source-image:
    url: org/kde/krita/first_orig.png
    width: 1920
    height: 1043
";

    #[test]
    fn debian_apps_in_the_users_language() {
        let apps = parse_dep11(SAMPLE.as_bytes(), &Language::new("it_IT.UTF-8")).unwrap();
        assert_eq!(apps.len(), 1, "the font is not an app");
        let krita = &apps[0];
        assert_eq!((krita.id.as_str(), krita.origin.as_str(), krita.name.as_str()), ("org.kde.krita", "debian-trixie-main", "Krita IT"));
        assert_eq!(krita.summary, "Digital Painting");
        assert_eq!(krita.description, "<p>Krita is a painting studio.</p>");
        assert_eq!((krita.pkgnames.clone(), krita.keywords.clone()), (vec!["krita".to_string()], vec!["dipingere".to_string()]));
        assert_eq!(krita.desktop_id.as_deref(), Some("org.kde.krita.desktop"));
        assert_eq!(krita.urls, [("homepage".to_string(), "https://krita.org/".to_string())]);
        let versions: Vec<_> = krita.releases.iter().map(|r| (r.version.as_str(), r.description.as_str())).collect();
        assert_eq!(versions, [("5.3.0", "<p>Faster brushes</p>"), ("5.2", "")], "newest first; 5.2 is a number in YAML");
        let icons: Vec<_> = krita.icons.iter().map(|i| (i.kind.as_str(), i.width, i.value.as_str())).collect();
        assert_eq!(icons[0], ("cached", 64, "krita_krita.png"));
        assert_eq!((icons[1].0, icons[1].1, icons[2]), ("remote", 128, ("stock", 0, "krita")));
        assert_eq!(krita.fallback_icon(),Some("https://appstream.debian.org/media/trixie/org/kde/krita/icons/128x128/krita_krita.png"));
        assert_eq!(
            krita.screenshot_urls(2),
            ["https://appstream.debian.org/media/trixie/org/kde/krita/first_624x338.png", "https://appstream.debian.org/media/trixie/org/kde/krita/second_624x338.png"],
            "the default screenshot first"
        );
    }
}
