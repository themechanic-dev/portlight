#!/usr/bin/env bash
# Builds everything for Linux x64 into out/ and the Flutter bundle.
#   scripts/build.sh [release|dist]   (default: release)
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TOOLCHAINS="${PORTLIGHT_TOOLCHAINS:-$ROOT/../toolchains}"
PROFILE="${1:-release}"
# The oldest glibc the builds may need: 2.34 = Ubuntu 22.04 (2.35), Debian 12 (2.36), RHEL 9 (2.34).
MAX_GLIBC="2.34"

# shellcheck disable=SC1091
source "$TOOLCHAINS/env.sh"
# No folder of the build machine inside the programs (29/11/2026: the dependencies' paths under the toolchains
# folder were there, in their panic messages): the sources' and the crates' paths are written short.
export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }--remap-path-prefix=$CARGO_HOME=/cargo --remap-path-prefix=$ROOT=/portlight"
# The same for the crates' C code (libopus's asserts kept the toolchains folder in libpl_client.so and the agent,
# 30/11/2026): its __FILE__ and debug paths written short too.
PL_C_MAP="-ffile-prefix-map=$CARGO_HOME=/cargo -ffile-prefix-map=$ROOT=/portlight"
export CFLAGS="${CFLAGS:+$CFLAGS }$PL_C_MAP" CXXFLAGS="${CXXFLAGS:+$CXXFLAGS }$PL_C_MAP"

mkdir -p "$ROOT/out/lib" "$ROOT/out/bin"

echo "== Go: libpltsnet"
# Tailscale's version as the admin console shows it, as on Windows: from the build info it said
# "1.104.7-dev20261130-dirty" (03/12/2026).
TS_VERSION=$(sed -n 's/^require tailscale\.com v\([^ ]*\).*/\1/p' "$ROOT/go/pltsnet/go.mod")
[ -n "$TS_VERSION" ] || { echo "tailscale.com version not found in go.mod" >&2; exit 1; }
TS_STAMP="-X tailscale.com/version.longStamp=$TS_VERSION -X tailscale.com/version.shortStamp=$TS_VERSION"
(cd "$ROOT/go/pltsnet" && CGO_ENABLED=1 go build -trimpath -buildmode=c-shared -ldflags="-s -w $TS_STAMP" \
  -o "$ROOT/out/lib/libpltsnet.so" .)
rm -f "$ROOT/out/lib/libpltsnet.h"

echo "== Rust: workspace ($PROFILE)"
# Programs are put in place by a rename: an agent running from out/bin keeps its own program file.
# The app's library and the agent are built one at a time: built together, Cargo gives both the same
# features, and the agent's TLS (aws-lc through ironrdp-server) would be linked into the app's library
# too, needing glibc 2.38 (19/11/2026).
(cd "$ROOT" && cargo test -q --workspace \
  && cargo build -q -p pl-client --lib --bin portlight-mcp --profile "$PROFILE" \
  && cp "target/$PROFILE/libpl_client.so" out/lib/ \
  && cp "target/$PROFILE/portlight-mcp" out/bin/ \
  && cargo build -q -p pl-agent --profile "$PROFILE" \
  && cp "target/$PROFILE/pl-agent" out/bin/portlight-agent.new && mv -f out/bin/portlight-agent.new out/bin/portlight-agent \
  && cargo build -q -p pl-update --bin portlight-update --profile "$PROFILE" \
  && cp "target/$PROFILE/portlight-update" out/bin/)

