#!/usr/bin/env bash
# Portlight's snap for the Snap Store (28/11/2026), from the app's .deb (scripts/package-deb.sh first):
#   out/snap/portlight_<version>_amd64.snap
# Runs where snapcraft is (an Ubuntu 26.04 test machine: `snap install snapcraft --classic`), never on the
# desktop that builds. --no-claude-apps: without the claude-config permission (the Store's review may refuse
# it); Settings → Claude then shows the bridge's command for adding Portlight to Claude by hand.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
DEB="$ROOT/out/deb/portlight_${VERSION}_amd64.deb"
WORK="$ROOT/out/snap-work"
OUT="$ROOT/out/snap"
CLAUDE=yes
for a in "$@"; do
  case "$a" in
    --no-claude-apps) CLAUDE=no ;;
    *) echo "usage: $0 [--no-claude-apps]" >&2; exit 2 ;;
  esac
done
[ -f "$DEB" ] || { echo "missing $DEB: run scripts/package-deb.sh first" >&2; exit 1; }
command -v snapcraft >/dev/null || { echo "snapcraft is not here: snap install snapcraft --classic" >&2; exit 1; }

rm -rf "$WORK"
mkdir -p "$WORK/snap" "$OUT"
cp "$DEB" "$WORK/"
cp "$ROOT/packaging/linux/icons/512.png" "$WORK/portlight.png"
sed "s/@VERSION@/$VERSION/g" "$ROOT/packaging/snap/snapcraft.yaml" > "$WORK/snap/snapcraft.yaml"
if [ "$CLAUDE" = no ]; then
  # The plug, its lines, and its name in the app's plugs.
  python3 -I - "$WORK/snap/snapcraft.yaml" <<'PY'
import re, sys
p = sys.argv[1]
t = open(p, encoding="utf-8").read()
t = re.sub(r"\nplugs:\n(?:  .*\n|\n(?=  ))+", "\n", t, count=1)
t = t.replace(", claude-config]", "]")
assert not any("claude-config" in l for l in t.splitlines() if not l.lstrip().startswith("#")), "claude-config left"
open(p, "w", encoding="utf-8").write(t)
PY
fi
cd "$WORK"
snapcraft pack --destructive-mode --verbosity=brief
SUFFIX=""; [ "$CLAUDE" = no ] && SUFFIX="-no-claude-apps"
mv "portlight_${VERSION}_amd64.snap" "$OUT/portlight_${VERSION}_amd64${SUFFIX}.snap"
echo "  $OUT/portlight_${VERSION}_amd64${SUFFIX}.snap ($(du -h "$OUT/portlight_${VERSION}_amd64${SUFFIX}.snap" | cut -f1))"
