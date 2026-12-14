//! The whole catalogue: AppStream descriptions joined with what the pacman repositories, the Flatpak remotes and the
//! AUR actually provide, one entry per app across every source.

use crate::appstream::{self, Component, Language};
use crate::http::{self, Conditional};
use crate::update_check::Sources;
use howlstore_core::catalog::{
    gunzip, normalize_component_id, parse_aur_dump, parse_sync_packages, read_aur_cache, write_aur_cache, AurEntry, CatalogApp, Link, MetadataOrigin, Package,
    Release, RepoPackage, Source,
};
use howlstore_core::distro::{Distro, Family, Manager};
use howlstore_core::merge::{load_merge_overrides, merge_catalog, MergeOverrides, MergeStats};
use howlstore_core::updates::parse_pkcon;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// HowlStore's own metadata (the installed copy, then the source tree during development), plus folders listed in
/// HOWLSTORE_EXTRA_METADATA for testing with unpacked catalogues.
pub fn metadata_dirs() -> Vec<PathBuf> {
    let mut data_dirs = vec![crate::paths::data_home()];
    let system = std::env::var("XDG_DATA_DIRS").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    data_dirs.extend(system.split(':').map(PathBuf::from));
    let mut dirs: Vec<PathBuf> = data_dirs.into_iter().map(|d| d.join("howlstore/metadata")).filter(|d| d.is_dir()).collect();
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../metadata");
    if source.is_dir() {
        dirs.push(source);
    }
    if let Ok(extra) = std::env::var("HOWLSTORE_EXTRA_METADATA") {
        dirs.extend(extra.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));
    }
    dirs
}

/// Packages of every enabled repository: pacman's in repository order, apt's, or PackageKit's (installed and available).
pub fn load_repos(sources: &dyn Sources, distro: &Distro) -> Result<Vec<RepoPackage>, String> {
    match (distro.manager, distro.family) {
        (Manager::Pacman, _) => load_pacman_repos(sources),
        // PackageKit's apt backend takes about a minute to list every package; apt itself under a second
        (Manager::PackageKit, Family::Deb) => load_apt_repos(sources),
        (Manager::PackageKit, _) => load_packagekit_repos(sources),
        (Manager::None, _) => Ok(Vec::new()),
    }
}

/// `apt list` lines read "nano/stable,now 8.4-1 amd64 [installed]"; the first suite names the repository.
fn load_apt_repos(sources: &dyn Sources) -> Result<Vec<RepoPackage>, String> {
    let out = sources.run("apt", &["list"]);
    if !out.ok() {
        return Err(format!("Cannot list repository packages: {}", out.stderr.trim()));
    }
    let packages = out.stdout.lines().filter_map(|line| {
        let mut fields = line.split_whitespace();
        let (name, suites) = fields.next()?.split_once('/')?;
        let version = fields.next()?;
        let repo = suites.split(',').next().unwrap_or_default();
        Some(RepoPackage { name: name.into(), repo: repo.into(), version: version.into(), description: String::new(), url: String::new() })
    });
    Ok(packages.collect())
}

/// One entry per name. PackageKit lists an installed package and its newer version apart; the repository name wins
/// over "installed". The data field reads "auto:debian-stable-main" on Debian.
fn load_packagekit_repos(sources: &dyn Sources) -> Result<Vec<RepoPackage>, String> {
    let out = sources.run("pkcon", &["get-packages", "--plain"]);
    if !out.ok() {
        return Err(format!("Cannot list repository packages: {}", out.stderr.trim()));
    }
    let mut best: Vec<RepoPackage> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for p in parse_pkcon(&out.stdout) {
        let repo = p.data.trim_start_matches('+').rsplit(':').next().unwrap_or_default().to_string();
        let package = RepoPackage { name: p.name, repo, version: p.version, description: String::new(), url: String::new() };
        match index.get(&package.name) {
            Some(&at) if best[at].repo == "installed" && package.repo != "installed" => best[at] = package,
            Some(_) => {}
            None => {
                index.insert(package.name.clone(), best.len());
                best.push(package);
            }
        }
    }
    Ok(best)
}

