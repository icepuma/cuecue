//! Fetching, caching, resolution and auth against an in-process mock OCI registry.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::format_push_string,
    clippy::too_many_lines
)]

mod mock;

use cuecue_registry::{Env, Error, ModFile, ModuleCache, PublishTarget, Registry, Version};
use mock::{Auth, Server, make_zip, tempdir};
use std::path::Path;

fn modfile(module: &str, deps: &[(&str, &str)]) -> String {
    let mut s = format!("module: \"{module}\"\nlanguage: version: \"v0.9.0\"\n");
    for (p, v) in deps {
        s.push_str(&format!("deps: \"{p}\": v: \"{v}\"\n"));
    }
    s
}

/// Publishes `path@version` whose package `pkg` (at the module root) imports `imports`.
fn publish(srv: &Server, path: &str, version: &str, deps: &[(&str, &str)], imports: &[&str]) {
    let major = cuecue_registry::semver::major(version);
    let mf = modfile(&format!("{path}@{major}"), deps);
    let name = path.rsplit('/').next().unwrap();
    let mut src = format!("package {name}\n");
    for i in imports {
        src.push_str(&format!("import \"{i}\"\n"));
    }
    src.push_str(&format!("version: \"{version}\"\n"));
    let zip = make_zip(&[("cue.mod/module.cue", &mf), ("x.cue", &src)]);
    srv.publish(path, version, &zip, mf.as_bytes());
}

fn env(srv: &Server, home: &Path, extra: &[(&str, String)]) -> Env {
    let mut vars = vec![
        ("CUE_REGISTRY".to_owned(), format!("{}+insecure", srv.addr)),
        ("HOME".to_owned(), home.display().to_string()),
        (
            "CUE_CONFIG_DIR".to_owned(),
            home.join("cfg").display().to_string(),
        ),
        (
            "CUE_CACHE_DIR".to_owned(),
            home.join("cache").display().to_string(),
        ),
    ];
    vars.extend(extra.iter().map(|(k, v)| ((*k).to_owned(), v.clone())));
    Env::from_vars(vars)
}

#[test]
fn local_publish_preserves_tags_longer_than_the_oci_request_limit() {
    let reg = Registry::with_env(Env::from_vars([("CUE_REGISTRY", "localhost:1")])).unwrap();
    let version = format!("v1.0.0-{}", "x".repeat(122));
    assert_eq!(version.len(), 129);
    let mv = Version::new("a.example/a", &version).unwrap();
    let mf = modfile(mv.path(), &[]);
    let zip = make_zip(&[("cue.mod/module.cue", &mf)]);
    let home = tempdir("local-publish");
    let dir = home.join("layout");
    let wrong = Version::parse("foo@v1.0.0").unwrap();
    for target in [PublishTarget::DryRun, PublishTarget::ImageLayout(&dir)] {
        let err = reg.put_module(&wrong, &zip, None, target).unwrap_err();
        assert!(err.to_string().contains("does not match module path"));
        let published = reg.put_module(&mv, &zip, None, target).unwrap();
        assert_eq!(published.tag, version);
    }
    let index: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join("index.json")).unwrap()).unwrap();
    assert_eq!(
        index["manifests"][0]["annotations"]["org.opencontainers.image.ref.name"],
        version
    );
    std::fs::remove_dir_all(home).unwrap();

    let err = reg
        .put_module(&mv, &zip, None, PublishTarget::Registry)
        .unwrap_err();
    assert!(err.to_string().contains("invalid OCI request"));
}

