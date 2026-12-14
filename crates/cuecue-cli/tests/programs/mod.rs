//! The programs of Go's test binary that are not `cue` itself, which `exec` runs by
//! running this test binary again with [`PROGRAM_ENV`] set (as `testscript.Main` does).

/// The program of Go's test binary `exec` runs as `cuectx_export`.
pub(crate) const CUECTX_EXPORT: &str = "cuectx_export";

/// Set when this binary is run as one of the programs of Go's test binary, as
/// `testscript.Main` runs its own binary for them.
pub(crate) const PROGRAM_ENV: &str = "CUECUE_SCRIPT_PROGRAM";

/// Go's `cuectx_export`: like `cue export` of CUE on stdin as JSON, but through the library
/// (`cuecontext.New`, `CompileBytes`, `Validate(Concrete(true))`, a JSON encoder indenting by
/// four spaces), not the command's setup.
pub(crate) fn cuectx_export() -> ! {
    use std::io::{Read as _, Write as _};
    fn check<T, E: std::fmt::Display>(r: Result<T, E>) -> T {
        r.unwrap_or_else(|e| {
            eprintln!("{e}");
            std::process::exit(1)
        })
    }
    let mut src = String::new();
    check(std::io::stdin().read_to_string(&mut src));
    let mut ctx = cuecue::Context::new();
    let v = check(ctx.compile_str("-", &src));
    check(ctx.validate(v, true));
    let json = check(ctx.export_json(v));
    let mut out = check(cuecue_encoding::json::indent(json.as_bytes(), "", "    "));
    out.push(b'\n');
    check(std::io::stdout().write_all(&out));
    std::process::exit(0)
}
