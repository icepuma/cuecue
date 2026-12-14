#!/bin/sh
# Regenerates ../tables.rs. Needs go1.27.4 and the pinned modules in the module cache.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
mods=$(go env GOMODCACHE)
idna=$mods/golang.org/x/net@v0.63.0/idna
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cp "$here/main.go" "$tmp/"
for f in tables17.0.0.go trie.go trieval.go; do
    sed 's/^package idna$/package main/' "$idna/$f" > "$tmp/$f"
done
cat > "$tmp/go.mod" <<MOD
module gen

go 1.27

require golang.org/x/text v0.44.0
MOD
cd "$tmp"
GOFLAGS=-mod=mod GOPROXY=off go mod tidy >/dev/null 2>&1 || true
NORM_TABLES=$mods/golang.org/x/text@v0.44.0/unicode/norm/tables17.0.0.go \
    GOFLAGS=-mod=mod GOPROXY=off go run . > "$here/../tables.rs"
