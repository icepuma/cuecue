#!/usr/bin/env bash
# Regenerates the expected outputs in tests/data from the pinned `cue` binary (v0.18.0).
#
#   decode/<name>.<ext>        -> <name>.<ext>.out       `cue export --out json <name>.<ext>`
#   encode/<name>.json         -> <name>.json.<fmt>.out  `cue export --out <fmt> <name>.json`
#
# Each .out file starts with `exit <code>`, followed by stdout and stderr. Absolute paths
# (which `cue` puts into YAML errors) are made relative to the data directory.
set -euo pipefail
cd "$(dirname "$0")/data"
version=$(cue version | head -1)
[[ $version == "cue version v0.18.0" ]] || { echo "need cue v0.18.0, have: $version" >&2; exit 1; }

run() { # out-file, cue args...
	local out=$1 code=0 res
	shift
	res=$(cue "$@" 2>&1) || code=$?
	printf 'exit %s\n%s\n' "$code" "${res//$PWD\//}" >"$out"
}

cd decode
for f in *.json *.jsonl *.yaml *.yml *.toml; do
	[[ -e $f ]] || continue
	run "$f.out" export --out json "$f"
done
cd ../encode
for f in *.json; do
	[[ -e $f ]] || continue
	for fmt in json yaml toml; do
		run "$f.$fmt.out" export --out "$fmt" "$f"
	done
done
