<div align="center">

<img src=".github/assets/banner.svg" width="100%" alt="HowlStore: one store and updater for Linux" />

[![Rust](https://img.shields.io/badge/Rust-cxx--qt-dea584?logo=rust&logoColor=white)](Cargo.toml)
[![Qt 6](https://img.shields.io/badge/Qt_Quick-6-41CD52?logo=qt&logoColor=white)](howlstore-app/qml)
[![KDE](https://img.shields.io/badge/desktop-KDE-1d99f3?logo=kde&logoColor=white)](https://kde.org)
[![Arch Linux](https://img.shields.io/badge/Arch-CachyOS-1793d1?logo=archlinux&logoColor=white)](https://cachyos.org)
[![Fedora](https://img.shields.io/badge/Fedora-51a2da?logo=fedora&logoColor=white)](https://fedoraproject.org)
[![Debian](https://img.shields.io/badge/Debian_13-a80030?logo=debian&logoColor=white)](https://www.debian.org)
[![License: GPL-3.0-or-later](https://img.shields.io/badge/license-GPL--3.0--or--later-blue)](LICENSE)

**One software store and system updater for Arch Linux, CachyOS, Fedora and Debian.**
Flathub, the system's repositories, AppImages and, on Arch, the AUR in one catalogue.

<img src="previews/explore.png" width="31%" alt="Explore" />&nbsp;
<img src="previews/installed.png" width="31%" alt="Installed" />&nbsp;
<img src="previews/updates.png" width="31%" alt="Updates" />

<sub>Screenshots use a small sample catalogue.</sub>

</div>

> **WoofStore is now HowlStore.** Existing WoofStore installs switch on their next update, with no extra step. Settings, imported AppImages and their launchers move over the first time HowlStore starts.

> [!WARNING]
> **Early stage.** HowlStore is a personal project, provided as is, without any warranty. Expect bugs and missing features.

## Highlights

| | |
| --- | --- |
| 📦 **One catalogue** | Flathub, the system's repositories (pacman, or dnf and apt through PackageKit) and, on Arch, the AUR. The same app from several sources is one entry with a source menu. |
| 🔄 **One System Update button** | The system upgrade first, then AUR, Flatpak and AppImage updates. |
| 📰 **News before upgrades** | On Arch and CachyOS the confirmation lists their news since your last update. |
| 🧊 **Native Qt 6 and KDE** | Rust with a Qt Quick interface in the Plasma style. It follows your KDE theme. |

## Install

On Arch Linux, CachyOS, Fedora, or Debian 13 and newer:

```bash
curl -fsSL https://raw.githubusercontent.com/LaskyWolf/howlstore/main/install.sh | bash
```

On Arch the script builds a normal pacman package (`howlstore`) from the source. On Fedora and Debian it downloads the package built for the latest release (from HowlStore 2.1.0 on), checks its SHA-256, and installs it with `dnf` or `apt`, which also install what it needs. It asks for your password through `sudo`, and the package manager asks you to confirm. Run the same command again to update. Ubuntu and Linux Mint get the Debian package; they are not tested. To uninstall:

```bash
curl -fsSL https://raw.githubusercontent.com/LaskyWolf/howlstore/main/install.sh | bash -s -- --uninstall
```

From a clone of this repository, `makepkg -s` and then `sudo pacman -U howlstore-[0-9]*.pkg.tar.*` do the same. The build also makes a `woofstore` package: older WoofStore versions update through it, and it is not needed otherwise.

Optional programs: `flatpak` for Flathub apps; on Arch, `paru` to find AUR updates and `devtools` to build AUR packages in a clean chroot.

### What changes between systems

The store reads `/etc/os-release` when it starts and picks the tools of that system.

| | Arch, CachyOS | Fedora | Debian |
| --- | --- | --- | --- |
| System packages | `pacman`, through the root helper | PackageKit (`pkcon`), which asks for the password itself | PackageKit (`pkcon`) |
| App descriptions and icons | `archlinux-appstream-data` | `appstream-data` | `appstream` (Debian's DEP-11 files; the package turns on apt's icon download) |
| AUR, orphan packages, service restarts, news in the confirmation | ✓ | – | – |
| Restart notice after a kernel update | new kernel in `/usr/lib/modules` | `needs-restarting -r` | `/run/reboot-required` |
| The store's own update | the release's pacman package, or a build from source | the release's `.rpm` | the release's `.deb` |

## Features

- **Explore:** every app from Flathub, the system's repositories and, on Arch, the AUR. The same app from several sources is one entry with a source menu. Search suggests names as you type; packages without app metadata appear under Other packages. The home page has featured apps and a Trending / Popular / New / Updated module for Flathub. The search and filters stay at the top while you scroll.
- **Installed:** the apps in your application menu, like the Start menu: Flatpaks, system packages, AUR/local packages, AppImages and other launchers (Steam game shortcuts are left out). Add AppImage and Add Flatpak accept files by click or drop and use the normal install window.
- **Updates:** checks system, AUR, Flatpak and AppImage updates when the store starts and on demand.
  - **System Update** is the one button for everything: a full system upgrade (`pacman -Syu` on Arch, `pkcon update` elsewhere) first, then Flatpak apps and AppImages, then, on Arch, a list of orphan packages. AUR updates, when you include them, are reviewed one by one while the system updates, and build as their own operation after it. On Arch each repository package also has its own Update button. Arch packages are built to update together, so the store first finds the waiting updates of the packages that depend on it, which were rebuilt for its new version; when there are any, it lists them and updates them all in one run, or nothing. An AUR package's Update button shows its recipe for review, as an install does, then builds and installs that package alone. On Fedora and Debian system packages update together, so their rows have no button of their own. Clicking an installed app's row opens its page, as on Installed. The button takes the accent colour while the system has updates and is grey otherwise. The sidebar badge is red when the system has updates and accent-coloured when only apps do.
  - The run does not depend on the store: it keeps going if you close HowlStore, and a shutdown or suspend waits for it. Its output is saved in `~/.local/share/HowlStore/HowlStore/job/`; after the run the last one stays in `last-job.log` there. Open the store again to see how it ended. After an upgrade the store restarts itself only if the upgrade replaced a file it is running from (for example Qt); otherwise it keeps running.
  - **HowlStore itself:** the Updates page lists a new HowlStore when GitHub has a newer release than the one running. It has its own Update button, and System Update includes it as the last step: it downloads the package GitHub Actions built for that release (pacman, rpm or deb), checks its SHA-256, and installs it with `pacman -U` or `pkcon install-local`. A package that does not match its checksum is not installed. On Arch, if the release has no package, it builds the release with makepkg instead (the password is asked once more for that step). The store restarts, and opens the Updates page again, only when the files it runs from were replaced (its own new version, or a library such as Qt); otherwise it keeps running.
  - The News page has a Filters button like Explore's that opens coloured topic buttons (Security, Gaming, Desktop, Hardware, Apps, Linux); with none chosen it shows everything. A topic comes from the source, the feed's own categories and words in the title and summary.
  - On Arch, before the upgrade, the confirmation lists Arch and CachyOS news published since your last System Update, so a manual intervention is read before it matters.
  - If the system upgrade fails, nothing else is updated. A failure in the Flatpak or AppImage step is reported and the next step still runs.
  - **AppImages** update over https only, and a download must match the SHA-1 its publisher's `.zsync` file gives, or the old copy stays.
  - **Development (git) packages:** their AUR version is only the maintainer's last snapshot, so it cannot show when they have news. The store reads the commit each one was built from (in its version, e.g. `r627.b016d7d1`) and asks the project for its newest commit with `git ls-remote`, which changes nothing. A package with a newer commit shows as "newer commit …" and is reviewed and rebuilt like any AUR update.
  - **AUR updates** go through the same review as a first install: each recipe is shown, with what changed since you last approved it, and nothing is built until you approve it. They build in the clean chroot, and each keeps its install reason.
  - **Tray icon:** `howl-store --tray` starts at login and keeps the store's line icon in the system tray. Its tooltip says how many updates are waiting; a click opens the Updates page, and its menu has Check now and Quit. It checks 5 minutes after login, every 6 hours and 2 minutes after pacman or Flatpak change the installed packages, at the lowest CPU and disk priority: the system (`checkupdates` on Arch, which uses a copy of the package database and needs no password; `pkcon get-updates` elsewhere), the AUR, Flatpak and HowlStore itself. AppImages are checked when the store opens. When the list of updates changes, a notification lists them; clicking it opens the Updates page (`howl-store --updates`). Turn it off in System Settings > Autostart, or remove `/etc/xdg/autostart/io.github.laskywolf.HowlStore.Tray.desktop` from your session with `cp /etc/xdg/autostart/io.github.laskywolf.HowlStore.Tray.desktop ~/.config/autostart/ && echo Hidden=true >> ~/.config/autostart/io.github.laskywolf.HowlStore.Tray.desktop`.
  - After an update that installs a new kernel, a desktop notification offers to restart.
- **News:** cards with cover pictures in two or three columns, with search, from Arch Linux, CachyOS, the Linux kernel, KDE, LWN.net, 9to5Linux, Phoronix, GamingOnLinux, OMG! Ubuntu, Fedora Magazine, Linuxiac and It's FOSS. The page starts with the newest two articles per source; Show more adds more. Unread news from Arch Linux and CachyOS put an accent badge on the sidebar icon.
- **Desktop links:** the installer makes HowlStore the program for `appstream:` links and for `.flatpakref` and `.flatpak` files. KRunner's "Install" suggestions and a downloaded `.flatpakref` of a catalogue app open on that app's page; a file for an app the catalogue does not list asks before it installs. Starting the store again hands the request to the open window. By hand: `gio mime application/vnd.flatpak.ref io.github.laskywolf.HowlStore.desktop` (and the same for `application/vnd.flatpak` and `x-scheme-handler/appstream`).
- **Activity:** history of package operations. Click an entry to reopen its window.

Run the store as your normal user. Steps that need root run through one small helper, `/usr/lib/howlstore/howlstore-root`, started with `pkexec`. It accepts only its own requests (install, install files, install Flatpak files, remove, upgrade, restart services) and checks every package name, file and service. Package and Flatpak files are copied into a folder only root can open, then checked and installed from there, so they cannot change in between. Its polkit actions give the password dialog HowlStore's message, for example "HowlStore needs your password to install software." The chroot tools ask through `sudo`, with a KDialog or Zenity prompt.

**One password for 10 minutes** (installed store on Arch): an operation that needs root waits in its window, behind a fence on the progress rail, and HowlStore asks for the password there itself:

- The store registers its own polkit agent for its own process only. Other programs keep KDE's password window. If the agent cannot register, KDE's window asks instead.
- The question shows what polkit unlocks: the action's description and id (`io.github.laskywolf.howlstore.unlock`) and the account whose password it wants. It follows every step PAM asks for: a password, a code, a fingerprint or face prompt, several in a row. "Not now" cancels the operation.
- The right password starts `howlstore-root serve` (`/usr/lib/howlstore/howlstore-keeper`), which stays for 10 minutes. During that time the store's operations reach the root helper through a socket in `/run/howlstore` without asking again. The sidebar shows the pup with a key, the time left and a Lock button.
- The keeper runs only the steps of operations the store started. When an operation starts, the store sends the keeper its root steps over the keeper's private stdin: an exact request, or for AUR builds and the self-update, the verb and the folders its files may come from. The keeper runs a request only if it matches one of these, and each one once; a step it does not run asks with `pkexec`. Installs that another program asked for over D-Bus (a `.flatpakref` file) never get one, so polkit always asks for them.
- It answers only a process of the same user that runs `/usr/bin/howl-store` and was started by that store through processes of that user only (checked with `SO_PEERCRED`, `SO_PEERPIDFD` where the kernel has it, and `/proc`). An AUR build's PKGBUILD runs under `sudo`, so it cannot use the unlock. A request must arrive whole within 5 seconds, and the keeper checks again that it is still unlocked before it runs one.
- While the keeper is in use, every operation runs with a `PATH` of root-owned folders only, starting with `/usr/lib/howlstore/bin`, whose `pkexec` asks the keeper first. A program placed in a folder the user can write is never found by name inside an operation. The store makes itself non-dumpable, so other programs of the user cannot attach to it.
- It closes after 10 minutes, on Lock, or as soon as the store quits. A step after that asks with `pkexec` as before. An AUR build that outlasts the 10 minutes asks again to install, and its chroot steps still ask through `sudo`.
- Limits: the typed password passes through Qt and polkit's agent library, which keep copies HowlStore cannot wipe. A program of the same user that attaches to a running operation can use that operation's own steps before it does. Fedora and Debian use PackageKit, whose questions come from KDE's window.

## Installing and removing

Install, Reinstall and Remove run the real package manager in the background, one operation at a time, with a progress window (steps, one status line, "Show details" for the raw output).

- **Flatpak:** `flatpak install --system -y <remote> <id>`.
- **Repository:** `pacman -S --needed --noconfirm <name>` through the root helper on Arch; `pkcon install -y <name>` on Fedora and Debian. On Arch, when the install brings other packages along, the store first lists them with the download size (from `pacman -Sp`, which needs no password) and asks. On removal, the option "Also remove dependencies nothing else needs" names those dependencies and the space they free (from `pacman -Rsp` and `expac`).
- **AUR** (Arch only): the store downloads the build files, shows the AUR facts (maintainer, votes, dates), lists lines to read twice (downloads, `curl | sh`, install scripts, unusual source hosts, skipped checksums) and shows what changed since you last approved the package. The Build button stays off until you tick "I read the recipe". It then builds in a clean chroot (package `devtools`) and installs only the built file with `pacman -U`, through the root helper. The chroot lives in `~/.cache/HowlStore/chroot` and uses the repositories of your `/etc/pacman.conf`, so dependencies from `multilib` or CachyOS resolve. The first build creates it (about 1 GB, a few minutes, asks for your password); later builds only update it. A chroot keeps the build away from your files; it is not a sandbox, and the installed package runs as root. Dependencies that no repository has are looked up in the AUR (up to 8 packages in all): you review the build files of each one, they are built first in the same chroot, and they are installed as dependencies before the package itself. A dependency that is neither in the repositories nor in the AUR stops the install with its name. Build files are downloaded under `~/.cache/HowlStore/aur-build`, not `/tmp`.
- **AppImage:** copied to `~/.local/share/HowlStore/appimages` and added to the app menu, without being run. Its name, icon, description and categories are read from inside the file. Removing it offers the settings, data and cache folders it left; only caches are ticked. Updates need the update information the publisher embeds in the file (`gh-releases-zsync` or `zsync`): the store compares the checksum of your file with the one the publisher lists, and a newer file replaces the old one. The others show “No update source” in Installed.
- **Remove:** a dialog asks what else to delete. Caches are pre-selected; settings and data (`~/.config`, `~/.local/share`, `~/.var/app`) are not. Only folders whose name equals the app or package name are offered.
- **Open:** Flatpaks start with `flatpak run`; other apps through their desktop file.

On Arch, pacman installs can cause a partial upgrade if your repository database is newer than your system; run System Update first.

## Network

The store contacts only these services: Flathub (catalogue, statistics), the system's mirrors through `pacman` or PackageKit, appstream.debian.org (screenshots on Debian), the AUR, pkgstats and odrs.gnome.org (ratings, with the Flatpak ID of the app you open), api.github.com and the AppImage publisher's release files (AppImage updates), the news sources above, and duckduckgo.com (a short description for an installed app that no package database knows). Answers are cached in `~/.cache/HowlStore`.

## Development

The code is a Cargo workspace:

- `howlstore-core`: logic that needs no user interface and touches no network: job runner and lane queue, AppImage update information and import, update and AUR build scripts, catalogue model and merging, launchers, news feeds, build-file review, leftovers.
- `howlstore-system`: access to the system and the network: commands with a time limit, HTTP with a disk cache, the catalogue, installed apps, news, rankings, AUR services, update checks, and the activity of package operations.
- `howlstore-app`: the window, built with [cxx-qt](https://github.com/KDAB/cxx-qt) and QML in the Plasma style (qqc2-desktop-style).
- `packaging`: the root helper, its polkit actions, `install-files.sh` (the file layout every package shares) and `build-package.sh` (the `.rpm` and `.deb`; `.github/workflows/release.yml` runs it for each release).

Install the dependencies, then build, test and run:

```bash
sudo pacman -S --needed rust qt6-base qt6-declarative qt6-imageformats qqc2-desktop-style breeze-icons archlinux-appstream-data expac pacman-contrib polkit polkit-qt6 git flatpak
```

On Fedora: `sudo dnf install cargo gcc-c++ lld qt6-qtbase-devel qt6-qtdeclarative-devel polkit-qt6-1-devel qt6-qtimageformats kf6-qqc2-desktop-style PackageKit appstream-data`. On Debian 13: `sudo apt install qt6-base-dev qt6-declarative-dev libpolkit-qt6-1-dev pkg-config qt6-image-formats-plugins qml6-module-org-kde-desktop packagekit-tools appstream`, and Rust from [rustup](https://rustup.rs) (Debian's is too old for the dependencies).

```bash
cargo test
```

```bash
cargo run --release -p howlstore-app
```

QML files are compiled into the program, so run `cargo run` again after editing them. The tests run the generated scripts and the root helper with stand-ins for pkexec, pacman, flatpak, systemctl and curl, so they change nothing on the system. A debug build that is not installed runs the root helper from `packaging/`, and Plasma shows the generic pkexec password dialog instead of HowlStore's; a release build only uses the installed one. The 10-minute unlock works only for the installed store and keeper; a build from the source tree asks at each step.

If Flatpak has no app source, Explore shows an **Add Flathub** button, which runs these two commands for your user. By hand:

```bash
flatpak remote-add --user --if-not-exists flathub https://dl.flathub.org/repo/flathub.flatpakrepo
flatpak update --user --appstream
```

Catalogue data:

- Repository apps get names, icons and screenshots from the system's AppStream catalogue (see the table above). Without it, Explore shows the install command.
- The AUR package list downloads once a day (about 10 MB). Popularity rankings from Flathub and pkgstats refresh daily.
- App versions are read when the window opens, after each System Update and with Refresh in Explore, which also downloads the Flatpak app lists. Pacman's lists only change with a System Update.
- To add descriptions or icons for CachyOS and AUR apps, or to fix a wrong merge, see [metadata/README.md](metadata/README.md).

Checks without a person:

- `HOWLSTORE_QUIT_AFTER_MS=3000 HOWLSTORE_SCREENSHOT=/tmp/shot.png` makes the window save a picture of itself and quit. `HOWLSTORE_PREVIEW` picks a page and its states, for example `installed,expanded` (see `howlstore-app/qml/Main.qml`). `password` also runs `pkexec /usr/bin/true` from the store, so its own password question shows; the check quits before anything runs.
- `HOWLSTORE_SCRIPT=steps.txt` (with `HOWLSTORE_QUIT_AFTER_MS` as the start delay) plays input into the window, one step per line: `wait MS`, `move X Y`, `click X Y`, `wheel X Y NOTCHES`, `touchpad X Y DX DY` (a trackpad step in pixels; `touchpad X Y 0 0` lifts the fingers), `type TEXT`, `key Return|Escape|Down|Up|Tab|Backspace`, `shot PATH`, `eval JS` (prints the result).
- Add `QT_FORCE_STDERR_LOGGING=1` to see QML warnings: without a terminal Qt writes them to the system journal. Keyboard steps need an active window; run the store inside `kwin_wayland --virtual --exit-with-session <script>` to get one.

## My projects

| Project | What it is |
| --- | --- |
| [WoofMusic](https://github.com/LaskyWolf/WoofMusic) | YouTube Music client for iPhone |
| [WoofMusic Desktop](https://github.com/LaskyWolf/WoofMusicDesktop) | YouTube Music client for Linux and Windows, the companion of WoofMusic |
| [WoofPlay](https://github.com/LaskyWolf/WoofPlay) | Video player for iPhone: YouTube, Twitch, your own files and torrents |
| [WoofPhoto](https://github.com/LaskyWolf/WoofPhoto) | iPhone client for your Immich photo server |
| [Flarestore](https://github.com/LaskyWolf/flarestore) | SideStore and AltStore source that installs and updates the Woof apps |
| **HowlStore** (this one) | Software store and system updater for Arch Linux, CachyOS, Fedora and Debian |
| [HowlPeek](https://github.com/LaskyWolf/howlpeek) | Quick file previews for KDE Plasma: select a file in Dolphin and press Space |
| [Yiff 'Em All](https://github.com/LaskyWolf/yiff-em-all) | Finds the pictures you saved on Telegram, Twitter and Bluesky on e621 and favorites them |
| [KDE Connect fork](https://github.com/LaskyWolf/kdeconnect-ios) | KDE Connect for iPhone, with media control, PC volume and screen lock |
| [Swiftgram fork](https://github.com/LaskyWolf/Telegram-iOS) | Unofficial Telegram client for iPhone, without ads and without Swiftgram's own server |

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).

## Sources and credits

Software and data:

- [Flathub](https://flathub.org) and [Flatpak](https://flatpak.org): Flatpak apps, their popularity and update checks.
- The Arch Linux and [CachyOS](https://cachyos.org) package repositories, through `pacman`; names, icons and screenshots of repository apps come from `archlinux-appstream-data`.
- [PackageKit](https://www.freedesktop.org/software/PackageKit/): system packages on Fedora and Debian. Their app catalogues come from Fedora's `appstream-data` and Debian's [DEP-11](https://wiki.debian.org/AppStream) files.
- The [AUR](https://aur.archlinux.org): package list and details; built in a clean chroot with `devtools`; [paru](https://github.com/Morganamilo/paru) finds updates.
- [pkgstats](https://pkgstats.archlinux.de): popularity of repository packages.
- [ODRS](https://odrs.gnome.org): app ratings.
- AppImage publishers: update information and release files, read through `api.github.com`.
- The GitHub releases of [HowlStore](https://github.com/LaskyWolf/howlstore/releases): updates of the store itself.
- DuckDuckGo: a short description for an installed app that no package database knows.

Update tools:

- [cachy-update](https://github.com/CachyOS/cachy-update) and [arch-update](https://github.com/Antiz96/arch-update): the model for System Update (news before upgrading, cache cleanup, service restarts, orphan packages, restart after a kernel update). HowlStore does not use their code or call them.
- `pacman-contrib` (`checkupdates`, `paccache`, `checkservices`) and `expac`.

News feeds: [Arch Linux](https://archlinux.org/news/), [CachyOS](https://cachyos.org/blog/), [Linux kernel](https://www.kernel.org), [KDE](https://kde.org/announcements/), [LWN.net](https://lwn.net), [9to5Linux](https://9to5linux.com), [Phoronix](https://www.phoronix.com), [GamingOnLinux](https://www.gamingonlinux.com), [OMG! Ubuntu](https://www.omgubuntu.co.uk), [Fedora Magazine](https://fedoramagazine.org), [Linuxiac](https://linuxiac.com), [It's FOSS](https://itsfoss.com), [Linux Mint](https://blog.linuxmint.com), [Blender](https://www.blender.org), [Krita](https://krita.org), [Godot](https://godotengine.org), [LibreOffice](https://blog.documentfoundation.org) and [Flathub](https://docs.flathub.org/blog).

Built with [Rust](https://www.rust-lang.org), [cxx-qt](https://github.com/KDAB/cxx-qt), [Qt 6](https://www.qt.io) Quick and the Plasma style for Qt Quick Controls, [AppStream](https://www.freedesktop.org/wiki/Distributions/AppStream/) data, Breeze icons and glyphs from [Lucide](https://lucide.dev).
