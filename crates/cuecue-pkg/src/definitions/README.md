# CUE standard library definitions

These are the unmodified `pkg/<import path>/pkg.cue` files from
[cuelang.org/go v0.18.0](https://github.com/cue-lang/cue/tree/v0.18.0/pkg).
Each file retains the CUE Authors' Apache-2.0 notice. These files supply
editor documentation and signatures. The evaluator uses the separate
runtime declarations in `../cue`.

To refresh from a clean checkout of that tag, run this command from this
directory with `CUE_SRC` set to the absolute path of the checkout.

```sh
for src in "$CUE_SRC"/pkg/*/pkg.cue "$CUE_SRC"/pkg/*/*/pkg.cue
do
    name=${src#"$CUE_SRC"/pkg/}
    dest=${name%/pkg.cue}.cue
    mkdir -p "$(dirname "$dest")"
    cp "$src" "$dest"
done
```

When the upstream package list changes, remove obsolete files and update
`package_sources!` in `../lib.rs`. Keep definitions for packages without
runtime builtins in `builtin_source`.