echo "== Flutter: Linux app"
# Linux only: Flutter from master, pinned to the fix of the Wayland freeze on resizing (flutter#196945, not in
# any release yet), until a stable release has it (his choice, 26/11/2026). Windows and Android stay on the
# stable one; its pubspec.lock and package state are put back afterwards.
FLUTTER_LINUX="${PORTLIGHT_FLUTTER_LINUX:-$TOOLCHAINS/flutter-master/bin/flutter}"
[ -x "$FLUTTER_LINUX" ] || FLUTTER_LINUX=flutter
echo "   with $("$FLUTTER_LINUX" --version 2>/dev/null | head -1)"
cp "$ROOT/app/pubspec.lock" "$ROOT/app/pubspec.lock.stable"
# The app's own version is the workspace's (the pubspec says 1.0.0+1), its build number as Android's.
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
IFS=. read -r V_MAJOR V_MINOR V_PATCH <<<"$VERSION"
CODE=$(( ${V_MAJOR:-0} * 1000000 + ${V_MINOR:-0} * 1000 + ${V_PATCH%%[!0-9]*} ))
if ! (cd "$ROOT/app" && "$FLUTTER_LINUX" build linux --release --build-name "$VERSION" --build-number "$CODE"); then
  mv -f "$ROOT/app/pubspec.lock.stable" "$ROOT/app/pubspec.lock"
  (cd "$ROOT/app" && flutter pub get >/dev/null)
  exit 1
fi
mv -f "$ROOT/app/pubspec.lock.stable" "$ROOT/app/pubspec.lock"
(cd "$ROOT/app" && flutter pub get >/dev/null)

echo "== OpenGL: the test of the window's texture unit (ΓΝΩΣΤΑ-BUG 04/12/2026), run in a test VM: out/bin/pl-gl-test"
# Built here, run there (OpenGL through Mesa, no window): never on the desktop.
g++ -std=c++17 -O1 -Wall -Werror $PL_C_MAP -I"$ROOT/app/linux/runner" "$ROOT/app/linux/runner/pl_gl.cc" \
  "$ROOT/app/linux/runner/pl_gl_test.cc" $(pkg-config --cflags --libs epoxy) -o "$ROOT/out/bin/pl-gl-test"

echo "== glibc: weak symbols newer than $MAX_GLIBC lose their version (no loader warning on older systems)"
python3 -I "$ROOT/scripts/glibc-weak-unversion.py" "$MAX_GLIBC" "$ROOT/out/bin/portlight-agent" "$ROOT/out/lib/"*.so \
  "$ROOT/app/build/linux/x64/release/bundle/portlight" "$ROOT/app/build/linux/x64/release/bundle/portlight-mcp" \
  "$ROOT/app/build/linux/x64/release/bundle/portlight-update" "$ROOT/app/build/linux/x64/release/bundle/lib/"*.so

echo "== glibc: nothing may need more than $MAX_GLIBC (Ubuntu 22.04, Debian 12)"
"$ROOT/scripts/check-glibc.sh" "$MAX_GLIBC" "$ROOT/out/bin/portlight-agent" "$ROOT/out/lib/"*.so \
  "$ROOT/app/build/linux/x64/release/bundle/portlight" "$ROOT/app/build/linux/x64/release/bundle/portlight-mcp" \
  "$ROOT/app/build/linux/x64/release/bundle/portlight-update" "$ROOT/app/build/linux/x64/release/bundle/lib/"*.so

echo "== symbols: all there on Ubuntu 22.04 (GLib, GTK, … not only glibc)"
"$ROOT/scripts/check-symbols.sh" "$ROOT/packaging/linux/ubuntu-22.04-symbols.txt" "$ROOT/out/bin/portlight-agent" \
  "$ROOT/app/build/linux/x64/release/bundle/portlight" "$ROOT/app/build/linux/x64/release/bundle/portlight-mcp" \
  "$ROOT/app/build/linux/x64/release/bundle/portlight-update" "$ROOT/app/build/linux/x64/release/bundle/lib/libpl_client.so" "$ROOT/app/build/linux/x64/release/bundle/lib/libpltsnet.so"

echo "== done"
ls -la "$ROOT/out/lib" "$ROOT/out/bin"
echo "app bundle: $ROOT/app/build/linux/x64/release/bundle"
