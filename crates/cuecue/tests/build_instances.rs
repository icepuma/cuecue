use cuecue::{Context, Error, Instance, Loader, MemFs};
use cuecue_syntax::{FileId, parse_file};

fn instance(path: &str, src: &str) -> Instance {
    Instance::from_parsed(path.into(), src.into(), parse_file(src, FileId(0)), "")
}

#[test]
fn build_all_preserves_each_result_and_combines_only_build_errors() -> Result<(), Error> {
    let mut ctx = Context::new();
    let inputs = [
        instance("z.cue", "x: missing"),
        instance("conflict.cue", "x: 1, x: 2"),
        instance("a.cue", "bad:"),
        instance("valid.cue", "x: 3"),
    ];
    let (results, combined) = ctx.build_all(&inputs);
    assert_eq!(results.len(), 4);
    let first = results[0].as_ref().expect_err("missing reference");
    let conflict = results[1].as_ref().expect("evaluation conflict");
    let second = results[2].as_ref().expect_err("syntax error");
    let valid = results[3].as_ref().expect("valid file");
    assert!(first.to_string().contains("missing"));
    assert!(second.to_string().contains("a.cue:"));
    assert_eq!(
        combined.expect("build errors").diagnostics,
        [first.diagnostics.as_slice(), second.diagnostics.as_slice()].concat()
    );
    assert!(ctx.validate(*conflict, false).is_err());
    assert_eq!(ctx.export_json(*valid)?, r#"{"x":3}"#);
    Ok(())
}

#[test]
fn build_all_empty_and_successful_batches_have_no_error() -> Result<(), Error> {
    let mut ctx = Context::new();
    assert_eq!(ctx.build_all(&[]), (vec![], None));
    let (results, combined) =
        ctx.build_all(&[instance("a.cue", "x: 1"), instance("b.cue", "x: 2")]);
    assert_eq!(combined, None);
    let values = results.into_iter().collect::<Result<Vec<_>, _>>()?;
    assert_eq!(ctx.export_json(values[0])?, r#"{"x":1}"#);
    assert_eq!(ctx.export_json(values[1])?, r#"{"x":2}"#);
    Ok(())
}

#[test]
fn failed_imports_are_retried_without_losing_repeated_diagnostics() -> Result<(), Error> {
    let mut fs = MemFs::new();
    fs.insert(
        "cue.mod/module.cue",
        "module: \"example.org/app\"\nlanguage: version: \"v0.18.0\"",
    );
    fs.insert(
        "root.cue",
        "package app\nimport \"example.org/app/leaf\"\nx: leaf.x",
    );
    fs.insert("leaf/l.cue", "package leaf\nx: missing");
    let load = |fs: &MemFs| {
        Loader::new(fs, "")
            .load(&[".".into()])
            .expect("load package")
    };
    let mut broken = load(&fs);
    broken.extend(load(&fs));
    let mut ctx = Context::new();
    let (results, combined) = ctx.build_all(&broken);
    assert_eq!(results.len(), 2);
    let a = results[0].as_ref().expect_err("broken import");
    let b = results[1].as_ref().expect_err("same broken import");
    assert_eq!(a, b);
    assert_eq!(
        combined.expect("both errors").diagnostics.len(),
        2 * a.diagnostics.len()
    );
    fs.insert("leaf/l.cue", "package leaf\nx: 7");
    let (results, combined) = ctx.build_all(&load(&fs));
    assert_eq!(combined, None);
    let root = results.into_iter().next().expect("fixed package")?;
    assert_eq!(ctx.export_json(root)?, r#"{"x":7}"#);
    Ok(())
}
