#!/bin/bash
# Regenerates help.txt from `cue` v0.18.0's help output: for each command and
# topic, `-- help <path> --` is its help text and `-- usage <path> --` the usage
# that cue prints after an unknown help topic.
set -euo pipefail
cd "$(dirname "$0")"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"
out=$(mktemp)
emit() { # path
    printf -- '-- help %s --\n' "$1" >>"$out"
    # shellcheck disable=SC2086
    cue help $1 >>"$out"
    printf -- '-- usage %s --\n' "$1" >>"$out"
    # shellcheck disable=SC2086
    { cue help $1 zz-unknown-topic 2>&1 >/dev/null || true; } | tail -n +2 >>"$out"
}
# Hidden commands are not listed, so their trees are walked from here too.
queue=("" exp refactor "refactor imports")
while ((${#queue[@]})); do
    p=${queue[0]}
    queue=("${queue[@]:1}")
    emit "$p"
    # shellcheck disable=SC2086
    for c in $(cue help $p | sed -n '/^Available Commands:/,/^$/p' | awk 'NR>1 && NF {print $1}'); do
        [ "$c" = help ] || queue+=("${p:+$p }$c")
    done
done
for t in $(cue help | sed -n '/^Additional help topics:/,/^$/p' | awk 'NR>1 && NF {print $3}'); do
    printf -- '-- help %s --\n' "$t" >>"$out"
    cue help "$t" >>"$out"
done
cd - >/dev/null
mv "$out" help.txt
