//! CUE v0.18.0 cross-context operations from `cue/concurrent_test.go`
//! and the nested `NewList` case from `cue/context_test.go`.
use cuecue::{CompileOptions, Context, Error, Selector};
use std::sync::Arc;

#[test]
fn unify_retains_defaults_after_source_is_dropped() -> Result<(), Error> {
    let mut dst = Context::new();
    let data = dst.compile_str("data.cue", r#"name: "Bob", age: 25"#)?;
    let mut src = Context::new();
    let schema = src.compile_str("schema.cue", "name: string, age: int, score: *100 | int")?;
    assert_ne!(schema, data);
    assert_eq!(schema.context_id(), src.id());
    let schema = dst.import_value(&src, schema);
    drop(src);
    assert_eq!(schema.context_id(), dst.id());
    let instance = dst.build_instance(schema).expect("schema instance");
    assert_eq!(instance.files[0].path, "schema.cue");
    let result = dst.unify(&[schema, data]);
    assert_eq!(
        dst.export_json(result)?,
        r#"{"name":"Bob","age":25,"score":100}"#
    );
    let score = dst.compile_str("score.cue", "score: 90")?;
    let result = dst.unify(&[result, score]);
    assert_eq!(
        dst.export_json(result)?,
        r#"{"name":"Bob","age":25,"score":90}"#
    );
    Ok(())
}

#[test]
fn fill_path_preserves_shared_parents() -> Result<(), Error> {
    let mut dst = Context::new();
    let base = dst.compile_str("base.cue", "a: int, b: string")?;
    let mut src = Context::new();
    let root = src.compile_str("values.cue", r#"x: 42, y: "hello""#)?;
    let x = src.lookup(root, "x").expect("x");
    let y = src.lookup(root, "y").expect("y");
    let values = dst.import_values(&src, &[root, x, y, x]);
    assert_eq!(values[1], values[3]);
    assert_eq!(dst.parent(values[1]), Some(values[0]));
    assert_eq!(dst.parent(values[2]), Some(values[0]));
    let filled = dst.fill_path(base, &[Selector::Field("a")], values[1])?;
    let filled = dst.fill_path(filled, &[Selector::Field("b")], values[2])?;
    assert_eq!(dst.export_json(filled)?, r#"{"a":42,"b":"hello"}"#);
    Ok(())
}

#[test]
fn a_stopped_import_does_not_link_the_error_to_itself() -> Result<(), Error> {
    let mut src = Context::new();
    let root = src.compile_str("src.cue", "a: {v: 1}, b: a")?;
    let field = src.lookup(root, "b.v").expect("shared field");
    assert_eq!(src.path_string(field), "b.v");
    let mut dst = Context::new();
    dst.cancel_token().cancel();
    let imported = dst.import_values(&src, &[root, field]);
    assert_eq!(dst.stop_reason(), Some("evaluation cancelled"));
    assert_eq!(imported[0], imported[1]);
    assert_eq!(dst.parent(imported[1]), None);
    assert_eq!(dst.path(imported[1]), []);
    Ok(())
}

#[test]
fn new_list_retains_element_constraints() -> Result<(), Error> {
    let mut src = Context::new();
    let ints = src.compile_str("ints.cue", "[...int]")?;
    let mut dst = Context::new();
    let data = dst.compile_str("data.cue", "[[1,3],[5,7]]")?;
    let ints = dst.import_value(&src, ints);
    let lists = dst.new_list(&[ints, ints]);
    let result = dst.unify(&[lists, data]);
    assert_eq!(dst.export_json(result)?, "[[1,3],[5,7]]");
    let invalid = dst.compile_str("invalid.cue", "[[true],[]]")?;
    let conflict = dst.unify(&[lists, invalid]);
    assert!(dst.export_json(conflict).is_err());
    Ok(())
}

#[test]
fn nested_alias_retains_path_closedness_and_source() -> Result<(), Error> {
    let mut src = Context::new();
    let root = src.compile_str("def.cue", "#D: {x:int}, a: {v:#D}, b:a")?;
    let v = src.lookup(root, "b.v").expect("b.v");
    let mut dst = Context::new();
    let extra = dst.compile_str("extra.cue", "x:1, z:2")?;
    let v = dst.import_value(&src, v);
    assert_eq!(dst.path_string(v), "b.v");
    let source = dst.source(v).expect("definition");
    assert_eq!(source.text(), "v:#D");
    assert!(dst.is_closed_recursively(v));
    let result = dst.unify(&[v, extra]);
    let err = dst.export_json(result).expect_err("closed");
    // Go reports the original declaration path even when Path() uses the alias.
    assert_eq!(err.diagnostics[0].path, "a.v.z");
    assert_eq!(err.diagnostics[0].msg, "field not allowed");
    Ok(())
}

#[test]
fn bottom_keeps_diagnostics_from_the_original_file() -> Result<(), Error> {
    let mut src = Context::new();
    let bad = src.compile_str("bad.cue", "x: 1\nx: 2")?;
    let err = src.export_json(bad).expect_err("conflict");
    assert_eq!(err.diagnostics[0].positions.len(), 2);
    let mut dst = Context::new();
    dst.compile_str("unrelated.cue", "y:3")?;
    let imported = dst.import_value(&src, bad);
    drop(src);
    assert_eq!(dst.export_json(imported), Err(err));
    Ok(())
}

#[test]
fn unresolved_references_are_evaluated_in_destination() -> Result<(), Error> {
    let mut src = Context::new();
    let schema = src.compile_str(
        "schema.cue",
        r#"import "strings"
let upper = strings.ToUpper(name)
name: string
greeting: upper + "!"
a: b
b: a"#,
    )?;
    let mut dst = Context::new();
    let data = dst.compile_str("data.cue", r#"name:"hello", b:4"#)?;
    let imported = dst.import_value(&src, schema);
    let result = dst.unify(&[imported, data]);
    assert_eq!(
        dst.export_json(result)?,
        r#"{"name":"hello","greeting":"HELLO!","a":4,"b":4}"#
    );
    assert!(src.export_json(schema).is_err());
    Ok(())
}

#[test]
#[should_panic(expected = "different CUE context")]
fn a_foreign_handle_cannot_select_a_local_vertex_with_the_same_index() {
    let mut dst = Context::new();
    let local = dst.compile_str("local.cue", "1").expect("local");
    let foreign = Context::new()
        .compile_str("foreign.cue", "2")
        .expect("foreign");
    assert_ne!(foreign, local);
    dst.unify(&[local, foreign]);
}

#[test]
#[should_panic(expected = "different CUE context")]
fn scope_requires_an_imported_value() {
    let foreign = Context::new()
        .compile_str("foreign.cue", "a:1")
        .expect("scope");
    let options = CompileOptions {
        scope: Some(foreign),
        ..CompileOptions::default()
    };
    let _ = Context::new().compile_str_with("local.cue", "b:a", options);
}

fn host_context(offset: Arc<i64>) -> Context {
    use cuecue::{
        Kind,
        builtin::{Mode, Package, Val},
    };
    let mut registry = cuecue::registry();
    registry.register(Package::new("host").dyn_func(
        "Add",
        &[Kind::INT],
        Kind::INT,
        Mode::Concrete,
        Arc::new(move |c| Ok(Val::int(c.int(0)? + *offset))),
    ));
    Context::with_registry(registry)
}

#[test]
fn fresh_releases_imported_callbacks_and_keeps_host_callbacks() -> Result<(), Error> {
    let offset = Arc::new(10);
    let imported = Arc::downgrade(&offset);
    let mut src = host_context(offset);
    let schema = src.compile_str("src.cue", "import \"host\"\nx:int, y:host.Add(x)")?;
    let frozen = src.freeze(schema);
    drop(src);
    let mut worker = host_context(Arc::new(20));
    let local = frozen.thaw(&mut worker);
    drop(frozen);
    assert!(imported.upgrade().is_some());
    let data = worker.compile_str("data.cue", "x:1")?;
    let result = worker.unify(&[local, data]);
    assert_eq!(worker.export_json(result)?, r#"{"x":1,"y":11}"#);

    worker = worker.fresh();
    assert!(imported.upgrade().is_none());
    let result = worker.compile_str("local.cue", "import \"host\"\nz:host.Add(1)")?;
    assert_eq!(worker.export_json(result)?, r#"{"z":21}"#);
    Ok(())
}

#[test]
fn imported_host_functions_do_not_replace_local_packages() -> Result<(), Error> {
    let mut src = host_context(Arc::new(10));
    let schema = src.compile_str("src.cue", "import \"host\"\nx:int, y:host.Add(x)")?;
    let mut dst = host_context(Arc::new(20));
    let schema = dst.import_value(&src, schema);
    drop(src);
    let data = dst.compile_str("dst.cue", "import \"host\"\nx:1, z:host.Add(x)")?;
    let result = dst.unify(&[schema, data]);
    assert_eq!(dst.export_json(result)?, r#"{"x":1,"y":11,"z":21}"#);
    Ok(())
}

#[test]
fn evaluated_comprehension_keeps_indexed_fields() -> Result<(), Error> {
    let mut src = Context::new();
    let v = src.compile_str(
        "wide.cue",
        "let k = 7, a:1,b:2,c:3,d:4,e:5,f:6,g:k,h:8,i:9,j:[for x in [a,g] {x+1}]",
    )?;
    let expected = src.export_json(v)?;
    let mut dst = Context::new();
    dst.compile_str("other.cue", "j:0, a:5")?;
    let v = dst.import_value(&src, v);
    drop(src);
    let list = dst.lookup(v, "j").expect("field j");
    assert_eq!(dst.export_json(list)?, "[2,8]");
    assert_eq!(dst.export_json(v)?, expected);
    Ok(())
}