#[test]
fn fetch_resolve_and_cache() {
    let srv = Server::start(None);
    publish(
        &srv,
        "a.example/a",
        "v0.1.0",
        &[("c.example/c@v0", "v0.1.0")],
        &["c.example/c"],
    );
    publish(
        &srv,
        "b.example/b",
        "v1.2.0",
        &[("c.example/c@v0", "v0.2.0")],
        &[],
    );
    publish(&srv, "c.example/c", "v0.1.0", &[], &[]);
    publish(&srv, "c.example/c", "v0.2.0", &[], &[]);
    publish(&srv, "c.example/c", "v0.3.0-rc.1", &[], &[]);
    let home = tempdir("fetch");
    let cache = ModuleCache::with_env(env(&srv, &home, &[]), false).unwrap();

    let reg = cache.registry().unwrap();
    assert_eq!(
        reg.module_versions("c.example/c").unwrap(),
        ["v0.1.0", "v0.2.0", "v0.3.0-rc.1"]
    );
    assert_eq!(
        reg.module_versions("c.example/c@v1").unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        reg.module_versions("nope.example/x").unwrap(),
        [] as [std::string::String; 0]
    );

    let main = ModFile::parse_non_strict(
        modfile(
            "main.example@v0",
            &[
                ("a.example/a@v0", "v0.1.0"),
                ("b.example/b@v1", "v1.2.0"),
                ("c.example/c@v0", "v0.1.0"),
            ],
        )
        .as_bytes(),
        "m",
    )
    .unwrap();
    let resolved = cache.resolve(&main).unwrap();
    let got: Vec<String> = resolved.modules.iter().map(ToString::to_string).collect();
    assert_eq!(
        got,
        [
            "a.example/a@v0.1.0",
            "b.example/b@v1.2.0",
            "c.example/c@v0.2.0"
        ]
    );

    let c = resolved.selected("c.example/c@v0").unwrap();
    let dir = cache.fetch(c).unwrap();
    assert_eq!(dir, home.join("cache/mod/extract/c.example/c@v0.2.0"));
    assert!(
        std::fs::read_to_string(dir.join("x.cue"))
            .unwrap()
            .contains("v0.2.0")
    );
    let dl = home.join("cache/mod/download/c.example/c/@v");
    // Only roots' module files are read (graph pruning), so c has v0.1.0.mod but no v0.2.0.mod.
    for f in ["v0.1.0.mod", "v0.2.0.zip", "v0.2.0.lock"] {
        assert!(dl.join(f).exists(), "{f}");
    }
    assert!(!dl.join("v0.2.0.partial").exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join("x.cue"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o222, 0, "extracted files are read-only");
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o222,
            0
        );
    }

    let (m, pkg) = resolved
        .locate_package(&cache, "c.example/c")
        .unwrap()
        .unwrap();
    assert_eq!(
        (m.to_string(), pkg),
        ("c.example/c@v0.2.0".to_owned(), dir.clone())
    );
    assert!(
        resolved
            .locate_package(&cache, "z.example/z")
            .unwrap()
            .is_none()
    );

    // Offline: everything fetched so far is served from the cache without the registry.
    let before = srv.log().len();
    let offline = ModuleCache::offline(home.join("cache"));
    assert_eq!(offline.fetch(c).unwrap(), dir);
    assert_eq!(offline.resolve(&main).unwrap().modules.len(), 3);
    assert_eq!(offline.module_versions("c.example/c").unwrap(), ["v0.1.0"]);
    let missing = Version::parse("c.example/c@v0.3.0-rc.1").unwrap();
    assert!(matches!(
        offline.fetch(&missing),
        Err(Error::Offline { .. })
    ));
    assert_eq!(srv.log().len(), before, "offline cache made requests");

    // An interrupted extraction (a .partial marker) is redone.
    std::fs::write(dl.join("v0.2.0.partial"), "").unwrap();
    assert!(offline.fetch_from_cache(c).unwrap().is_none());
    assert_eq!(cache.fetch(c).unwrap(), dir);
    assert!(!dl.join("v0.2.0.partial").exists());

    assert!(
        cache
            .fetch(&Version::parse("c.example/c@v9.0.0").unwrap())
            .unwrap_err()
            .is_not_found()
    );
}