fn load_pacman_repos(sources: &dyn Sources) -> Result<Vec<RepoPackage>, String> {
    let order = sources.run("pacman-conf", &["--repo-list"]);
    if !order.ok() {
        return Err(format!("Cannot read the pacman repository list: {}", order.stderr.trim()));
    }
    let repos: Vec<&str> = order.stdout.lines().filter(|l| !l.is_empty()).collect();
    let packages = sources.run("expac", &["-S", "%r\t%n\t%v\t%d\t%u"]);
    match packages.code {
        0 => Ok(parse_sync_packages(&packages.stdout, &repos)),
        -1 => Err("Repository apps need expac. Install it with: sudo pacman -S --needed expac".into()),
        _ => Err(format!("Cannot list repository packages: {}", packages.stderr.trim())),
    }
}

/// "id/branch" -> (remote, version) of every app the Flatpak remotes offer, from their cached lists.
pub fn load_flatpak_offers(sources: &dyn Sources) -> Result<HashMap<String, (String, String)>, String> {
    let out = sources.run("flatpak", &["remote-ls", "--cached", "--app", "--columns=application,branch,origin,version"]);
    if !out.ok() {
        return Err(format!("Cannot identify cached Flatpak sources: {}", out.stderr.trim()));
    }
    Ok(out
        .stdout
        .lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split('\t').collect();
            (f.len() >= 4).then(|| (format!("{}/{}", f[0], f[1]), (f[2].to_string(), f[3].to_string())))
        })
        .collect())
}

/// Downloads the Flatpak remotes' app lists, which [`load`] reads. `checked` tells when Flatpak last checked them online
/// (see [`appstream::flatpak_lists_checked`]): offline, flatpak prints nothing and exits with 0, but that time stays.
/// ponytail: one remote that answered counts as success; compare each remote if a dead one must be reported.
pub fn refresh_flatpak_lists(sources: &dyn Sources, checked: impl Fn() -> Option<SystemTime>) -> Result<(), String> {
    let before = checked();
    let out = sources.run("flatpak", &["update", "--appstream", "--noninteractive"]);
    if out.code == -1 && out.stderr.starts_with("Cannot start") {
        return Ok(()); // Flatpak is not installed
    }
    if !out.ok() {
        return Err(out.stderr.trim().to_string());
    }
    match (before, checked()) {
        (Some(before), Some(after)) if after <= before => Err("No Flatpak source answered".into()),
        _ => Ok(()),
    }
}

/// The enabled Flatpak remotes: (per-user, system-wide).
pub fn flatpak_remotes(sources: &dyn Sources) -> Result<(Vec<String>, Vec<String>), String> {
    let out = sources.run("flatpak", &["remotes", "--columns=name,options"]);
    if !out.ok() {
        return Err(format!("Cannot read Flatpak sources: {}", out.stderr.trim()));
    }
    let (mut user, mut system) = (Vec::new(), Vec::new());
    for line in out.stdout.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 2 || f[1].contains("disabled") {
            continue;
        }
        if f[1].contains("user") { &mut user } else { &mut system }.push(f[0].to_string());
    }
    Ok((user, system))
}

pub const AUR_DUMP_URL: &str = "https://aur.archlinux.org/packages-meta-v1.json.gz";

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn touch(path: &Path, time: SystemTime) {
    if let Ok(file) = fs::File::options().write(true).open(path) {
        let _ = file.set_modified(time);
    }
}

/// Every AUR package. The 50 MB dump downloads at most once a day and only when it changed; it is parsed once and the
/// compact cache is read on every other start. `download` gets the time of the saved dump. Returns the entries and a
/// notice for the user (empty when all went well).
pub fn load_aur(cache_dir: &Path, download: impl Fn(Option<SystemTime>) -> Conditional) -> (Vec<AurEntry>, String) {
    let _ = fs::create_dir_all(cache_dir);
    let (gz, bin) = (cache_dir.join("aur.json.gz"), cache_dir.join("aur.bin"));
    let fresh = modified(&bin).is_some_and(|time| SystemTime::now().duration_since(time).unwrap_or_default() < Duration::from_secs(24 * 3600));
    if fresh {
        return build_aur(&gz, &bin, None, String::new());
    }
    let (downloaded, notice) = refresh_aur_dump(&gz, &bin, download);
    build_aur(&gz, &bin, downloaded, notice)
}

