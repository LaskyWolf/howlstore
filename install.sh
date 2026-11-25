#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# HowlStore installer for Arch Linux and CachyOS, Fedora, and Debian 13 or newer.
#
#   Install or update:  curl -fsSL https://raw.githubusercontent.com/LaskyWolf/howlstore/main/install.sh | bash
#   Uninstall:          curl -fsSL https://raw.githubusercontent.com/LaskyWolf/howlstore/main/install.sh | bash -s -- --uninstall
#
# On Arch it builds a normal pacman package (howlstore) from the source; on Fedora and Debian it downloads the package
# built for the latest release. The system's package manager installs it, so it can update and remove it too.
# It asks for your password through sudo, and the package manager asks you to confirm before it installs anything.
set -euo pipefail

REPO="${HOWLSTORE_REPO:-https://github.com/LaskyWolf/howlstore}"
REF="${HOWLSTORE_REF:-main}"
SOURCE="${HOWLSTORE_SOURCE:-}"  # a local checkout instead of downloading (for testing)
YES="${HOWLSTORE_ASSUME_YES:-}"  # 1 answers the package manager's questions
PACKAGE="${HOWLSTORE_PACKAGE:-}"  # a local .rpm or .deb instead of downloading (for testing)

say() { printf '\033[1m==> %s\033[0m\n' "$*"; }
fail() { printf '\033[31mError: %s\033[0m\n' "$*" >&2; exit 1; }
# A pipe has no keyboard: pacman and makepkg read their questions from the terminal instead
ask_from_tty() { if [ -z "$YES" ] && [ -r /dev/tty ]; then "$@" </dev/tty; else "$@"; fi; }

[ "$(id -u)" -ne 0 ] || fail "run this as your normal user, not as root. makepkg refuses to build as root; sudo is used where it is needed."
[ -r /etc/os-release ] || fail "can't tell which Linux distribution this is (/etc/os-release is missing)."
. /etc/os-release
case " $ID ${ID_LIKE:-} " in
*" arch "*|*" cachyos "*) family=arch ;;
*" fedora "*) family=rpm ;;
*" debian "*|*" ubuntu "*) family=deb ;;
*) fail "HowlStore runs on Arch Linux, Fedora, Debian and the distributions based on them. This is: ${PRETTY_NAME:-$ID}." ;;
esac

# The tray icon starts by itself at every login; this starts it now. KRunner and web pages offer "Install this app" as an
# appstream: link, and Flathub gives .flatpakref files; this makes the store the program that opens them.
finish() {
    local handler=io.github.laskywolf.HowlStore.desktop type
    for type in x-scheme-handler/appstream application/vnd.flatpak.ref application/vnd.flatpak; do
        if gio mime "$type" "$handler" >/dev/null 2>&1 || xdg-mime default "$handler" "$type" >/dev/null 2>&1; then
            say "$type now opens in HowlStore"
        else
            echo "Could not set HowlStore as the handler of $type. Run: gio mime $type $handler"
        fi
    done
    (setsid howl-store --tray >/dev/null 2>&1 &) && say "HowlStore is in the system tray: it shows when updates are available"
    say "Installed HowlStore. Open it from the application menu, or run: howl-store"
    echo
    echo "Update: run the same command again, or use System Update in HowlStore."
    echo "Uninstall: add  -s -- --uninstall  after \"bash\" in the command."
}

if [ "$family" != arch ]; then
    manager=$([ "$family" = rpm ] && echo dnf || echo apt)
    if [ "${1:-}" = "--uninstall" ]; then
        say "Removing howlstore"
        ask_from_tty sudo "$manager" remove ${YES:+-y} howlstore
        say "Removed. Settings and caches stay in ~/.config/HowlStore, ~/.local/share/HowlStore and ~/.cache/HowlStore."
        exit 0
    fi
    work=$(mktemp -d)
    trap 'rm -rf "$work"' EXIT
    name=$([ "$family" = rpm ] && echo howlstore-x86_64.rpm || echo howlstore-amd64.deb)
    if [ -n "$PACKAGE" ]; then
        say "Using the local package $PACKAGE"
        cp "$PACKAGE" "$work/$name"
    else
        say "Downloading the latest HowlStore package for ${PRETTY_NAME:-$ID}"
        curl -fsSL -o "$work/$name" "$REPO/releases/latest/download/$name" && curl -fsSL -o "$work/$name.sha256" "$REPO/releases/latest/download/$name.sha256" \
            || fail "the latest release has no $name yet. Fedora and Debian packages are published from HowlStore 2.1.0 on; see $REPO/releases"
        (cd "$work" && sha256sum -c --status "$name.sha256") || fail "the download of $name is damaged (its checksum does not match). Try again."
    fi
    # The package manager installs the dependencies too; a path (with a /) tells apt this is a file, not a package name
    say "Installing howlstore with $manager"
    ask_from_tty sudo "$manager" install ${YES:+-y} "$work/$name"
    finish
    echo "Flatpak apps need flatpak: install it with $manager if you want them."
    exit 0
fi

if [ "${1:-}" = "--uninstall" ]; then
    say "Removing howlstore"
    ask_from_tty sudo pacman -Rns ${YES:+--noconfirm} $(pacman -Qq howlstore woofstore 2>/dev/null)
    say "Removed. Settings and caches stay in ~/.config/HowlStore, ~/.local/share/HowlStore and ~/.cache/HowlStore."
    exit 0
fi

# 1. Tools to build the package
say "Installing the build tools with pacman: base-devel"
ask_from_tty sudo pacman -S --needed ${YES:+--noconfirm} base-devel

# 2. The source
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
if [ -n "$SOURCE" ]; then
    say "Using the local source in $SOURCE"
    tar -C "$SOURCE" --exclude=./target --exclude=./src --exclude=./pkg --exclude=./.git -cf - . | tar -C "$work" -xf -
else
    say "Downloading HowlStore ($REF)"
    curl -fsSL "$REPO/archive/$REF.tar.gz" | tar -xz -C "$work" --strip-components=1
fi
[ -f "$work/PKGBUILD" ] || fail "the download has no PKGBUILD. Check HOWLSTORE_REPO and HOWLSTORE_REF."

# 3. Build and install the package; makepkg installs the runtime dependencies listed in the PKGBUILD
say "Building and installing howlstore (Rust compiles for a few minutes)"
cd "$work"
ask_from_tty makepkg -s ${YES:+--noconfirm}
# The PKGBUILD also builds woofstore for old WoofStore updaters; this installs howlstore, which replaces it (--ask 4 says yes)
ask_from_tty sudo pacman -U --ask 4 ${YES:+--noconfirm} howlstore-[0-9]*.pkg.tar.*

finish
echo "Flatpak apps need flatpak, AUR packages need paru (and devtools for clean-chroot builds): install the ones you want with pacman."
