#!/usr/bin/env bash
# Regenerate the expectations (`-- expect/... --` sections) of every
# conformance case from its inputs, using the pinned `cue` binary (the oracle).
# This script is the only writer of expectations.
#
# Usage: scripts/oracle.sh [CASE.txtar ...]   (default: every case)
#
# Each case runs `cue export --out json ARGS` in a fresh directory holding its
# `-- in/PATH --` files (plus a vendored module for `vendor: PATH`, mounted at
# cue.mod/pkg/PATH). Success records stdout as `expect/export.json`; failure
# records stderr, with the work directory stripped, as `expect/error`. A run
# over the time limit records `expect/skip`.
set -euo pipefail

PINNED="v0.18.0"
TIME_LIMIT="${ORACLE_TIMEOUT:-60}"
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

one() {
	local case="$1" work
	work="$(mktemp -d)"
	trap 'rm -rf "$work"' RETURN
	local args=() vendor=""
	while IFS= read -r line; do
		case "$line" in
		"-- "*) break ;;
		"arg: "*) args+=("${line#arg: }") ;;
		"vendor: "*) vendor="${line#vendor: }" ;;
		esac
	done <"$case"
	mkdir -p "$work/src"
	awk -v dir="$work/src" '
		/^-- .* --$/ {
			if (out) close(out)
			name = substr($0, 4, length($0) - 6)
			out = ""
			if (name ~ /^in\//) {
				out = dir "/" substr(name, 4)
				d = out; sub(/\/[^\/]*$/, "", d)
				system("mkdir -p \"" d "\"")
				printf "" > out
			}
			next
		}
		out { print >> out }
	' "$case"
	if [[ -n "$vendor" ]]; then
		mkdir -p "$work/src/cue.mod/pkg/$vendor"
		cp -R "$root/tests/conformance/vendor/$vendor/." "$work/src/cue.mod/pkg/$vendor/"
	fi
	local status=0
	(cd "$work/src" && CUE_REGISTRY=none CUE_CACHE_DIR="$work/cache" \
		exec timeout "$TIME_LIMIT" cue export --out json ${args[@]+"${args[@]}"}) \
		>"$work/stdout" 2>"$work/stderr" || status=$?
	local section body
	if [[ "$status" -eq 0 ]]; then
		section="expect/export.json" body="$work/stdout"
	elif [[ "$status" -eq 124 ]]; then
		section="expect/skip" body="$work/stderr"
		echo "oracle timed out after ${TIME_LIMIT}s" >"$body"
	else
		section="expect/error" body="$work/stderr"
		# Strip the work directory (macOS reports it both with and without /private).
		local real
		real="$(cd "$work/src" && pwd -P)"
		sed -i.bak -e "s|$real/||g" -e "s|$work/src/||g" -e "s|$real|.|g" -e "s|$work/src|.|g" "$body"
	fi
	{
		sed '/^-- expect\/.* --$/,$d' "$case"
		echo "-- $section --"
		cat "$body"
		[[ -z "$(tail -c1 "$body")" ]] || echo
	} >"$work/case"
	mv "$work/case" "$case"
}

if [[ "${1:-}" == "--one" ]]; then
	one "$2"
	exit
fi

version="$(cue version 2>/dev/null | awk 'NR == 1 { print $3 }')"
if [[ "$version" != "$PINNED" ]]; then
	echo "oracle.sh: need cue $PINNED on PATH, found '${version:-none}'" >&2
	exit 1
fi

if [[ $# -gt 0 ]]; then
	printf '%s\n' "$@"
else
	find "$root/tests/conformance/cases" -name '*.txtar' | sort
fi | xargs -P "${ORACLE_JOBS:-8}" -n 1 "$0" --one

echo "oracle.sh: $(grep -rl '^-- expect/export.json --$' "$root/tests/conformance/cases" | wc -l | tr -d ' ') export," \
	"$(grep -rl '^-- expect/error --$' "$root/tests/conformance/cases" | wc -l | tr -d ' ') error," \
	"$(grep -rl '^-- expect/skip --$' "$root/tests/conformance/cases" | wc -l | tr -d ' ') skip"
