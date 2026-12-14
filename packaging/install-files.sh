#!/bin/sh
# Lays out HowlStore's files below DESTDIR, the same for the pacman, rpm and deb packages:
#   packaging/install-files.sh DESTDIR BINARY
# howlstore-keeper must sit next to BINARY (cargo build -p howlstore-app -p howlstore-system puts it there).
# Each package adds its own license file.
set -eu
dest=$1
binary=$2
src=$(cd "$(dirname "$0")/.." && pwd)

install -Dm755 "$binary" "$dest/usr/bin/howl-store"
# The steps that need root, and the polkit actions that give their password dialog HowlStore's messages
install -Dm755 "$src/packaging/howlstore-root" "$dest/usr/lib/howlstore/howlstore-root"
# The root helper that stays for 10 minutes after one password (howlstore-root serve)
install -Dm755 "$(dirname "$binary")/howlstore-keeper" "$dest/usr/lib/howlstore/howlstore-keeper"
# The pkexec of the store's jobs while the keeper is in use: their PATH starts with this root-owned folder
install -d "$dest/usr/lib/howlstore/bin"
printf '#!/bin/sh\nexec /usr/bin/howl-store --root-client "$@"\n' > "$dest/usr/lib/howlstore/bin/pkexec"
chmod 755 "$dest/usr/lib/howlstore/bin/pkexec"
install -Dm644 "$src/packaging/io.github.laskywolf.howlstore.policy" "$dest/usr/share/polkit-1/actions/io.github.laskywolf.howlstore.policy"
# The tray icon that checks for updates, started at login; turn it off in System Settings > Autostart
install -Dm644 "$src/packaging/io.github.laskywolf.HowlStore.Tray.desktop" "$dest/etc/xdg/autostart/io.github.laskywolf.HowlStore.Tray.desktop"
install -Dm644 "$src/packaging/io.github.laskywolf.HowlStore.desktop" "$dest/usr/share/applications/io.github.laskywolf.HowlStore.desktop"
install -Dm644 "$src/icons/io.github.laskywolf.HowlStore.svg" "$dest/usr/share/icons/hicolor/scalable/apps/io.github.laskywolf.HowlStore.svg"
install -Dm644 "$src/icons/io.github.laskywolf.HowlStore-symbolic.svg" "$dest/usr/share/icons/hicolor/symbolic/apps/io.github.laskywolf.HowlStore-symbolic.svg"
install -d "$dest/usr/share/howlstore"
cp -r "$src/metadata" "$dest/usr/share/howlstore/metadata"
