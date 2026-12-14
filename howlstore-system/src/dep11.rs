//! Debian and Ubuntu's AppStream catalogues (DEP-11): YAML documents with the fields of the XML catalogues. The first
//! document names the origin and the address that screenshot and icon paths are relative to.
//!
//! The file is read one document at a time: Debian's main catalogue is about 60 MB unpacked.

use crate::appstream::{date_seconds, Component, Icon, Image, Language, Release};
use std::io::BufRead;
use yaml_rust2::{Yaml, YamlLoader};

pub fn parse_dep11(input: impl BufRead, language: &Language) -> Result<Vec<Component>, String> {
    let (mut origin, mut media) = (String::new(), String::new());
    let mut components = Vec::new();
    let mut document = String::new();
    let mut header = true;
    let mut lines = input.lines();
    loop {
        let line = lines.next().transpose().map_err(|e| e.to_string())?;
        if let Some(line) = line.as_deref().filter(|l| *l != "---") {
            document.push_str(line);
            document.push('\n');
            continue;
        }
        if !document.trim().is_empty() {
            // Only apps are parsed: most documents are fonts, codecs and drivers
            let app = document.lines().any(|l| l == "Type: desktop-application" || l == "Type: desktop");
            if header || app {
                let docs = YamlLoader::load_from_str(&document).map_err(|e| e.to_string())?;
                let doc = docs.first().unwrap_or(&Yaml::Null);
                if header {
                    origin = text(&doc["Origin"]);
                    media = text(&doc["MediaBaseUrl"]);
                    header = false;
                } else {
                    components.push(component(doc, &origin, &media, language));
                }
            }
            document.clear();
        }
        if line.is_none() {
            return Ok(components);
        }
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
        ..Component::default()
    };
    if let Some(bundles) = doc["Bundles"].as_vec() {
        c.flatpak_bundle = bundles.iter().find(|b| text(&b["type"]) == "flatpak").map(|b| text(&b["id"]));
    }
    if let Some(urls) = doc["Url"].as_hash() {
        c.urls = urls.iter().map(|(kind, url)| (text(kind), text(url))).collect();
    }
    for release in doc["Releases"].as_vec().into_iter().flatten() {
        let timestamp = release["unix-timestamp"].as_i64().or_else(|| date_seconds(&text(&release["date"]))).unwrap_or(0);
        c.releases.push(Release { version: text(&release["version"]), timestamp, description: localised_text(&release["description"], language) });
    }
    c.releases.sort_by_key(|r| std::cmp::Reverse(r.timestamp));
    let icon = &doc["Icon"];
    for cached in icon["cached"].as_vec().into_iter().flatten() {
        c.icons.push(Icon { kind: "cached".into(), width: image(cached, "", "").width, value: text(&cached["name"]) });
    }
    for remote in icon["remote"].as_vec().into_iter().flatten() {
        c.icons.push(Icon { kind: "remote".into(), width: image(remote, "", "").width, value: address(media, &text(&remote["url"])) });
    }
    if !text(&icon["stock"]).is_empty() {
        c.icons.push(Icon { kind: "stock".into(), width: 0, value: text(&icon["stock"]) });
    }
    let mut shots: Vec<(bool, Vec<Image>)> = Vec::new();
    for shot in doc["Screenshots"].as_vec().into_iter().flatten() {
        let mut images: Vec<Image> = shot["thumbnails"].as_vec().into_iter().flatten().map(|t| image(t, "thumbnail", media)).collect();
        if !shot["source-image"].is_badvalue() {
            images.push(image(&shot["source-image"], "source", media));
        }
        shots.push((shot["default"].as_bool() == Some(true), images));
    }
    shots.sort_by_key(|(default, _)| !default); // Stable: the default first, the rest in their order
    c.screenshots = shots.into_iter().map(|(_, images)| images).collect();
    c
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
        assert_eq!(krita.fallback_icon(), Some("https://appstream.debian.org/media/trixie/org/kde/krita/icons/128x128/krita_krita.png"));
        assert_eq!(
            krita.screenshot_urls(2),
            ["https://appstream.debian.org/media/trixie/org/kde/krita/first_624x338.png", "https://appstream.debian.org/media/trixie/org/kde/krita/second_624x338.png"],
            "the default screenshot first"
        );
    }
}