/// Asks the server for a newer dump than the saved one. Returns the new dump, if one came, and a notice for the user.
fn refresh_aur_dump(gz: &Path, bin: &Path, download: impl Fn(Option<SystemTime>) -> Conditional) -> (Option<Vec<u8>>, String) {
    let since = if bin.exists() { modified(gz) } else { None };
    match download(since) {
        Conditional::Changed { body, modified } => {
            save_aur_dump(gz, &body, modified);
            (Some(body), String::new())
        }
        Conditional::Unchanged => {
            touch(bin, SystemTime::now()); // Unchanged upstream: the cache is fresh for another day
            (None, String::new())
        }
        Conditional::Failed(error) => {
            let notice = if bin.exists() { format!("Cannot refresh the AUR package list ({error}). Showing the saved list.") } else { String::new() };
            (None, notice)
        }
    }
}

/// Saves the downloaded dump with the server's time, so the next If-Modified-Since matches the server's clock.
fn save_aur_dump(gz: &Path, body: &[u8], server_time: Option<SystemTime>) {
    if http::save(gz, body).is_err() {
        return;
    }
    if let Some(time) = server_time {
        touch(gz, time);
    }
}

/// The entries from the compact cache when nothing new was downloaded, else parsed from the dump and cached.
fn build_aur(gz: &Path, bin: &Path, downloaded: Option<Vec<u8>>, notice: String) -> (Vec<AurEntry>, String) {
    if let Some(entries) = downloaded.is_none().then(|| read_aur_cache(bin)).flatten() {
        return (entries, notice);
    }
    let Some(compressed) = downloaded.or_else(|| fs::read(gz).ok()).filter(|d| !d.is_empty()) else {
        return (Vec::new(), "The AUR package list is not downloaded yet. Check your connection and restart HowlStore.".into());
    };
    let Some(json) = gunzip(&compressed) else {
        return (Vec::new(), "The downloaded AUR package list is damaged. It will download again on the next start.".into());
    };
    let Some(entries) = parse_aur_dump(&json) else { return (Vec::new(), "The AUR package list has an unexpected format.".into()) };
    if !write_aur_cache(bin, &entries) {
        return (entries, "Cannot save the AUR cache; the list will be parsed again next start.".into());
    }
    (entries, notice)
}

/// Everything the catalogue is made of.
#[derive(Debug, Default)]
pub struct Parts {
    pub components: Vec<Component>,
    pub repos: Vec<RepoPackage>,
    pub aur: Vec<AurEntry>,
    /// "id/branch" -> (remote, version)
    pub flatpak_offers: HashMap<String, (String, String)>,
    pub overrides: MergeOverrides,
}

#[derive(Debug, Default)]
pub struct Catalogue {
    pub apps: Vec<CatalogApp>,
    pub stats: MergeStats,
    /// The system's app catalogue is not installed: repo apps show without descriptions or icons.
    pub os_metadata_missing: bool,
    /// The sources that could not be read, so their apps or versions are missing
    pub failed: Vec<&'static str>,
}

/// True when a source that was read the last time failed now: the older catalogue is the better one. A source that
/// fails every time (Flatpak is not installed) does not count.
pub fn lost_a_source(old: &[&str], new: &[&str]) -> bool {
    new.iter().any(|source| !old.contains(source))
}

/// One entry per described app with every source that provides it, then the repo and AUR packages nothing describes,
/// then merged across sources.
pub fn assemble(parts: &Parts) -> Catalogue {
    let index = Index::new(parts);
    let mut seen_flatpaks = HashSet::new();
    let mut apps = Vec::new();
    for component in &parts.components {
        if let Some(packages) = index.packages_of(component, &mut seen_flatpaks) {
            apps.push(described_app(component, packages, &index.repos));
        }
    }
    // Stray files in /usr/share/swcatalog can name packages; only Arch's catalogue matches repo packages.
    let os_metadata_missing = !apps.iter().any(|a| a.origin == MetadataOrigin::AppStream && a.packages.iter().any(|p| p.source == Source::Repo));
    let leftovers = leftover_repo_apps(&parts.repos, &apps).chain(leftover_aur_apps(&parts.aur, &apps)).collect::<Vec<_>>();
    apps.extend(leftovers);
    let (apps, stats) = merge_catalog(apps, &parts.overrides);
    Catalogue { apps, stats, os_metadata_missing, failed: Vec::new() }
}

/// The parts looked up by name while descriptions are matched with packages.
struct Index<'a> {
    repos: HashMap<&'a str, &'a RepoPackage>,
    aur: HashMap<&'a str, &'a AurEntry>,
    /// "id/branch" -> (remote, version)
    flatpak_offers: &'a HashMap<String, (String, String)>,
}

