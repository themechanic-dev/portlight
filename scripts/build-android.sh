#!/usr/bin/env bash
# Builds Portlight for Android (arm64) into out/android: libpltsnet.so (Go, cgo with the NDK), libpl_client.so
# (Rust) and the app (Flutter) as a signed APK (our own key in ~/.android-keys, M10, 20/11/2026).
#   scripts/build-android.sh [release|dist]   (default: release)
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TOOLCHAINS="${PORTLIGHT_TOOLCHAINS:-$ROOT/../toolchains}"
PROFILE="${1:-release}"
# Native code for API 26 and later: it runs on the app's minSdk (28, Android 9) and after.
API=26
# Our release key's certificate (SHA-256): every release APK must carry it, or it would not install over Portlight
# (ΓΝΩΣΤΑ-BUG 27/11/2026). PL_DEBUG_SIGNED=1: a test build with the debug key, on purpose.
RELEASE_CERT="2ed365a41da75291d6f2dca3e1faaec597c0dab014f5bea7215f0eb796bea52b"
KEYS="${PL_REAL_HOME:-$HOME}/.android-keys/portlight-keystore.properties"
if [ "${PL_DEBUG_SIGNED:-}" != 1 ] && [ ! -f "$KEYS" ]; then
  echo "no release key ($KEYS): a release needs it; a test build only: PL_DEBUG_SIGNED=1" >&2
  exit 1
fi
# shellcheck disable=SC1091
source "$TOOLCHAINS/env.sh"
# No folder of the build machine inside the programs (29/11/2026: the dependencies' paths under the toolchains
# folder were there, in their panic messages): the sources' and the crates' paths are written short.
export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }--remap-path-prefix=$CARGO_HOME=/cargo --remap-path-prefix=$ROOT=/portlight"
# The same for the crates' C code (libopus's asserts kept the toolchains folder in libpl_client.so and the agent,
# 30/11/2026): its __FILE__ and debug paths written short too.
PL_C_MAP="-ffile-prefix-map=$CARGO_HOME=/cargo -ffile-prefix-map=$ROOT=/portlight"
export CFLAGS="${CFLAGS:+$CFLAGS }$PL_C_MAP" CXXFLAGS="${CXXFLAGS:+$CXXFLAGS }$PL_C_MAP"
NDKBIN="$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/bin"
CC_ARM64="$NDKBIN/aarch64-linux-android$API-clang"
JNI="$ROOT/app/android/app/src/main/jniLibs/arm64-v8a"
mkdir -p "$JNI" "$ROOT/out/android"

echo "== Go: libpltsnet (android/arm64)"
# Tailscale's version as the admin console shows it, as on Windows (03/12/2026: "…-dirty" from the build info).
TS_VERSION=$(sed -n 's/^require tailscale\.com v\([^ ]*\).*/\1/p' "$ROOT/go/pltsnet/go.mod")
[ -n "$TS_VERSION" ] || { echo "tailscale.com version not found in go.mod" >&2; exit 1; }
TS_STAMP="-X tailscale.com/version.longStamp=$TS_VERSION -X tailscale.com/version.shortStamp=$TS_VERSION"
(cd "$ROOT/go/pltsnet" && CGO_ENABLED=1 GOOS=android GOARCH=arm64 CC="$CC_ARM64" \
  go build -trimpath -buildmode=c-shared -ldflags="-s -w $TS_STAMP" -o "$JNI/libpltsnet.so" .)
rm -f "$JNI/libpltsnet.h"

echo "== Rust: libpl_client (aarch64-linux-android, $PROFILE)"
# CMake (libopus) finds the NDK by ANDROID_NDK; the cc crate and the linker get the NDK's clang.
export ANDROID_NDK="$ANDROID_NDK_HOME" ANDROID_NDK_ROOT="$ANDROID_NDK_HOME"
export CC_aarch64_linux_android="$CC_ARM64" CXX_aarch64_linux_android="$CC_ARM64++" \
  AR_aarch64_linux_android="$NDKBIN/llvm-ar" CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$CC_ARM64"
(cd "$ROOT" && cargo build -q -p pl-client --lib --profile "$PROFILE" --target aarch64-linux-android --target-dir target-android)
"$NDKBIN/llvm-strip" -o "$JNI/libpl_client.so" "$ROOT/target-android/aarch64-linux-android/$PROFILE/libpl_client.so"
# OpenH264 is C++: its runtime goes along (stripped: 9 MB with its debug data).
"$NDKBIN/llvm-strip" -o "$JNI/libc++_shared.so" \
  "$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/linux-x86_64/sysroot/usr/lib/aarch64-linux-android/libc++_shared.so"

echo "== Flutter: Android app (APK)"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
# Android's version code from the version (Phase 3, updates): it must grow with every version, or Android refuses
# the update. MAJOR*1000000 + MINOR*1000 + PATCH: 0.1.0 → 1000, 0.1.1 → 1001, 1.0.0 → 1000000.
IFS=. read -r V_MAJOR V_MINOR V_PATCH <<<"$VERSION"
CODE=$(( ${V_MAJOR:-0} * 1000000 + ${V_MINOR:-0} * 1000 + ${V_PATCH%%[!0-9]*} ))
(cd "$ROOT/app" && flutter build apk --release --target-platform android-arm64 --build-name "$VERSION" --build-number "$CODE")
APK="$ROOT/app/build/app/outputs/flutter-apk/app-release.apk"
APKSIGNER="$(ls -d "$ANDROID_HOME"/build-tools/*/apksigner | sort -V | tail -1)"
CERT="$("$APKSIGNER" verify --print-certs "$APK" | sed -n 's/^Signer #1 certificate SHA-256 digest: //p')"
if [ "$CERT" = "$RELEASE_CERT" ]; then
  echo "   signed with our release key"
elif [ "${PL_DEBUG_SIGNED:-}" = 1 ]; then
  echo "   signed with the DEBUG key (PL_DEBUG_SIGNED=1): a test build, never for release"
else
  echo "the APK is not signed with our release key ($CERT)" >&2
  exit 1
fi
cp "$APK" "$ROOT/out/android/Portlight-$VERSION.apk"

echo "== done"
ls -la "$JNI" "$ROOT/out/android"
