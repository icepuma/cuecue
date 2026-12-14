//! Some fixtures fail outside the builtin. Use the same compiler, evaluator,
//! and JSON scanner as the CLI for these cases.
use serde_json::Value;

pub(crate) fn call(pkg: &str, name: &str, args: &[Value]) -> Result<Value, String> {
    let args = args
        .iter()
        .map(|arg| {
            arg.get("cue")
                .or_else(|| arg.get("$cue"))
                .and_then(Value::as_str)
                .map_or_else(|| arg.to_string(), str::to_owned)
        })
        .collect::<Vec<_>>()
        .join(", ");
    let src = format!("import \"{pkg}\"\nout: {pkg}.{name}({args})\n");
    let mut ctx = cuecue::Context::new();
    let json = ctx
        .compile_str("x.cue", &src)
        .and_then(|v| ctx.export_json(v))
        .map_err(|e| {
            let msg = &e.diagnostics.first().expect("error diagnostic").msg;
            msg.strip_prefix(&format!("error in call to {pkg}.{name}: "))
                .unwrap_or(msg)
                .to_owned()
        })?;
    cuecue_encoding::json::compact(json.as_bytes()).map_err(|e| e.message)?;
    let v: Value = serde_json::from_str(&json).expect("valid export");
    Ok(v["out"].clone())
}
