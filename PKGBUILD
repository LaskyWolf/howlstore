# Builds HowlStore from the folder this file is in: makepkg -s, then pacman -U the howlstore file.
# It also builds woofstore, the same files under the store's old package name: WoofStore's updater installs the
# woofstore-*.pkg.tar.* file it builds, and HowlStore then swaps that package for howlstore on its own.
pkgbase=howlstore
pkgname=(howlstore woofstore)
pkgver=2.1.3
pkgrel=1
pkgdesc="Software store and system updater for CachyOS and Arch: Flathub, pacman repositories, AUR and AppImages"
arch=(x86_64)
url="https://github.com/LaskyWolf/howlstore"
license=(GPL-3.0-or-later)
depends=(qt6-base qt6-declarative qt6-imageformats qqc2-desktop-style libnotify polkit polkit-qt6 pacman-contrib expac git diffutils breeze-icons archlinux-appstream-data)
makedepends=(cargo)
optdepends=(
  'flatpak: Flathub apps and their updates'
  'paru: AUR packages and their updates'
  'devtools: build AUR packages in a clean chroot'
  'kdialog: password prompts for sudo (zenity works too)'
)
options=(!lto !debug)

build() {
  cd "$startdir"
  export CARGO_TARGET_DIR="$srcdir/target"
  cargo build --release --locked -p howlstore-app -p howlstore-system
}

_files() {
  "$startdir/packaging/install-files.sh" "$pkgdir" "$srcdir/target/release/howl-store"
  install -Dm644 "$startdir/LICENSE" "$pkgdir/usr/share/licenses/$pkgname/LICENSE"
}

package_howlstore() {
  conflicts=(woofstore)
  replaces=(woofstore)
  _files
}

package_woofstore() {
  pkgdesc="WoofStore is now HowlStore: this package brings existing installs over and is replaced by howlstore"
  conflicts=(howlstore)
  _files
  # WoofStore restarts itself from this path after its update
  ln -s howl-store "$pkgdir/usr/bin/woof-store"
}
