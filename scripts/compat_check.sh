#!/usr/bin/env bash
# Opens a fixture made by an earlier release with this build, reads it, writes to
# a copy, and reads again. Fails if a new version has made old files unusable.
#   scripts/compat_check.sh path/to/quill fixture.quill
set -euo pipefail
Q="$1"; SRC="$2"
export QUILL_KEY="compat fixture passphrase, long enough"
WORK="$(mktemp -d)/copy.quill"
cp "$SRC" "$WORK"
need() { # command, text that must appear in the output
  out="$("$Q" "$WORK" -c "$1" 2>&1)"
  if ! grep -q -- "$2" <<<"$out"; then echo "FAIL: '$1' did not show '$2':"; echo "$out"; exit 1; fi
}
need "count t" "12"
need "find t when n = 7" "row7"
need "find t when s = 'row9'" "9.5"
need "count t2" "3"
"$Q" "$WORK" -c "put t n = 100, s = 'new', r = 1.5, ok = no" >/dev/null
need "count t" "13"
need "find t when n = 100" "new"
if ! "$Q" "$WORK" -c "put t n = 7, s = 'dup', r = 1.0, ok = no" 2>&1 | grep -q "unique"; then
  echo "FAIL: the unique index no longer refuses repeats"; exit 1
fi
echo "ok: $SRC"
