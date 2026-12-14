#!/usr/bin/env bash
# Differential check against the oracle, outside libFuzzer: export every input
# with the pinned `cue` and with the `cuecue` CLI and report the inputs where
# they disagree on exit status, stdout or stderr. Timeouts and crashes on
# either side fail the check. Keep each failing input in fuzz/artifacts/diff_oracle/.
#
# Usage: fuzz/diff_oracle.sh [DIR]   (default fuzz/corpus/eval: the inputs the
#                                     eval fuzzer found interesting)
# Environment: CUECUE (default target/release/cuecue), DIFF_TIMEOUT (default 10).
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
dir="${1:-$root/fuzz/corpus/eval}"
cuecue="${CUECUE:-$root/target/release/cuecue}"
limit="${DIFF_TIMEOUT:-10}"
out="$root/fuzz/artifacts/diff_oracle"

if [[ ! -x "$cuecue" ]]; then
	echo "diff_oracle.sh: no cuecue CLI at $cuecue" >&2
	exit 1
fi
[[ "$(cue version 2>/dev/null | awk 'NR == 1 { print $3 }')" == v0.18.0 ]] ||
	{ echo "diff_oracle.sh: need cue v0.18.0 on PATH" >&2; exit 1; }

cuecue="$(cd "$(dirname "$cuecue")" && pwd)/$(basename "$cuecue")"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$out"
total=0 differ=0
export CUE_REGISTRY=none
shopt -s dotglob
for f in "$dir"/*; do
	[[ -f "$f" ]] || continue
	total=$((total + 1))
	cp "$f" "$work/in.cue"
	want=0 got=0
	(cd "$work" && timeout "$limit" cue export --out json in.cue) >"$work/want" 2>"$work/want.err" || want=$?
	(cd "$work" && timeout "$limit" "$cuecue" export --out json in.cue) >"$work/got" 2>"$work/got.err" || got=$?
	if [[ "$want" -eq "$got" && "$want" -le 1 ]] &&
		cmp -s "$work/want" "$work/got" && cmp -s "$work/want.err" "$work/got.err"; then
		continue
	fi
	differ=$((differ + 1))
	cp "$f" "$out/"
	echo "differs (cue exit $want, cuecue exit $got): $f"
done
[[ "$total" -gt 0 ]] || { echo "diff_oracle.sh: no inputs in $dir" >&2; exit 1; }
echo "diff_oracle.sh: $differ of $total inputs differ"
[[ "$differ" -eq 0 ]]
