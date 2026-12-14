#!/usr/bin/env bash
# Writes docs/PARITY.md: how far cuecue is from `cue` v0.18.0, suite by suite, with every
# failing case grouped by cause and owning crate.
#
# Usage: scripts/parity-report.sh [OUT.md]   (default: docs/PARITY.md)
#
# Runs, on a release build (each suite under `timeout`, its processes under the
# harnesses' own per-process limits):
#   - the conformance corpus through the embedding API (crates/cuecue-conformance),
#   - `cuecue export` on the same corpus: stdout/exit, error messages, --out yaml
#     (crates/cuecue-cli/tests/export_corpus.rs),
#   - the preview YAML decoder against Go CUE (crates/cuecue-cli/tests/yaml_resolution.rs),
#   - the ported `cue` CLI scripts (crates/cuecue-cli/tests/script.rs),
#   - the schema ratchets (crates/cuecue-schema/tests),
#   - CUE evaluator counters against cue v0.18.0 on PATH.
# The harnesses dump their failures (CUECUE_FAILURES, CUECUE_EXPORT_FAILURES,
# CUECUE_SCRIPT_FAILURES, CUECUE_SCHEMA_FAILURES); scripts/parity_report.py groups them.
# Ratchet tests may fail (that is what the report is about): their status is ignored.
set -uo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
out="${1:-$root/docs/PARITY.md}"
limit="${PARITY_TIMEOUT:-3600}"
# PARITY_RAW=dir keeps the raw suite output there (for working on parity_report.py).
if [ -n "${PARITY_RAW:-}" ]; then
	mkdir -p "$PARITY_RAW"
	raw="$(cd "$PARITY_RAW" && pwd)"
else
	raw="$(mktemp -d)"
	trap 'rm -rf "$raw"' EXIT
fi
cd "$root"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"

run() { # name, command...
	local name="$1"
	shift
	echo "parity: $name" >&2
	timeout "$limit" "$@" >"$raw/$name.log" 2>&1
	echo "$?" >"$raw/$name.status"
}

run conformance env CUECUE_FAILURES="$raw/conformance.failures" \
	cargo test --release -p cuecue-conformance --test corpus -- --nocapture
run incremental cargo test --release -p cuecue-conformance --lib incremental_matches_cold_corpus -- --nocapture
run export env CUECUE_EXPORT_FAILURES="$raw/export.failures" \
	cargo test --release -p cuecue-cli --test export_corpus -- --nocapture
run preview-yaml cargo test --release -p cuecue-cli --test yaml_resolution preview_decoder_corpus -- --nocapture
run scripts env CUECUE_SCRIPT_FAILURES="$raw/scripts.failures" \
	cargo test --release -p cuecue-cli --test script -- --nocapture
run schema env CUECUE_SCHEMA_FAILURES=1 \
	cargo test --release -p cuecue-schema --tests -- --nocapture --test-threads=1

target="$(cargo metadata --no-deps --format-version 1 | python3 -c 'import json, sys; print(json.load(sys.stdin)["target_directory"])')" || exit 1
python3 -I "$root/scripts/parity_report.py" "$raw" "${PARITY_REV:-$(git -C "$root" rev-parse --short HEAD)}" \
    "$target/release/cuecue" >"$raw/report.md" || exit 1
cp "$raw/report.md" "$out" || exit 1
echo "parity: wrote $out" >&2
