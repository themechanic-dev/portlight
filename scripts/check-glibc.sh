#!/usr/bin/env bash
# Fails when a binary needs a newer glibc than the oldest system we install on.
#   scripts/check-glibc.sh 2.34 FILE...
# Weak symbols (glibc features used only when present, like Rust's pidfd_spawnp) do not count.
set -euo pipefail
MAX="$1"; shift
bad=0
for f in "$@"; do
  need=$(objdump -T "$f" | awk '$2 != "w"' | grep -o 'GLIBC_2[0-9.]*' | sed 's/GLIBC_//' | sort -uV | tail -1 || true)
  [ -n "$need" ] || need="-"
  if [ "$need" != "-" ] && [ "$(printf '%s\n%s\n' "$need" "$MAX" | sort -V | tail -1)" != "$MAX" ]; then
    echo "  TOO NEW  glibc $need  $f"
    objdump -T "$f" | awk '$2 != "w"' | grep -E "GLIBC_$need\b" | awk '{print "           " $NF}' | sort -u | head -5
    bad=1
  else
    echo "  ok       glibc $need  $(basename "$f")"
  fi
done
exit $bad
