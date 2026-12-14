//! The `encoding/openapi` builtin package (Go's `pkg/encoding/openapi`): `MarshalSchema`
//! generates the `OpenAPI` document of a schema value with [`generate_compact`].

use std::cell::RefCell;
use std::sync::Arc;

use cuecue::builtin::{Call, CallError, Mode, Package, Val};
use cuecue::{Context, Kind, Literal, Registry, Value};

use super::build::{GenConfig, GenError, generate_compact};
use crate::cue::CueValue;
use crate::generate::SchemaValue;

/// The package's CUE declarations, as in Go's generated `pkg.go` (positions in messages
/// such as `encoding/openapi:6:20` refer to it).
const CUE: &str = r#"
@experiment(functions)
@pure()
MarshalSchema: func(config: _, schema: _ @schema()) -> string
#Config: {
	version!:         "3.0.0"
	info?:            #Info
	selfContained:    bool | *false
	expandReferences: bool | *false
}
#Info: {
	title!:          string
	version!:        string
	summary?:        string
	description?:    string
	termsOfService?: string
	contact?:        #Contact
	license?:        #License
}
#Contact: {
	name?:  string
	url?:   string
	email?: string
}
#License: {
	name!: string
	url?:  string
}"#;

/// The `encoding/openapi` package, to add to a [`Registry`] (see
/// [`Context::with_registry`]): it cannot be part of the standard library that
/// [`Context::new`] registers, which this crate builds on.
#[must_use]
pub fn package() -> Package {
    Package::new("encoding/openapi")
        .dyn_func(
            "MarshalSchema",
            &[Kind::TOP, Kind::TOP],
            Kind::STRING,
            Mode::Raw,
            Arc::new(marshal_schema),
        )
        .cue_source(CUE)
}

fn marshal_schema(c: &mut Call<'_>) -> Result<Val, CallError> {
    c.check_schema(&c.arg(1))?;
    match Context::in_call(c, |ctx, args| match args {
        [config, schema] => marshal(ctx, *config, *schema),
        _ => Err(Failed::Msg("MarshalSchema takes two arguments".to_owned())),
    }) {
        Ok(s) => Ok(Val::string(s)),
        // Go returns the error of the value as is.
        Err(Failed::Value(v)) => Ok(v),
        Err(Failed::Msg(m)) => Err(CallError::new(m)),
        // Go's `failf`: the message, the error retrieving the value (`Value.Int64`'s), at
        // the value.
        Err(Failed::At(m, path, v)) => {
            let v = v.to_builtin();
            let s = c.format(&v);
            let mut e = if c.is_concrete(&v) {
                let k = c.kind_of(&v);
                CallError::new(format!(
                    "{m}: {path}: cannot use value {s} (type {}) as int",
                    k.name()
                ))
            } else {
                CallError::new(format!("{m}: {path}: non-concrete value {s}"))
            };
            e.at_all(&c.positions(&v));
            Err(e)
        }
    }
}

/// Why `MarshalSchema` failed.
enum Failed {
    /// An erroneous value it read, which is the result.
    Value(Val),
    Msg(String),
    /// A failure about a value (Go's `builder.failf`).
    At(String, String, Value),
}

impl From<String> for Failed {
    fn from(m: String) -> Self {
        Failed::Msg(m)
    }
}

