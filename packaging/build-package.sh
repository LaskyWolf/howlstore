#!/bin/bash
# Packages a compiled store for Fedora or Debian:
#   packaging/build-package.sh rpm|deb BINARY OUTPUT_DIR
# Writes howlstore-x86_64.rpm or howlstore-amd64.deb, the names the store's self-update downloads (release_package in
# howlstore-core/src/updates.rs). Run it on the system the binary was built on: the package depends on that system's Qt.
# Needs rpm-build for rpm; dpkg-dev for deb.
set -euo pipefail
format=$1
binary=$(realpath "$2")
out=$(realpath "$3")
src=$(cd "$(dirname "$0")/.." && pwd)
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$src/Cargo.toml" | head -1)
summary="Software store and system updater: Flathub, system packages and AppImages"
description="HowlStore installs and updates apps from Flathub, the system repositories and AppImages, and runs the whole
system update in one go. Package operations go through PackageKit."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

case $format in
rpm)
    # The libraries come from the binary (rpmbuild reads them); the QML modules and programs are listed here
    cat > "$work/howlstore.spec" <<EOF
Name: howlstore
Version: $version
Release: 1
Summary: $summary
License: GPL-3.0-or-later
URL: https://github.com/LaskyWolf/howlstore
Requires: qt6-qtdeclarative qt6-qtimageformats kf6-qqc2-desktop-style breeze-icon-theme libnotify polkit PackageKit appstream-data curl
Recommends: flatpak
%global debug_package %{nil}
%global __brp_strip %{nil}
%global source_date_epoch_from_changelog 0

%description
$description

%install
"$src/packaging/install-files.sh" %{buildroot} "$binary"
install -Dm644 "$src/LICENSE" %{buildroot}/usr/share/licenses/howlstore/LICENSE

%files
/usr/bin/howl-store
/usr/lib/howlstore
/usr/share/howlstore
/usr/share/polkit-1/actions/io.github.laskywolf.howlstore.policy
/usr/share/applications/io.github.laskywolf.HowlStore.desktop
/usr/share/icons/hicolor/scalable/apps/io.github.laskywolf.HowlStore.svg
/usr/share/icons/hicolor/symbolic/apps/io.github.laskywolf.HowlStore-symbolic.svg
/usr/share/licenses/howlstore
%config(noreplace) /etc/xdg/autostart/io.github.laskywolf.HowlStore.Tray.desktop
EOF
    rpmbuild -bb --quiet --define "_topdir $work" "$work/howlstore.spec"
    cp "$work"/RPMS/x86_64/howlstore-"$version"-*.rpm "$out/howlstore-x86_64.rpm"
    ;;
deb)
    root="$work/root"
    "$src/packaging/install-files.sh" "$root" "$binary"
    install -Dm644 "$src/LICENSE" "$root/usr/share/doc/howlstore/copyright"
    # apt skips the catalogue's icons by default, and the icon addresses in Debian's catalogue go stale after release:
    # this makes apt update download them to /var/lib/swcatalog/icons
    mkdir -p "$root/etc/apt/apt.conf.d"
    printf '%s\n' 'Acquire::IndexTargets::deb::DEP-11-icons::DefaultEnabled "true";' \
        'Acquire::IndexTargets::deb::DEP-11-icons-large::DefaultEnabled "true";' > "$root/etc/apt/apt.conf.d/60howlstore-icons"
    # dpkg-shlibdeps turns the binary's libraries into package names; it wants a debian/control beside it
    mkdir -p "$work/debian" "$root/DEBIAN"
    printf 'Source: howlstore\n\nPackage: howlstore\nArchitecture: amd64\n' > "$work/debian/control"
    libs=$(cd "$work" && dpkg-shlibdeps -O "$root/usr/bin/howl-store" | sed 's/^shlibs:Depends=//')
    qml="qml6-module-qtquick, qml6-module-qtquick-controls, qml6-module-qtquick-layouts, qml6-module-qtquick-shapes,
 qml6-module-qtquick-dialogs, qml6-module-qtquick-effects, qml6-module-qtquick-window, qml6-module-qtcore,
 qml6-module-qtqml-workerscript, qml6-module-qtquick-templates, qml6-module-org-kde-desktop, qt6-image-formats-plugins"
    cat > "$root/DEBIAN/control" <<EOF
Package: howlstore
Version: $version
Architecture: amd64
Maintainer: LaskyWolf <laskywolf@users.noreply.github.com>
Section: admin
Priority: optional
Homepage: https://github.com/LaskyWolf/howlstore
Depends: $libs, $qml, breeze-icon-theme, libnotify-bin, pkexec, packagekit, packagekit-tools, appstream, curl
Recommends: flatpak
Description: $summary
$(echo "$description" | sed 's/^/ /')
EOF
    printf '%s\n' /etc/xdg/autostart/io.github.laskywolf.HowlStore.Tray.desktop /etc/apt/apt.conf.d/60howlstore-icons > "$root/DEBIAN/conffiles"
    dpkg-deb --root-owner-group --build "$root" "$out/howlstore-amd64.deb" >/dev/null
    ;;
*)
    echo "build-package.sh: the format is rpm or deb" >&2
    exit 2
    ;;
esac
echo "Built $out/howlstore-$([ "$format" = rpm ] && echo x86_64.rpm || echo amd64.deb) ($version)"
