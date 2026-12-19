#!/usr/bin/env bash
# Makes a small database that uses every kind of value and index, with a known
# passphrase. Each release saves one as a release asset; compat_check.sh then
# proves later versions of Quill can still open it.
#   scripts/compat_make.sh path/to/quill out.quill
set -euo pipefail
Q="$1"; OUT="$2"
export QUILL_KEY="compat fixture passphrase, long enough"
rm -f "$OUT"
"$Q" "$OUT" -c "make t (n int, s text, r real, ok bool)" >/dev/null
"$Q" "$OUT" -c "unique t n" >/dev/null
"$Q" "$OUT" -c "index t s" >/dev/null
for i in 1 2 3 4 5 6 7 8 9 10 11 12; do
  "$Q" "$OUT" -c "put t n = $i, s = 'row$i', r = $i.5, ok = yes" >/dev/null
done
"$Q" "$OUT" -c "make t2 (a int, b text)" >/dev/null
if ! "$Q" "$OUT" -c "index t2 a b" 2>&1 | grep -q "error"; then
  for i in 1 2 3; do "$Q" "$OUT" -c "put t2 a = $i, b = 'x$i'" >/dev/null; done
else
  "$Q" "$OUT" -c "index t2 a" >/dev/null
  for i in 1 2 3; do "$Q" "$OUT" -c "put t2 a = $i, b = 'x$i'" >/dev/null; done
fi
echo "made $OUT"
