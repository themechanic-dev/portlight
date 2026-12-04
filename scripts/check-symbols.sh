#!/usr/bin/env bash
# Every symbol our own files take from the system must exist on the oldest system we install on.
#   scripts/check-symbols.sh LIST FILE...
# LIST: the symbols that system's libraries offer (packaging/linux/ubuntu-22.04-symbols.txt, taken on a clean
# Ubuntu 22.04 with `nm -D --defined-only`, 19/11/2026). Symbols our own bundled libraries define count as
# there. Weak symbols do not count (used only when present). Catches what check-glibc.sh cannot: a GLib or
# GTK function newer than the system's (19/11/2026: g_once_init_enter_pointer, GLib 2.80, stopped the app on
# Ubuntu 22.04).
set -euo pipefail
export LC_ALL=C  # sort and comm must agree on the order
LIST="$1"; shift
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUNDLE_LIB="$ROOT/app/build/linux/x64/release/bundle/lib"
known="$(mktemp)"
trap 'rm -f "$known"' EXIT
{
  cat "$LIST"
  for so in "$BUNDLE_LIB"/*.so; do nm -D --defined-only "$so" 2>/dev/null | awk '{print $3}' | sed 's/@.*//'; done
} | sort -u > "$known"
bad=0
for f in "$@"; do
  missing=$(nm -D --undefined-only "$f" | awk '$1 != "w" && $1 != "v" {print $2}' | sed 's/@.*//' | sort -u | comm -23 - "$known")
  if [ -n "$missing" ]; then
    echo "  MISSING on the oldest system  $(basename "$f"):"
    echo "$missing" | sed 's/^/           /' | head -10
    bad=1
  else
    echo "  ok       every symbol there  $(basename "$f")"
  fi
done
exit $bad