impl<'a> Index<'a> {
    fn new(parts: &'a Parts) -> Self {
        Index {
            repos: parts.repos.iter().map(|p| (p.name.as_str(), p)).collect(),
            aur: parts.aur.iter().map(|e| (e.name.as_str(), e)).collect(),
            flatpak_offers: &parts.flatpak_offers,
        }
    }

    /// Every package that provides the described app. None when there is none, or when the app is a Flatpak already
    /// listed (`seen_flatpaks`) or a bundle that is not a Flatpak app.
    fn packages_of(&self, component: &Component, seen_flatpaks: &mut HashSet<String>) -> Option<Vec<Package>> {
        let mut packages = Vec::new();
        if let Some((id, branch)) = component.flatpak_ref() {
            // Flathub added as both a system and a user remote lists every app twice
            if !seen_flatpaks.insert(format!("{id}/{branch}")) {
                return None;
            }
            packages.push(self.flatpak_package(component, &id, &branch));
        } else if component.flatpak_bundle.is_some() {
            return None;
        }
        packages.extend(component.pkgnames.iter().filter_map(|name| self.named_package(name)));
        // Empty: metadata for a package that no enabled repo provides
        (!packages.is_empty()).then_some(packages)
    }

    /// The remote comes from `flatpak remote-ls`: newer Flatpak writes origin="flatpak" into every remote's catalogue,
    /// and `flatpak install flatpak <id>` finds no such remote.
    fn flatpak_package(&self, component: &Component, id: &str, branch: &str) -> Package {
        let offer = self.flatpak_offers.get(&format!("{id}/{branch}"));
        let remote = offer.map_or(component.origin.as_str(), |(r, _)| r.as_str());
        Package::new(Source::Flatpak, id, remote, offer.map_or("", |(_, v)| v.as_str()))
    }

    /// The repository package with this name, else the AUR one: our overlay describes AUR packages by name.
    fn named_package(&self, name: &str) -> Option<Package> {
        if let Some(package) = self.repos.get(name) {
            return Some(Package::new(Source::Repo, &package.name, &package.repo, &package.version));
        }
        self.aur.get(name).map(|entry| aur_package(entry))
    }
}

fn aur_package(entry: &AurEntry) -> Package {
    Package { popularity: entry.popularity, ..Package::new(Source::Aur, &entry.name, "aur", &entry.version) }
}

/// The catalogue entry of an AppStream description and the packages that provide it.
fn described_app(component: &Component, packages: Vec<Package>, repos: &HashMap<&str, &RepoPackage>) -> CatalogApp {
    let homepage = homepage(component, &packages, repos);
    let icon_path = component.cached_icon().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let icon = if icon_path.is_empty() { component.fallback_icon().unwrap_or_default().to_string() } else { String::new() };
    let app = CatalogApp {
        key: normalize_component_id(&component.id),
        name: component.name.clone(),
        summary: component.summary.clone(),
        description: component.description.clone(),
        homepage,
        links: links(component),
        categories: component.categories.clone(),
        keywords: component.keywords.clone(),
        component_id: component.id.clone(),
        desktop_id: component.desktop_id.clone().unwrap_or_default(),
        icon_path,
        icon,
        screenshots: component.screenshot_urls(4),
        origin: if component.origin == "howlstore" { MetadataOrigin::Overlay } else { MetadataOrigin::AppStream },
        packages,
        ..Default::default()
    };
    with_releases(app, &component.releases)
}

/// The described website. Arch generates many entries from desktop files without one; the package URL still
/// identifies the project.
fn homepage(component: &Component, packages: &[Package], repos: &HashMap<&str, &RepoPackage>) -> String {
    let described = component.urls.iter().find(|(kind, _)| kind == "homepage").map(|(_, u)| u.clone()).unwrap_or_default();
    if !described.is_empty() {
        return described;
    }
    packages.iter().find(|p| p.source == Source::Repo).map(|p| repos[p.name.as_str()].url.clone()).unwrap_or_default()
}

/// The web links of each kind the store shows, in this order.
fn links(component: &Component) -> Vec<Link> {
    let is_web = |url: &str| url.starts_with("https://") || url.starts_with("http://");
    ["homepage", "vcs-browser", "bugtracker", "help", "donation", "translate", "contribute", "faq"]
        .into_iter()
        .filter_map(|kind| component.urls.iter().find(|(k, url)| k == kind && is_web(url)).map(|(_, url)| Link { kind: kind.into(), url: url.clone() }))
        .collect()
}

