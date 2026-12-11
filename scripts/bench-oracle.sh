#!/usr/bin/env bash
# Time the pinned `cue` (the oracle) on the benchmark corpus and write
# tests/bench/oracle-timings.json: per case, the exit status, best wall time,
# peak memory, and the size and sha256 of stdout.
#
# Usage: scripts/bench-oracle.sh [CASE.txtar ...]   (default: every case)
#
# Each case runs `cue export --out json ARGS` in a fresh directory holding its
# `-- in/PATH --` files (plus tests/conformance/vendor/PATH for `vendor: PATH`).
# Cases run one at a time. A run over BENCH_TIMEOUT seconds is recorded as
# "timeout", one over BENCH_MAX_RSS_MIB as "oom", a Go panic as "panic", one
# killed by another signal as "killed".
#
# Environment: BENCH_TIMEOUT (default 60), BENCH_RUNS (default 3),
# BENCH_MAX_RSS_MIB (default 4096; peak footprint on macOS, RSS on Linux),
# BENCH_OUT (default tests/bench/oracle-timings.json), BENCH_CUE (another binary
# with cue's `export` CLI, e.g. target/release/cuecue, to time it the same way;
# skips the version check). With hyperfine on PATH
# the wall time is hyperfine's mean over BENCH_RUNS runs, else the minimum.
set -euo pipefail

PINNED="v0.18.0"
TIME_LIMIT="${BENCH_TIMEOUT:-60}"
RUNS="${BENCH_RUNS:-3}"
MAX_RSS_KB=$((${BENCH_MAX_RSS_MIB:-4096} * 1024))
root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
out="${BENCH_OUT:-$root/tests/bench/oracle-timings.json}"

CUE="${BENCH_CUE:-cue}"
version="$("$CUE" version 2>/dev/null | awk 'NR == 1 { print $3 }')"
if [[ -z "${BENCH_CUE:-}" && "$version" != "$PINNED" ]]; then
	echo "bench-oracle.sh: need cue $PINNED on PATH, found '${version:-none}'" >&2
	exit 1
fi
command -v timeout >/dev/null || { echo "bench-oracle.sh: need timeout (coreutils)" >&2; exit 1; }
if [[ "$(uname)" == Darwin ]]; then
	time_args=(-l)
	host="$(sysctl -n machdep.cpu.brand_string), $(($(sysctl -n hw.memsize) / 1073741824)) GiB, macOS $(sw_vers -productVersion)"
else
	time_args=(-f '%e real\n%M kbytes')
	host="$(awk -F': ' '/model name/ { print $2; exit }' /proc/cpuinfo), $(awk '/MemTotal/ { print int($2 / 1048576) }' /proc/meminfo) GiB, Linux $(uname -r)"
fi
sha() { if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1; }

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# Writes the case's inputs to $work/src and its arguments to the array `args`.
extract() {
	local case="$1" vendor="" line
	rm -rf "$work/src" && mkdir -p "$work/src"
	args=()
	while IFS= read -r line; do
		case "$line" in
		"-- "*) break ;;
		"arg: "*) args+=("${line#arg: }") ;;
		"vendor: "*) vendor="${line#vendor: }" ;;
		esac
	done <"$case"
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
}

descendants() {
	local c
	for c in $(pgrep -P "$1"); do
		echo "$c"
		descendants "$c"
	done
}

# Memory in KiB of the comma-separated pids. On macOS that is the physical
# footprint: RSS leaves out compressed pages, which runaway cases fill first.
mem_kb() {
	if [[ "$(uname)" == Darwin ]]; then
		local p
		for p in ${1//,/ }; do
			footprint -p "$p" 2>/dev/null || true
		done | awk '$1 == "phys_footprint:" {
			m = $3 == "GB" ? 1048576 : $3 == "MB" ? 1024 : 1
			s += $2 * m
		} END { print int(s) }'
	else
		ps -o rss= -p "$1" 2>/dev/null | awk '{ s += $1 } END { print s + 0 }'
	fi
}

