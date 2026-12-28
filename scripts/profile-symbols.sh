#!/usr/bin/env bash
# Names what `rewind-host pace --profile` sampled: the functions each busy thread was in, most samples first.
#
#   scripts/profile-symbols.sh <profile> <core library with symbols> [functions per thread]
#
# Needs nm for the library's format (NM=x86_64-w64-mingw32-nm for a cross build).
set -euo pipefail
profile="${1:?usage: profile-symbols.sh <profile> <library> [top]}"
library="${2:?usage: profile-symbols.sh <profile> <library> [top]}"
top="${3:-25}"
nm="${NM:-nm}"
base="$("${OBJDUMP:-${nm%nm}objdump}" -p "$library" | awk '/^ImageBase/ { print $2 }')"
"$nm" --defined-only -C "$library" | awk '$2 ~ /^[tTwW]$/' | sort > "$profile.sym"
awk -v base="$base" -v top="$top" '
  function hex(s,  i, v) { v = 0; s = tolower(s); for (i = 1; i <= length(s); i++) v = v * 16 + index("0123456789abcdef", substr(s, i, 1)) - 1; return v }
  function function_at(want,  lo, hi, mid) { lo = 1; hi = n; while (lo < hi) { mid = int((lo + hi + 1) / 2); if (at[mid] <= want) lo = mid; else hi = mid - 1 } return name[lo] }
  NR == FNR { at[++n] = hex($1) - hex(base); $1 = $2 = ""; name[n] = substr($0, 3); next }
  {
    total[$1] += $3
    place = $2; library = ""
    if (place ~ /^-/) { library = "(" substr(place, 2) ")"; if (!split(place, part, ":") || part[2] == "") { count[$1, library] += $3; next }
      library = "(" substr(part[1], 2) ") from "; place = part[2] }
    count[$1, library function_at(hex(place))] += $3
  }
  END { for (k in count) { split(k, part, SUBSEP); printf "%s\t%d\t%.1f\t%s\n", part[1], count[k], 100 * count[k] / total[part[1]], part[2] } }
' "$profile.sym" "$profile" | sort -t "$(printf '\t')" -k1,1n -k2,2nr | awk -F '\t' -v top="$top" '
  $1 != last { last = $1; shown = 0; print "\nthread " $1 }
  shown++ < top { printf "  %5.1f %%  %s\n", $3, $4 }'
rm -f "$profile.sym"