/// The newest release in the app's own fields, and up to seven older ones (newest first).
fn with_releases(app: CatalogApp, releases: &[crate::appstream::Release]) -> CatalogApp {
    let Some((latest, older)) = releases.split_first() else { return app };
    let older_releases = older
        .iter()
        .take(7)
        .map(|older| Release { version: older.version.clone(), date: date_of(older.timestamp), notes: older.description.chars().take(4000).collect() })
        .collect();
    CatalogApp {
        release_version: latest.version.clone(),
        release_date: date_of(latest.timestamp),
        release_notes: latest.description.clone(),
        older_releases,
        ..app
    }
}

/// The ISO date of a release, empty when it has none.
fn date_of(timestamp: i64) -> String {
    if timestamp > 0 {
        http::iso_date(timestamp)
    } else {
        String::new()
    }
}

/// The repository packages no description provides, one entry each.
fn leftover_repo_apps<'a>(repos: &'a [RepoPackage], apps: &[CatalogApp]) -> impl Iterator<Item = CatalogApp> + 'a {
    let claimed = claimed_names(apps, Source::Repo);
    repos.iter().filter(move |p| !claimed.contains(&p.name)).map(|package| CatalogApp {
        key: format!("pkg:{}", package.name),
        name: package.name.clone(),
        summary: package.description.clone(),
        packages: vec![Package::new(Source::Repo, &package.name, &package.repo, &package.version)],
        ..Default::default()
    })
}

/// The AUR packages with details that no description provides, one entry each.
fn leftover_aur_apps<'a>(aur: &'a [AurEntry], apps: &[CatalogApp]) -> impl Iterator<Item = CatalogApp> + 'a {
    let claimed = claimed_names(apps, Source::Aur);
    aur.iter().filter(move |e| e.detailed() && !claimed.contains(&e.name)).map(|entry| CatalogApp {
        key: format!("aur:{}", entry.name),
        name: entry.name.clone(),
        summary: entry.description.clone(),
        homepage: entry.url.clone(),
        packages: vec![aur_package(entry)],
        ..Default::default()
    })
}

/// The names of the packages from `source` that the entries already provide.
fn claimed_names(apps: &[CatalogApp], source: Source) -> HashSet<String> {
    apps.iter().flat_map(|a| &a.packages).filter(|p| p.source == source).map(|p| p.name.clone()).collect()
}