# Samples the memory of the process tree under $1 into $work/peak (bytes), and
# kills the tree once it passes MAX_RSS_KB, so that a runaway case cannot push
# the machine into swap.
watchdog() {
	local pids kb peak=0
	while kill -0 "$1" 2>/dev/null; do
		pids="$(descendants "$1" | paste -sd, -)"
		if [[ -n "$pids" ]]; then
			kb="$(mem_kb "$pids")"
			((kb > peak)) && peak=$kb
			if ((kb > MAX_RSS_KB)); then
				touch "$work/oom"
				kill -KILL ${pids//,/ } 2>/dev/null || true
				break
			fi
		fi
		sleep 0.2
	done
	echo "$((peak * 1024))" >"$work/peak"
}

# One timed run; sets status, exit_code, wall, rss (peak bytes: the larger of
# the sampled peak and the kernel's maximum RSS).
run_once() {
	local code=0 pid
	rm -f "$work/oom"
	(cd "$work/src" && CUE_REGISTRY=none CUE_CACHE_DIR="$work/cache" \
		exec /usr/bin/time "${time_args[@]}" -o "$work/time" \
		timeout --kill-after=5 "$TIME_LIMIT" "$CUE" export --out json ${args[@]+"${args[@]}"}) \
		>"$work/stdout" 2>"$work/stderr" &
	pid=$!
	watchdog "$pid" &
	wait "$pid" || code=$?
	wait
	wall="$(awk '/ real/ { print $1; exit }' "$work/time")"
	rss="$(awk -v p="$(cat "$work/peak")" '
		/maximum resident set size/ { r = $1 } / kbytes$/ { r = $1 * 1024 }
		END { print (p > r ? p : r) }' "$work/time")"
	case "$code" in
	0) status=ok ;;
	124) status=timeout ;;
	1) status=error ;;
	2) if grep -q '^panic: ' "$work/stderr"; then status=panic; else status=error; fi ;;
	*) status=killed ;;
	esac
	[[ -e "$work/oom" ]] && status=oom
	exit_code=$code
}

if [[ $# -gt 0 ]]; then
	cases=("$@")
else
	mapfile -t cases < <(find "$root/tests/bench/cases" -name '*.txtar' | sort)
fi

{
	printf '{\n  "cue": "%s",\n  "host": "%s",\n  "date": "%s",\n' "$version" "$host" "$(date -u +%Y-%m-%dT%H:%M:%SZ)"
	printf '  "timeout_s": %s,\n  "max_rss_mib": %s,\n  "runs": %s,\n  "cases": {' "$TIME_LIMIT" "$((MAX_RSS_KB / 1024))" "$RUNS"
	sep=""
	for case in "${cases[@]}"; do
		case="$(cd "$(dirname "$case")" && pwd)/$(basename "$case")"
		id="${case#"$root/tests/bench/cases/"}"
		id="${id%.txtar}"
		extract "$case"
		run_once
		best="$wall" peak="$rss"
		if [[ "$status" == ok || "$status" == error || "$status" == panic ]]; then
			if command -v hyperfine >/dev/null; then
				cmd="$CUE export --out json$(printf ' %q' ${args[@]+"${args[@]}"})"
				(cd "$work/src" && CUE_REGISTRY=none CUE_CACHE_DIR="$work/cache" \
					hyperfine -N -i -w 1 -r "$RUNS" --export-json "$work/hf.json" "$cmd") >/dev/null 2>&1
				best="$(awk -F': ' '/"mean"/ { gsub(/,/, "", $2); print $2; exit }' "$work/hf.json")"
			else
				for ((i = 1; i < RUNS; i++)); do
					run_once
					best="$(awk -v a="$best" -v b="$wall" 'BEGIN { print (b < a ? b : a) }')"
					peak="$(awk -v a="$peak" -v b="$rss" 'BEGIN { print (b > a ? b : a) }')"
				done
			fi
		fi
		printf '%s\n    "%s": {"status": "%s", "exit": %s, "wall_s": %s, "max_rss_bytes": %s, "output_bytes": %s, "output_sha256": "%s"}' \
			"$sep" "$id" "$status" "$exit_code" "${best:-null}" "${peak:-null}" \
			"$(wc -c <"$work/stdout" | tr -d ' ')" "$(sha "$work/stdout")"
		sep=","
		echo "bench-oracle.sh: $id $status ${best}s $((${peak:-0} / 1048576)) MiB" >&2
	done
	printf '\n  }\n}\n'
} >"$out.tmp"
mv "$out.tmp" "$out"
