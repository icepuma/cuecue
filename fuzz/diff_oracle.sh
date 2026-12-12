#!/usr/bin/env bash
# Differential check against the oracle, outside libFuzzer: export every input
# with the pinned `cue` and with the `cuecue` CLI and report the inputs where
# they disagree (exported JSON differs, or only one of them fails). Inputs
# where `cue` times out are skipped. Disagreements are copied to
# fuzz/artifacts/diff_oracle/.
#
# Usage: fuzz/diff_oracle.sh [DIR]   (default fuzz/corpus/eval: the inputs the
#                                     eval fuzzer found interesting)
# Environment: CUECUE (default target/release/cuecue), DIFF_TIMEOUT (default 10).
#
# Skips (exit 0) while there is no cuecue CLI.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
dir="${1:-$root/fuzz/corpus/eval}"
cuecue="${CUECUE:-$root/target/release/cuecue}"
limit="${DIFF_TIMEOUT:-10}"
out="$root/fuzz/artifacts/diff_oracle"

if [[ ! -x "$cuecue" ]]; then
	echo "diff_oracle.sh: no cuecue CLI at $cuecue, skipping" >&2
	exit 0
fi
[[ "$(cue version 2>/dev/null | awk 'NR == 1 { print $3 }')" == v0.18.0 ]] ||
	{ echo "diff_oracle.sh: need cue v0.18.0 on PATH" >&2; exit 1; }

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$out"
total=0 differ=0
for f in "$dir"/*; do
	[[ -f "$f" ]] || continue
	total=$((total + 1))
	cp "$f" "$work/in.cue"
	want=0 got=0
	(cd "$work" && CUE_REGISTRY=none timeout "$limit" cue export --out json in.cue) >"$work/want" 2>/dev/null || want=$?
	[[ "$want" -eq 124 ]] && continue
	(cd "$work" && timeout "$limit" "$cuecue" export --out json in.cue) >"$work/got" 2>/dev/null || got=$?
	if [[ "$want" -eq 0 && "$got" -eq 0 ]] && cmp -s "$work/want" "$work/got"; then
		continue
	elif [[ "$want" -ne 0 && "$got" -ne 0 && "$got" -ne 124 && "$got" -lt 128 ]]; then
		continue # both reject; messages are the conformance corpus's concern
	fi
	differ=$((differ + 1))
	cp "$f" "$out/"
	echo "differs (cue exit $want, cuecue exit $got): $f"
done
echo "diff_oracle.sh: $differ of $total inputs differ"
[[ "$differ" -eq 0 ]]