/// Reads every source side by side and assembles the catalogue. Problems are reported, and the sources that worked
/// still make a catalogue.
pub fn load(sources: &dyn Sources, cache_dir: &Path, language: &Language) -> (Catalogue, Vec<String>) {
    let dirs = metadata_dirs();
    let (mut problems, mut failed) = (Vec::new(), Vec::new());
    let parts = std::thread::scope(|scope| {
        let components = scope.spawn(|| appstream::load_all(&appstream::catalogue_files(&crate::paths::home(), &dirs), language));
        let distro = crate::system::current();
        let repos = scope.spawn(|| load_repos(sources, distro));
        let offers = scope.spawn(|| load_flatpak_offers(sources));
        // The AUR builds Arch packages: elsewhere its index is not downloaded
        let aur = scope.spawn(|| {
            if distro.is_arch() {
                load_aur(cache_dir, |since| http::get_if_modified(AUR_DUMP_URL, since, Duration::from_secs(60)))
            } else {
                Default::default()
            }
        });
        let (components, catalogue_problems) = components.join().unwrap_or_else(|_| (Vec::new(), vec!["The reader stopped unexpectedly".into()]));
        if !catalogue_problems.is_empty() {
            failed.push("descriptions");
        }
        problems.extend(catalogue_problems.into_iter().map(|p| format!("Cannot read a catalogue: {p}")));
        let repos = repos.join().unwrap_or_else(|_| Err("The repository list stopped unexpectedly".into())).unwrap_or_else(|e| {
            problems.push(e);
            failed.push("repositories");
            Vec::new()
        });
        let flatpak_offers = offers.join().unwrap_or_else(|_| Err("The Flatpak list stopped unexpectedly".into())).unwrap_or_else(|e| {
            problems.push(e);
            failed.push("flatpak");
            HashMap::new()
        });
        let (aur, notice) = aur.join().unwrap_or_default();
        if distro.is_arch() && aur.is_empty() {
            failed.push("aur"); // A saved list that could not be refreshed still counts as read
        }
        if !notice.is_empty() {
            problems.push(notice);
        }
        let dir_refs: Vec<&Path> = dirs.iter().map(PathBuf::as_path).collect();
        Parts { components, repos, aur, flatpak_offers, overrides: load_merge_overrides(&dir_refs) }
    });
    (Catalogue { failed, ..assemble(&parts) }, problems)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::Output;

    struct Fake(HashMap<&'static str, Output>);

    impl Sources for Fake {
        fn run(&self, program: &str, _: &[&str]) -> Output {
            self.0.get(program).cloned().unwrap_or(Output { code: -1, stdout: String::new(), stderr: "missing".into() })
        }
        fn get(&self, _: &str, _: u64) -> Result<Vec<u8>, String> {
            Err("offline".into())
        }
    }

    fn ok(stdout: &str) -> Output {
        Output { code: 0, stdout: stdout.into(), stderr: String::new() }
    }

    fn on(family: Family, manager: Manager) -> Distro {
        Distro { family, manager, name: String::new() }
    }

    #[test]
    fn repos_flatpak_offers_and_remotes() {
        let fake = Fake(HashMap::from([
            ("pacman-conf", ok("core\nextra\n")),
            ("expac", ok("extra\tkrita\t5.2-1\tPaint\thttps://krita.org\n")),
            ("flatpak", ok("org.kde.krita\tstable\tflathub\t5.2.9\n")),
        ]));
        assert_eq!(load_repos(&fake, &on(Family::Arch, Manager::Pacman)).unwrap()[0].name, "krita");
        assert_eq!(load_flatpak_offers(&fake).unwrap()["org.kde.krita/stable"], ("flathub".to_string(), "5.2.9".to_string()));
        let remotes = Fake(HashMap::from([("flatpak", ok("flathub\tsystem\nmine\tuser\nold\tsystem,disabled\n"))]));
        assert_eq!(flatpak_remotes(&remotes).unwrap(), (vec!["mine".to_string()], vec!["flathub".to_string()]));
        let no_expac = Fake(HashMap::from([("pacman-conf", ok("core\n"))]));
        assert!(load_repos(&no_expac, &on(Family::Arch, Manager::Pacman)).unwrap_err().contains("need expac"));
    }

    #[test]
    fn flatpak_lists_refresh_needs_an_answer() {
        use std::cell::Cell;
        let time = |seconds| Some(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds));
        let refresh = |out: Output, before: Option<SystemTime>, after: Option<SystemTime>| {
            let asked = Cell::new(false);
            refresh_flatpak_lists(&Fake(HashMap::from([("flatpak", out)])), || if asked.replace(true) { after } else { before })
        };
        assert_eq!(refresh(ok(""), time(1), time(2)), Ok(()));
        assert!(refresh(ok(""), time(1), time(1)).is_err()); // Offline: flatpak still exits with 0
        assert_eq!(refresh(ok(""), None, time(1)), Ok(())); // The first download
        assert_eq!(refresh(ok(""), None, None), Ok(())); // No remotes
        let failed = |code, stderr: &str| Output { code, stdout: String::new(), stderr: stderr.into() };
        assert_eq!(refresh(failed(1, "error: no\n"), time(1), time(2)), Err("error: no".into()));
        assert_eq!(refresh(failed(-1, "Cannot start flatpak: not found"), None, None), Ok(()));
        assert!(refresh(failed(-1, "The request timed out."), time(1), time(1)).is_err());
    }

    #[test]
    fn only_a_newly_failed_source_keeps_the_old_catalogue() {
        assert!(lost_a_source(&[], &["flatpak"]));
        assert!(lost_a_source(&["flatpak"], &["flatpak", "repositories"]));
        assert!(!lost_a_source(&["flatpak"], &["flatpak"])); // Flatpak is not installed
        assert!(!lost_a_source(&["aur"], &[]));
    }

    #[test]
    fn packagekit_repos_prefer_the_repository_name() {
        let fedora = "Results:\nInstalled    gimp-3.0.2-1.fc41.x86_64 (installed)\nAvailable    gimp-3.0.4-1.fc41.x86_64 (updates)\nAvailable    krita-1:5.2.9-1.fc41.x86_64 (fedora)\n";
        let repos = load_repos(&Fake(HashMap::from([("pkcon", ok(fedora))])), &on(Family::Rpm, Manager::PackageKit)).unwrap();
        let rows: Vec<_> = repos.iter().map(|p| (p.name.as_str(), p.repo.as_str(), p.version.as_str())).collect();
        assert_eq!(rows, [("gimp", "updates", "3.0.4-1.fc41"), ("krita", "fedora", "1:5.2.9-1.fc41")]);
        let debian = "Listing...\nnano/stable,now 8.4-1+deb13u1 amd64 [installed]\n0ad-data/stable 0.27.0-1 all\n";
        let repos = load_repos(&Fake(HashMap::from([("apt", ok(debian))])), &on(Family::Deb, Manager::PackageKit)).unwrap();
        let rows: Vec<_> = repos.iter().map(|p| (p.name.as_str(), p.repo.as_str(), p.version.as_str())).collect();
        assert_eq!(rows, [("nano", "stable", "8.4-1+deb13u1"), ("0ad-data", "stable", "0.27.0-1")]);
        assert!(load_repos(&Fake(HashMap::new()), &on(Family::Other, Manager::None)).unwrap().is_empty());
    }

    fn component(id: &str, origin: &str, pkgnames: &[&str], bundle: Option<&str>) -> Component {
        Component {
            id: id.into(),
            origin: origin.into(),
            name: id.into(),
            pkgnames: pkgnames.iter().map(|s| s.to_string()).collect(),
            flatpak_bundle: bundle.map(Into::into),
            ..Default::default()
        }
    }

    #[test]
    fn sources_join_into_one_entry_and_leftovers_get_their_own() {
        let parts = Parts {
            components: vec![
                component("org.kde.krita", "flatpak", &[], Some("app/org.kde.krita/x86_64/stable")), // Newer Flatpak's origin
                component("org.kde.krita", "flathub-user", &[], Some("app/org.kde.krita/x86_64/stable")), // The same remote twice
                component("org.kde.krita.desktop", "archlinux-arch-extra", &["krita"], None),
                component("org.example.Gone", "archlinux-arch-extra", &["gone"], None), // No repo has it
                component("org.cachyos.hello", "howlstore", &["fancy-aur"], None),
            ],
            repos: vec![
                RepoPackage {
                    name: "krita".into(),
                    repo: "extra".into(),
                    version: "5.2-1".into(),
                    description: "Paint".into(),
                    url: "https://krita.org".into(),
                },
                RepoPackage { name: "zsh".into(), repo: "extra".into(), version: "5.9".into(), description: "Shell".into(), url: String::new() },
            ],
            aur: vec![
                AurEntry { name: "fancy-aur".into(), version: "1".into(), votes: 5, popularity: 1.5, ..Default::default() },
                AurEntry { name: "other-aur".into(), version: "2".into(), votes: 3, description: "Other".into(), ..Default::default() },
                AurEntry { name: "quiet-aur".into(), version: "3".into(), votes: 0, ..Default::default() }, // No votes: search only
            ],
            flatpak_offers: HashMap::from([("org.kde.krita/stable".into(), ("flathub".into(), "5.2.9".into()))]),
            overrides: MergeOverrides::default(),
        };
        let catalogue = assemble(&parts);
        let keys: Vec<&str> = catalogue.apps.iter().map(|a| a.key.as_str()).collect();
        assert!(!catalogue.os_metadata_missing);
        assert!(keys.contains(&"pkg:zsh") && keys.contains(&"aur:other-aur") && !keys.iter().any(|k| k.contains("quiet") || k.contains("Gone")));
        let krita = catalogue.apps.iter().find(|a| a.packages.iter().any(|p| p.name == "krita")).unwrap();
        let sources: Vec<Source> = krita.packages.iter().map(|p| p.source).collect();
        assert!(sources.contains(&Source::Flatpak) && sources.contains(&Source::Repo), "{sources:?}"); // Flathub and Arch merged
        assert_eq!(krita.packages.iter().filter(|p| p.source == Source::Flatpak).count(), 1);
        assert_eq!(krita.packages.iter().find(|p| p.source == Source::Flatpak).unwrap().repo, "flathub"); // The remote, not the origin
        assert_eq!(krita.homepage, "https://krita.org"); // From the package when the metadata has no website
        let hello = catalogue.apps.iter().find(|a| a.key == "org.cachyos.hello").unwrap();
        assert_eq!((hello.origin, hello.packages[0].source, hello.packages[0].popularity), (MetadataOrigin::Overlay, Source::Aur, 1.5));
    }

    #[test]
    fn described_app_fields_and_missing_os_metadata() {
        use crate::appstream::{Icon, Release as Released};
        let release = |version: &str, timestamp| Released { version: version.into(), timestamp, description: format!("<p>{version}</p>") };
        let hello = Component {
            urls: vec![
                ("bugtracker".into(), "https://bugs.example".into()),
                ("homepage".into(), "https://hello.example".into()),
                ("help".into(), "ftp://help.example".into()), // Not a web address: no link
            ],
            releases: vec![release("3", 1_715_904_000), release("2", 0), release("1", 1_600_000_000)],
            icons: vec![Icon { kind: "stock".into(), width: 0, value: "hello".into() }],
            desktop_id: Some("hello.desktop".into()),
            ..component("org.example.Hello", "howlstore", &["hello"], None) // The overlay naming a repo package
        };
        let parts = Parts {
            components: vec![hello],
            repos: vec![RepoPackage { name: "hello".into(), repo: "extra".into(), version: "3-1".into(), description: String::new(), url: String::new() }],
            ..Default::default()
        };
        let catalogue = assemble(&parts);
        assert!(catalogue.os_metadata_missing, "only the overlay matched a repo package");
        let app = &catalogue.apps[0];
        let links: Vec<_> = app.links.iter().map(|l| (l.kind.as_str(), l.url.as_str())).collect();
        assert_eq!(links, [("homepage", "https://hello.example"), ("bugtracker", "https://bugs.example")]);
        assert_eq!((app.homepage.as_str(), app.icon.as_str(), app.icon_path.as_str(), app.desktop_id.as_str()), ("https://hello.example", "hello", "", "hello.desktop"));
        assert_eq!((app.release_version.as_str(), app.release_date.as_str(), app.release_notes.as_str()), ("3", "2024-05-17", "<p>3</p>"));
        let older: Vec<_> = app.older_releases.iter().map(|r| (r.version.as_str(), r.date.as_str())).collect();
        assert_eq!(older, [("2", ""), ("1", "2020-09-13")]);
        assert_eq!(app.origin, MetadataOrigin::Overlay);
    }

    #[test]
    fn aur_dump_downloads_once_a_day_and_only_when_changed() {
        use flate2::{write::GzEncoder, Compression};
        use std::cell::Cell;
        use std::io::Write;
        let cache = tempfile::tempdir().unwrap();
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        gz.write_all(br#"[{"Name":"foo","Version":"1","NumVotes":2,"Description":"Foo","URL":"https://foo","Popularity":0.5}]"#).unwrap();
        let body = gz.finish().unwrap();
        let calls = Cell::new(0);
        let (entries, notice) = load_aur(cache.path(), |since| {
            calls.set(calls.get() + 1);
            assert!(since.is_none());
            Conditional::Changed { body: body.clone(), modified: None }
        });
        assert_eq!((entries.len(), notice.as_str()), (1, ""));
        // Within a day the cache is read and nothing is downloaded
        let (entries, _) = load_aur(cache.path(), |_| panic!("downloaded again"));
        assert_eq!(entries[0].name, "foo");
        // A day later the server says nothing changed: the cache is used and marked fresh
        touch(&cache.path().join("aur.bin"), SystemTime::now() - Duration::from_secs(2 * 24 * 3600));
        let (entries, _) = load_aur(cache.path(), |since| {
            assert!(since.is_some());
            Conditional::Unchanged
        });
        assert_eq!(entries.len(), 1);
        assert_eq!(calls.get(), 1);
        // Offline with an old cache: the saved list and a notice
        touch(&cache.path().join("aur.bin"), SystemTime::now() - Duration::from_secs(2 * 24 * 3600));
        let (entries, notice) = load_aur(cache.path(), |_| Conditional::Failed("offline".into()));
        assert!(entries.len() == 1 && notice.contains("offline"));
        // Nothing saved and offline
        let empty = tempfile::tempdir().unwrap();
        let (entries, notice) = load_aur(empty.path(), |_| Conditional::Failed("offline".into()));
        assert!(entries.is_empty() && notice.contains("not downloaded yet"));
    }
}
