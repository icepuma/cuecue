//! `cargo run --example export -- [ARGS]`: like `cue export --out json ARGS` in the current
//! directory.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let fs = cuecue::OsFs::new(".");
    let mut ctx = cuecue::Context::new();
    let result = ctx.load(&fs, "", &args).and_then(|vs| {
        vs.into_iter()
            .map(|v| ctx.export_json(v))
            .collect::<Result<Vec<_>, _>>()
    });
    match result {
        Ok(docs) => {
            for d in docs {
                println!("{d}");
            }
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}