#[test]
fn digest_mismatch_is_rejected() {
    let srv = Server::start(None);
    publish(&srv, "d.example/d", "v0.1.0", &[], &[]);
    {
        let mut s = srv.store.lock().unwrap();
        for b in s.blobs.values_mut() {
            if b.starts_with(b"PK") {
                let n = b.len();
                b[n - 1] ^= 0xff;
            }
        }
    }
    let home = tempdir("digest");
    let cache = ModuleCache::with_env(env(&srv, &home, &[]), false).unwrap();
    let mv = Version::parse("d.example/d@v0.1.0").unwrap();
    let err = cache.fetch(&mv).unwrap_err();
    assert!(matches!(err, Error::Digest { .. }), "{err}");
    let dl = home.join("cache/mod/download/d.example/d/@v");
    assert!(
        !dl.join("v0.1.0.zip").exists(),
        "corrupt zip must not land in the cache"
    );
    // The module file blob is intact and cached.
    assert_eq!(cache.mod_file(&mv).unwrap().module, "d.example/d@v0");
}

#[test]
fn bearer_token_from_docker_basic_credentials() {
    use base64::Engine as _;
    let srv = Server::start(Some(Auth {
        tokens: vec!["tok".into()],
        basic: Some("u:p".into()),
    }));
    publish(&srv, "e.example/e", "v0.1.0", &[], &[]);
    let home = tempdir("auth");
    let docker = home.join("docker");
    std::fs::create_dir_all(&docker).unwrap();
    let auth = base64::engine::general_purpose::STANDARD.encode("u:p");
    std::fs::write(
        docker.join("config.json"),
        format!(r#"{{"auths": {{"{}": {{"auth": "{auth}"}}}}}}"#, srv.addr),
    )
    .unwrap();
    let cache = ModuleCache::with_env(
        env(
            &srv,
            &home,
            &[("DOCKER_CONFIG", docker.display().to_string())],
        ),
        false,
    )
    .unwrap();
    let mv = Version::parse("e.example/e@v0.1.0").unwrap();
    cache.fetch(&mv).unwrap();
    let log = srv.log();
    assert!(
        log.iter()
            .any(|l| l.starts_with("GET /token") && l.contains("Basic")),
        "{log:#?}"
    );
    // After the first challenge the token is reused rather than re-requested.
    assert_eq!(
        log.iter().filter(|l| l.starts_with("GET /token")).count(),
        1,
        "{log:#?}"
    );

    // Without credentials the token endpoint refuses.
    let home2 = tempdir("auth-none");
    let cache = ModuleCache::with_env(env(&srv, &home2, &[]), false).unwrap();
    assert!(matches!(
        cache.fetch(&mv),
        Err(Error::Registry { ref message, .. }) if message.starts_with("cannot do HTTP request")
    ));
}

#[test]
fn cue_login_token() {
    let srv = Server::start(Some(Auth {
        tokens: vec!["login-token".into()],
        basic: Some("nobody:x".into()),
    }));
    publish(&srv, "f.example/f", "v0.1.0", &[], &[]);
    let home = tempdir("login");
    std::fs::create_dir_all(home.join("cfg")).unwrap();
    std::fs::write(
        home.join("cfg/logins.json"),
        format!(r#"{{"registries": {{"{}": {{"access_token": "login-token", "token_type": "Bearer"}}}}}}"#, srv.addr),
    )
    .unwrap();
    let cache = ModuleCache::with_env(env(&srv, &home, &[]), false).unwrap();
    cache
        .fetch(&Version::parse("f.example/f@v0.1.0").unwrap())
        .unwrap();
    assert!(!srv.log().iter().any(|l| l.contains("/token")));
}

#[test]
fn tidy_and_get() {
    let srv = Server::start(None);
    publish(
        &srv,
        "g.example/lib",
        "v0.1.0",
        &[("g.example/util@v0", "v0.1.0")],
        &["g.example/util"],
    );
    publish(
        &srv,
        "g.example/lib",
        "v0.2.0",
        &[("g.example/util@v0", "v0.2.0")],
        &["g.example/util"],
    );
    publish(&srv, "g.example/util", "v0.1.0", &[], &[]);
    publish(&srv, "g.example/util", "v0.2.0", &[], &[]);
    publish(&srv, "g.example/unused", "v0.1.0", &[], &[]);
    let home = tempdir("tidy");
    let root = home.join("main");
    std::fs::create_dir_all(root.join("cue.mod")).unwrap();
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(
        root.join("cue.mod/module.cue"),
        "module: \"main.example\"\nlanguage: version: \"v0.9.0\"\ndeps: \"g.example/unused@v0\": v: \"v0.1.0\"\n",
    )
    .unwrap();
    std::fs::write(root.join("a.cue"), "package main\nimport (\"g.example/lib\"\n\"strings\"\n\"main.example/sub\")\nx: lib.version\n").unwrap();
    std::fs::write(root.join("sub/s.cue"), "package sub\ny: 1\n").unwrap();
    let cache = ModuleCache::with_env(env(&srv, &home, &[]), false).unwrap();

    assert!(matches!(
        cuecue_registry::check_tidy(&cache, &root, false),
        Err(Error::NotTidy { .. })
    ));
    let mf = cuecue_registry::tidy(&cache, &root, false)
        .unwrap()
        .module
        .unwrap();
    assert_eq!(
        mf.format(),
        "module: \"main.example\"\nlanguage: version: \"v0.9.0\"\ndeps: {\n\t\"g.example/lib@v0\": {\n\t\tv:       \"v0.2.0\"\n\t\tdefault: true\n\t}\n\t\"g.example/util@v0\": v: \"v0.2.0\"\n}\n"
    );
    std::fs::write(root.join("cue.mod/module.cue"), mf.format()).unwrap();
    cuecue_registry::check_tidy(&cache, &root, false).unwrap();

    let mf = cuecue_registry::get(&cache, &root, &["g.example/lib@v0.1.0"]).unwrap();
    let deps: Vec<_> = mf
        .deps
        .iter()
        .map(|(k, d)| format!("{k}={}", d.version))
        .collect();
    assert_eq!(
        deps,
        ["g.example/lib@v0=v0.1.0", "g.example/util@v0=v0.2.0"]
    );
    let e = cuecue_registry::get(&cache, &root, &["g.example/lib@v0.9"]).unwrap_err();
    assert!(e.to_string().contains("no versions found"), "{e}");
    // Version queries.
    let mf = cuecue_registry::get(&cache, &root, &["g.example/unused"]).unwrap();
    assert_eq!(mf.deps["g.example/unused@v0"].version, "v0.1.0");
}

#[test]
fn registry_routing_to_none() {
    let reg = Registry::with_env(Env::from_vars([("CUE_REGISTRY", "none")])).unwrap();
    assert_eq!(
        reg.module_versions("a.example/x").unwrap(),
        [] as [std::string::String; 0]
    );
    let e = reg
        .module_file(&Version::parse("a.example/x@v0.1.0").unwrap())
        .unwrap_err();
    assert!(e.is_not_found(), "{e}");
}

#[test]
/// Check the live registry in addition to the local server. Requires network access.
fn real_registry() {
    let home = tempdir("real");
    let env = Env::from_vars([
        ("HOME", home.display().to_string()),
        ("CUE_CONFIG_DIR", home.join("cfg").display().to_string()),
        ("CUE_CACHE_DIR", home.join("cache").display().to_string()),
    ]);
    let cache = ModuleCache::with_env(env, false).unwrap();
    let versions = cache
        .registry()
        .unwrap()
        .module_versions("github.com/cue-tmp/jsonschema-pub/exp1/githubactions")
        .unwrap();
    let latest = versions.last().unwrap();
    let mv = Version::new(
        "github.com/cue-tmp/jsonschema-pub/exp1/githubactions@v0",
        latest,
    )
    .unwrap();
    assert!(
        cache
            .fetch(&mv)
            .unwrap()
            .join("cue.mod/module.cue")
            .exists()
    );
}
