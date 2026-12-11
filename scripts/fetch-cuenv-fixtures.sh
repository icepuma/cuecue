#!/usr/bin/env bash
# Fetch the cuenv-derived test fixtures. cuenv is AGPL-3.0, so its files are never committed to
# this (MIT/Apache) repository: they are generated into gitignored paths from a pinned commit.
#
#   tests/conformance/cases/cuenv/            conformance cases (expectations from the pinned `cue`)
#   tests/conformance/vendor/github.com/cuenv/ the vendored cuenv schema they import
#   tests/bench/cases/cuenv/, tests/bench/licenses/cuenv.LICENSE
#
# Needs git, python3 and `cue` v0.18.0 on PATH. Idempotent; reuses the checkout if present.
set -euo pipefail

CUENV_REPO="https://github.com/cuenv/cuenv.git"
CUENV_REV="e0073321e601bfc37e34324fc9bfff8012bfe909"

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
src="$root/tests/external/cuenv"

if [[ "$(git -C "$src" rev-parse HEAD 2>/dev/null)" != "$CUENV_REV" ]]; then
	rm -rf "$src"
	mkdir -p "$src"
	git -C "$src" init -q
	git -C "$src" fetch -q --depth 1 "$CUENV_REPO" "$CUENV_REV"
	git -C "$src" checkout -q FETCH_HEAD
fi

python3 "$root/scripts/conformance-harvest.py" --cuenv-only "$src"
python3 "$root/scripts/bench-corpus.py" --cuenv "$src"
mapfile -t cases < <(cd "$root" && find tests/conformance/cases/cuenv -name '*.txtar' | sort)
"$root/scripts/oracle.sh" "${cases[@]}"