/// Go's `marshalSchema`.
fn marshal(ctx: &mut Context, config: Value, schema: Value) -> Result<String, Failed> {
    let mut cfg = GenConfig::default();
    let field = |ctx: &mut Context, name: &str| ctx.lookup(config, name);
    if let Some(v) = field(ctx, "expandReferences") {
        cfg.expand_references = matches!(ctx.literal(v), Some(Literal::Bool(true)));
    }
    let version = field(ctx, "version").ok_or("field not found: version".to_owned())?;
    cfg.version = match ctx.literal(version) {
        Some(Literal::String(s)) => s,
        _ if ctx.validate(version, false).is_err() => {
            return Err(Failed::Value(version.to_builtin()));
        }
        _ => return Err(not_concrete(ctx, version, "string").into()),
    };
    let info = field(ctx, "info");
    // Lend the context to the generator, which shares it between values.
    let cell = RefCell::new(std::mem::replace(
        ctx,
        Context::with_registry(Registry::default()),
    ));
    let r = (|| {
        if let Some(info) = info {
            let v = CueValue::new(&cell, info, info);
            cfg.info =
                Some(v.concrete().ok_or_else(|| {
                    Failed::Msg("openapi: could not encode info section".to_owned())
                })?);
        }
        // References are relative to the root of the schema's file, as Go's `ReferencePath`.
        let root = cell.borrow().root_of(schema);
        generate_compact(&CueValue::new(&cell, root, schema), &cfg).map_err(|e| {
            match e.at.as_ref().and_then(CueValue::value) {
                // Go's path of the value is absolute, ours from the schema.
                Some(v) => Failed::At(
                    e.msg,
                    absolute(&cell.borrow(), schema, e.at.as_ref().map(SchemaValue::path)),
                    v,
                ),
                None => Failed::Msg(e.to_string()),
            }
        })
    })();
    *ctx = cell.into_inner();
    r
}

impl GenError<CueValue<'_>> {
    /// The error as Go's `cue` prints an `openapiError`: at the generator's path, its
    /// message with the error retrieving the value, at the value's position. `schema` is
    /// the value generated from, which the value's path is relative to.
    pub fn into_error(self, ctx: &RefCell<Context>, schema: Value) -> cuecue::Error {
        let Some(v) = self.at.as_ref().and_then(CueValue::value) else {
            return cuecue::Error {
                diagnostics: vec![cuecue::Diagnostic {
                    path: String::new(),
                    msg: self.to_string(),
                    positions: Vec::new(),
                    primary: false,
                    help: None,
                    incomplete: false,
                }],
            };
        };
        let rel = self.at.as_ref().map(SchemaValue::path);
        // Go's path of the value is absolute, ours from the schema.
        let abs = absolute(&ctx.borrow(), schema, rel.clone());
        let (msg, positions) = match ctx.borrow_mut().int64(v) {
            Err(mut e) if !e.diagnostics.is_empty() => {
                let d = e.diagnostics.swap_remove(0);
                (format!("{}: {abs}: {}", self.msg, d.msg), d.positions)
            }
            _ => (self.msg, Vec::new()),
        };
        cuecue::Error {
            diagnostics: vec![cuecue::Diagnostic {
                path: rel.unwrap_or_default(),
                msg,
                primary: !positions.is_empty(),
                positions,
                help: None,
                incomplete: false,
            }],
        }
    }
}

/// `rel`, a path from the schema `root`, from the top of the configuration.
fn absolute(ctx: &Context, root: Value, rel: Option<String>) -> String {
    let mut p = cuecue::flow::field_path(ctx, root);
    p.extend(rel.filter(|r| !r.is_empty()));
    p.join(".")
}

