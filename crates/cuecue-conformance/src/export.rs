//! Run conformance and benchmark cases through the same embedding API.
use crate::Case;

pub fn export<E>(case: &Case<E>) -> Result<Vec<serde_json::Value>, String> {
    if std::env::var_os("CUECUE_TRACE").is_some() {
        eprintln!("case {}", case.id);
    }
    let mut positional = Vec::new();
    let mut tags = Vec::new();
    let mut opts = cuecue::ArgOptions::default();
    let mut args = case.args.iter();
    while let Some(a) = args.next() {
        if !a.starts_with('-') || a == "-" {
            positional.push(a.clone());
            continue;
        }
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) => (f, Some(v.to_owned())),
            None => (a.as_str(), None),
        };
        let mut value = || {
            inline
                .clone()
                .or_else(|| args.next().cloned())
                .ok_or_else(|| format!("missing argument for {flag}"))
        };
        let on = |v: &Option<String>| v.as_deref().is_none_or(|v| v == "true");
        match flag {
            "-e" | "--expression" => opts.exprs.push(value()?),
            "-t" | "--inject" => tags.push(value()?),
            "-d" | "--schema" => opts.schema.push(value()?),
            "-l" | "--path" => opts.data.path.push(value()?),
            "-p" | "--package" => {
                opts.package = Some(value()?);
                opts.schema_package.clone_from(&opts.package);
            }
            "--list" => opts.data.list = on(&inline),
            "--with-context" => opts.data.with_context = on(&inline),
            "--merge" => opts.split = !on(&inline),
            _ => return Err(format!("unsupported flag {a}")),
        }
    }
    let fs: cuecue::MemFs = case.files.iter().cloned().collect();
    let mut config = cuecue::LoadConfig::new("").with_tags(tags);
    config.embed_decoder = Some(cuecue_schema::embed_decoder());
    let loader = cuecue::Loader::with_config(&fs, config);
    let mut ctx = cuecue::Context::with_registry(cuecue_schema::registry());
    ctx.set_interpreter(cuecue_schema::interpreter());
    let built = ctx
        .load_instances(&loader, &positional, &opts)
        .map_err(|mut e| {
            e.sanitize(std::path::Path::new("/"));
            e.to_string()
        })?;
    let mut out = Vec::new();
    for s in built.values {
        // `cue` prints errors sanitized (Go's `errors.Sanitize`).
        let mut e = ctx.export(s.value).map_err(|mut e| {
            e.sanitize(std::path::Path::new("/"));
            e.to_string()
        })?;
        for l in s.placement.into_iter().rev() {
            e = cuecue::Exported::Struct(vec![(l, e)]);
        }
        let json = e.to_json();
        out.push(serde_json::from_str(&json).map_err(|e| format!("bad json {json}: {e}"))?);
    }
    Ok(out)
}
