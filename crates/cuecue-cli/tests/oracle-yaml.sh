#!/usr/bin/env bash
# Records `cue export --out yaml ARGS` (the pinned cue v0.18.0) for every conformance case
# that exports successfully, into tests/export-yaml.oracle (txtar: one `-- ID --` section of
# stdout per case). The test runs Go CUE directly for private or unstored cases.
# Run once; the export_corpus test compares `cuecue export --out yaml` with it.
#
# Usage: crates/cuecue-cli/tests/oracle-yaml.sh   (ORACLE_JOBS, default 2)
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../../.." && pwd)"
[[ "$(cue version 2>/dev/null | awk 'NR == 1 { print $3 }')" == v0.18.0 ]] ||
	{ echo "oracle-yaml.sh: need cue v0.18.0 on PATH" >&2; exit 1; }

one() {
	local case="$1" work id
	id="${case#"$root/tests/conformance/cases/"}"
	id="${id%.txtar}"
	grep -q '^-- expect/export.json --$' "$case" || return 0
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
	(cd "$work/src" && CUE_REGISTRY=none CUE_CACHE_DIR="$work/cache" \
		timeout 60 cue export --out yaml ${args[@]+"${args[@]}"}) >"$work/out" 2>/dev/null || { echo "YAML export failed for $id" >&2; return 1; }
	# Outputs with txtar markers or no trailing newline cannot be stored.
	grep -q '^-- .* --$' "$work/out" && return 0
	[[ -s "$work/out" && -z "$(tail -c1 "$work/out")" ]] || return 0
	{ echo "-- $id --"; cat "$work/out"; } >"$root/target/oracle-yaml/$(echo "$id" | tr / _)"
}

if [[ "${1:-}" == "--one" ]]; then
	one "$2"
	exit
fi

rm -rf "$root/target/oracle-yaml"
mkdir -p "$root/target/oracle-yaml"
find "$root/tests/conformance/cases" -name '*.txtar' -not -path '*/cases/cuenv/*' | sort |
	xargs -P "${ORACLE_JOBS:-2}" -n 1 "$0" --one
{
	echo "# cue export --out yaml of the conformance cases, by tests/oracle-yaml.sh. Do not edit."
	find "$root/target/oracle-yaml" -type f | sort | xargs cat
} >"$here/export-yaml.oracle"
echo "oracle-yaml.sh: $(grep -c '^-- ' "$here/export-yaml.oracle") cases"