/// The error of Go's `Value.String` (and the like) on a value that is not concrete.
fn not_concrete(ctx: &mut Context, v: Value, want: &str) -> String {
    match ctx.validate(v, true) {
        Err(e) => e.to_string(),
        Ok(()) => format!("cannot use value as {want}"),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use cuecue::Context;

    /// `cue export -e r` (v0.18) of this file.
    #[test]
    fn marshal_schema() {
        let src = "import \"encoding/openapi\"\n\
            r: openapi.MarshalSchema({version: \"3.0.0\", info: {title: \"T\", version: \"1\"}}, {\n\
            \t// An A.\n\
            \t#A: {a: int & >=0, b?: [...#B]}\n\
            \t#B: \"x\" | \"y\"\n\
            })\n";
        let mut ctx = Context::with_registry(crate::registry());
        let v = ctx.compile_str("t.cue", src).unwrap();
        let r = ctx.lookup(v, "r").unwrap();
        let want = r##""{\"openapi\":\"3.0.0\",\"info\":{\"title\":\"T\",\"version\":\"1\"},\"paths\":{},\"components\":{\"schemas\":{\"A\":{\"description\":\"An A.\",\"type\":\"object\",\"required\":[\"a\"],\"properties\":{\"a\":{\"type\":\"integer\",\"minimum\":0},\"b\":{\"type\":\"array\",\"items\":{\"$ref\":\"#/components/schemas/B\"}}}},\"B\":{\"type\":\"string\",\"enum\":[\"x\",\"y\"]}}}}""##;
        assert_eq!(ctx.export_json(r).unwrap().trim_end(), want);
    }

    #[test]
    fn marshal_schema_reports_config_and_schema_errors() {
        let src = r#"import "encoding/openapi"
cfg: openapi.#Config & {version: "bad"}
bad: openapi.MarshalSchema(cfg, {})
other: openapi.MarshalSchema({version:"3.0.0"}, {#A: {x: string & len(_) > 0}})
"#;
        let mut ctx = Context::with_registry(crate::registry());
        let v = ctx.compile_str("t.cue", src).unwrap();
        let mut e = ctx.export_json(v).unwrap_err();
        e.sanitize(std::path::Path::new("."));
        assert_eq!(
            e.to_string(),
            r#"cfg.version: conflicting values "3.0.0" and "bad":
    ./t.cue:2:6
    ./t.cue:2:34
    encoding/openapi:6:20
other: error in call to encoding/openapi.MarshalSchema: error in call to len: incomplete argument _ (type _):
    ./t.cue:4:8
    ./t.cue:4:67
    ./t.cue:4:71"#
        );
    }

    /// Go's `UnifyAccept`: the conjuncts of a field reached through a let make one
    /// enum, not an `allOf` (`cue export -e r`, v0.18).
    #[test]
    fn marshal_schema_unifies_conjuncts() {
        let src = "import \"encoding/openapi\"\n\
            #M: os!: \"W\" | \"L\" | \"X\"\n\
            R: m: #M & {os?: \"L\" | \"W\"}\n\
            let M = R.m\n\
            r: openapi.MarshalSchema({version: \"3.0.0\", info: {title: \"T\", version: \"1\"}}, {#M: M})\n";
        let mut ctx = Context::with_registry(crate::registry());
        let v = ctx.compile_str("t.cue", src).unwrap();
        let r = ctx.lookup(v, "r").unwrap();
        let want = r#""{\"openapi\":\"3.0.0\",\"info\":{\"title\":\"T\",\"version\":\"1\"},\"paths\":{},\"components\":{\"schemas\":{\"M\":{\"type\":\"object\",\"required\":[\"os\"],\"properties\":{\"os\":{\"type\":\"string\",\"enum\":[\"L\",\"W\"]}}}}}}""#;
        assert_eq!(ctx.export_json(r).unwrap().trim_end(), want);
    }

    /// `cue def --out openapi` (v0.18) of a schema whose `MinRunes` argument is not an int.
    #[test]
    fn generate_error() {
        let src = "import \"strings\"\n#S: s: strings.MinRunes(\"x\")\n";
        let ctx = std::cell::RefCell::new(Context::with_registry(crate::registry()));
        let v = ctx.borrow_mut().compile_str("t.cue", src).unwrap();
        let e = super::super::generate(
            &crate::cue::CueValue::new(&ctx, v, v),
            &super::GenConfig::default(),
        )
        .unwrap_err()
        .into_error(&ctx, v);
        assert_eq!(
            e.to_string(),
            "#S.s: could not retrieve int: #S.s: cannot use value \"x\" (type string) as int:\n    ./t.cue:2:25"
        );
    }
}
