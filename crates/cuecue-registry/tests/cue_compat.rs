//! Interoperability with the Go `cue` binary (skipped when `cue` is not on `PATH`): modules
//! published by `cue mod publish` to the mock registry are fetched by us, `cue` reads a cache we
//! populated (with the registry unreachable), we read a cache `cue` populated, and `tidy`
//! writes the same `module.cue` as `cue mod tidy`.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::case_sensitive_file_extension_comparisons
)]

mod mock;

use cuecue_registry::{Env, ModuleCache, Version};
use mock::{Server, tempdir};
use std::path::{Path, PathBuf};
use std::process::Command;

fn cue(dir: &Path, home: &Path, registry: &str, cache: &Path, args: &[&str]) -> String {
    let out = Command::new("cue")
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("CUE_CONFIG_DIR", home.join("cfg"))
        .env("DOCKER_CONFIG", home.join("docker"))
        .env("CUE_REGISTRY", registry)
        .env("CUE_CACHE_DIR", cache)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "cue {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn write(path: &Path, s: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, s).unwrap();
}

/// Relative paths and (for files) contents plus permission bits, for one module version.
fn snapshot(cache: &Path) -> Vec<(String, Vec<u8>, u32)> {
    fn walk(base: &Path, p: &Path, out: &mut Vec<(String, Vec<u8>, u32)>) {
        let md = std::fs::metadata(p).unwrap();
        #[cfg(unix)]
        let mode = std::os::unix::fs::PermissionsExt::mode(&md.permissions()) & 0o777;
        #[cfg(not(unix))]
        let mode = 0;
        let rel = p.strip_prefix(base).unwrap().display().to_string();
        if md.is_dir() {
            out.push((rel, Vec::new(), mode));
            let mut es: Vec<PathBuf> = std::fs::read_dir(p)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            es.sort();
            for e in es {
                walk(base, &e, out);
            }
        } else if !rel.ends_with(".lock") {
            out.push((rel, std::fs::read(p).unwrap(), mode));
        }
    }
    let mut out = Vec::new();
    for sub in [
        "mod/download/h.example/lib/@v",
        "mod/extract/h.example/lib@v0.2.0",
    ] {
        walk(cache, &cache.join(sub), &mut out);
    }
    // Only the published version both tools fetched.
    out.retain(|(p, _, _)| !p.contains("v0.1.0"));
    out
}

#[test]
fn shares_cache_and_tidy_output_with_go_cue() {
    if Command::new("cue").arg("version").output().is_err() {
        eprintln!("skipping: cue not on PATH");
        return;
    }
    let srv = Server::start(None);
    let registry = format!("{}+insecure", srv.addr);
    let home = tempdir("cue-compat");

    // Publish two versions of a library with `cue mod publish`.
    let lib = home.join("lib");
    write(
        &lib.join("cue.mod/module.cue"),
        "module: \"h.example/lib@v0\"\nlanguage: version: \"v0.18.0\"\nsource: kind: \"self\"\n",
    );
    write(&lib.join("sub/s.cue"), "package sub\ns: 1\n");
    for (v, val) in [("v0.1.0", "one"), ("v0.2.0", "two")] {
        write(
            &lib.join("lib.cue"),
            &format!("package lib\nv: \"{val}\"\n"),
        );
        cue(
            &lib,
            &home,
            &registry,
            &home.join("pub-cache"),
            &["mod", "publish", v],
        );
    }

    // A consumer module, tidied by both tools.
    let consumer = |name: &str| {
        let d = home.join(name);
        write(
            &d.join("cue.mod/module.cue"),
            "module: \"main.example@v0\"\nlanguage: version: \"v0.18.0\"\n",
        );
        write(
            &d.join("x.cue"),
            "package main\nimport (\n\t\"h.example/lib\"\n\t\"h.example/lib/sub\"\n)\nout: lib.v\nsubv: sub.s\n",
        );
        d
    };
    let (ours, theirs) = (consumer("ours"), consumer("theirs"));
    let (cache_ours, cache_theirs) = (home.join("cache-ours"), home.join("cache-theirs"));

    let env = Env::from_vars([
        ("CUE_REGISTRY", registry.clone()),
        ("HOME", home.display().to_string()),
        ("CUE_CONFIG_DIR", home.join("cfg").display().to_string()),
        ("CUE_CACHE_DIR", cache_ours.display().to_string()),
    ]);
    let cache = ModuleCache::with_env(env, false).unwrap();
    let mf = cuecue_registry::tidy(&cache, &ours, false)
        .unwrap()
        .module
        .unwrap();
    std::fs::write(ours.join("cue.mod/module.cue"), mf.format()).unwrap();
    cue(&theirs, &home, &registry, &cache_theirs, &["mod", "tidy"]);
    let want = std::fs::read_to_string(theirs.join("cue.mod/module.cue")).unwrap();
    assert_eq!(mf.format(), want, "tidy output differs from cue mod tidy");
    cuecue_registry::check_tidy(&cache, &theirs, false).unwrap();

    // cue reads the cache we populated, with no registry reachable.
    let dead = "127.0.0.1:1+insecure";
    let out = cue(
        &ours,
        &home,
        dead,
        &cache_ours,
        &["export", "--out", "json"],
    );
    assert!(out.contains("\"two\""), "{out}");

    // We read the cache cue populated, offline.
    let offline = ModuleCache::offline(&cache_theirs);
    let mv = Version::parse("h.example/lib@v0.2.0").unwrap();
    let dir = offline.fetch(&mv).unwrap();
    assert!(
        std::fs::read_to_string(dir.join("lib.cue"))
            .unwrap()
            .contains("two")
    );
    assert_eq!(offline.mod_file(&mv).unwrap().module, "h.example/lib@v0");
    let root = cuecue_registry::ModFile::parse_non_strict(want.as_bytes(), "m").unwrap();
    let resolved = offline.resolve(&root).unwrap();
    assert_eq!(
        resolved
            .locate_package(&offline, "h.example/lib/sub")
            .unwrap()
            .unwrap()
            .1,
        dir.join("sub")
    );

    // Same files, bytes and permissions in both caches.
    assert_eq!(snapshot(&cache_ours), snapshot(&cache_theirs));
}
