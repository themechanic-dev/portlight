#!/usr/bin/env bash
# The two Debian/Ubuntu packages, from what scripts/build.sh built (run that first):
#   out/deb/portlight_<version>_amd64.deb         the app: /opt/portlight, "portlight" on the PATH, menu entry
#   out/deb/portlight-agent_<version>_amd64.deb   the agent: a system service (root), Tailscale built in
# Nothing is installed here: dpkg-deb only packs folders.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
LINUX="$ROOT/packaging/linux"
BUNDLE="$ROOT/app/build/linux/x64/release/bundle"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
OUT="$ROOT/out/deb"
WORK="$ROOT/out/deb-work"
MAINTAINER="the mechanic <support@themechanic.store>"
APP_ID="store.themechanic.Portlight"
# glibc 2.34 at the least (scripts/check-glibc.sh keeps the builds there).
BASE_DEPENDS="libc6 (>= 2.34), libgcc-s1, libstdc++6"

for f in "$ROOT/out/bin/portlight-agent" "$ROOT/out/lib/libpltsnet.so" "$BUNDLE/portlight" \
         "$BUNDLE/lib/libpl_client.so" "$BUNDLE/lib/libpltsnet.so"; do
  [ -f "$f" ] || { echo "missing $f: run scripts/build.sh first" >&2; exit 1; }
done

rm -rf "$WORK"
mkdir -p "$OUT"

installed_size() { du -sk --exclude=DEBIAN "$1" | cut -f1; }

pack() {  # pack DIR NAME
  find "$1" -type d -exec chmod 0755 {} +
  dpkg-deb --root-owner-group -Zxz --build "$1" "$OUT/${2}_${VERSION}_amd64.deb" >/dev/null
  echo "  $OUT/${2}_${VERSION}_amd64.deb ($(du -h "$OUT/${2}_${VERSION}_amd64.deb" | cut -f1))"
}

# --- the agent -------------------------------------------------------------------------------------------
A="$WORK/agent"
install -D -m 0755 "$ROOT/out/bin/portlight-agent" "$A/usr/bin/portlight-agent"
install -D -m 0644 "$ROOT/out/lib/libpltsnet.so" "$A/usr/lib/portlight/libpltsnet.so"
install -D -m 0644 "$LINUX/portlight-agent.service" "$A/usr/lib/systemd/system/portlight-agent.service"
mkdir -p "$A/DEBIAN"
cat > "$A/DEBIAN/control" <<CONTROL
Package: portlight-agent
Version: $VERSION
Architecture: amd64
Maintainer: $MAINTAINER
Installed-Size: $(installed_size "$A")
Depends: $BASE_DEPENDS, systemd
Recommends: libegl1
Section: net
Priority: optional
Description: Portlight agent: reach this computer from the Portlight app
 Runs as a system service. It joins your tailnet (Tailscale is built in) and
 lets the Portlight app on your other devices see this computer's screens and
 use its mouse, keyboard and clipboard, also at the lock and login screens.
 It accepts connections only from inside your tailnet, and keeps itself up to
 date (a new version goes in when no one is connected).
CONTROL
install -m 0755 "$LINUX/agent-postinst" "$A/DEBIAN/postinst"
install -m 0755 "$LINUX/agent-prerm" "$A/DEBIAN/prerm"
install -m 0755 "$LINUX/agent-postrm" "$A/DEBIAN/postrm"

# --- the app ---------------------------------------------------------------------------------------------
P="$WORK/app"
mkdir -p "$P/opt" "$P/usr/bin"
cp -a "$BUNDLE" "$P/opt/portlight"
find "$P/opt/portlight" -type f ! -name portlight ! -name portlight-mcp ! -name portlight-update -exec chmod 0644 {} +
chmod 0755 "$P/opt/portlight/portlight"
[ -x "$BUNDLE/portlight-mcp" ] || { echo "the bundle has no portlight-mcp (scripts/build.sh)"; exit 1; }
chmod 0755 "$P/opt/portlight/portlight-mcp"
# The updater (Phase 3, his choice 21/11/2026: «Μόνες τους»): a systemd timer runs it every 15 minutes.
[ -x "$BUNDLE/portlight-update" ] || { echo "the bundle has no portlight-update (scripts/build.sh)"; exit 1; }
chmod 0755 "$P/opt/portlight/portlight-update"
install -D -m 0644 "$LINUX/portlight-update.service" "$P/usr/lib/systemd/system/portlight-update.service"
install -D -m 0644 "$LINUX/portlight-update.timer" "$P/usr/lib/systemd/system/portlight-update.timer"
ln -s /opt/portlight/portlight "$P/usr/bin/portlight"
install -D -m 0644 "$LINUX/$APP_ID.desktop" "$P/usr/share/applications/$APP_ID.desktop"
for png in "$LINUX"/icons/*.png; do
  [ -e "$png" ] || continue
  size="$(basename "$png" .png)"  # icons/256.png → 256x256
  install -D -m 0644 "$png" "$P/usr/share/icons/hicolor/${size}x${size}/apps/$APP_ID.png"
done
mkdir -p "$P/DEBIAN"
cat > "$P/DEBIAN/control" <<CONTROL
Package: portlight
Version: $VERSION
Architecture: amd64
Maintainer: $MAINTAINER
Installed-Size: $(installed_size "$P")
Depends: $BASE_DEPENDS, libgtk-3-0t64 | libgtk-3-0, libepoxy0, systemd
Recommends: xdg-utils
Section: net
Priority: optional
Description: Portlight: remote desktop with Tailscale built in
 See and use your computers from anywhere: every screen, the mouse, the
 keyboard and the clipboard. Tailscale is built in, so there is no server to
 run and no ports to open. The computers you reach run the Portlight agent.
 New versions go in by themselves while the app is closed.
CONTROL
# The updater's timer (dpkg's own triggers, hicolor and desktop-file-utils, refresh the menu and icons).
install -m 0755 "$LINUX/app-postinst" "$P/DEBIAN/postinst"
install -m 0755 "$LINUX/app-prerm" "$P/DEBIAN/prerm"
install -m 0755 "$LINUX/app-postrm" "$P/DEBIAN/postrm"

echo "== packages $VERSION"
pack "$A" portlight-agent
pack "$P" portlight
rm -rf "$WORK"
