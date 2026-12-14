//! `encoding/yaml`, over the `cuecue-encoding` YAML codec.

mod export;
pub use export::{YamlMetadata, exported_data, yaml_metadata};

use cuecue_encoding::{FileId, yaml};
use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Package, Val};

use crate::data::{collect_literals, from_data};
use crate::encoding::json::text;

fn decode_err(e: &cuecue_encoding::Error, file: &str) -> CallError {
    CallError::new(e.cue_message(file))
}

/// Each document of `src` unified with `schema` and checked.
fn validate(c: &mut Call<'_>, file: &str, concrete: bool) -> Result<Val, CallError> {
    let src = text(c, 0)?;
    let schema = c.schema(1);
    let d = yaml::decode_stream(&src, FileId(0)).map_err(|e| decode_err(&e, file))?;
    let f = c.source_file(file, &src);
    for n in d.documents() {
        let expr = crate::data::lit(c, n, f)?;
        let v = c.build_literal(expr)?;
        let u = c.unify(vec![v, schema.clone()]);
        if concrete {
            // Go strips the error codes: an incomplete value is terminal here.
            c.check_final(&u).map_err(terminal)?;
        } else {
            c.check_partial(&u)?;
        }
    }
    Ok(Val::bool(true))
}

/// `e` and the errors folded into it as Go's `b.Bottom().Err`: none incomplete.
fn terminal(mut e: CallError) -> CallError {
    e.incomplete = false;
    e.children = e.children.into_iter().map(terminal).collect();
    e
}

/// Encode a document with the same syntax, field order and tags as CLI export.
fn marshal(c: &mut Call<'_>, v: &Val, literal: Option<String>) -> Result<String, CallError> {
    c.check_final(v)?;
    c.with_value_runtime(v, |rt, id| {
        let value = rt.engine().export_yaml_data(id).map_err(|errors| {
            let mut errors = errors.into_iter().map(|e| CallError::from_bottom(&e.err));
            let mut first = errors.next().expect("export failed with an error");
            first.children.extend(errors);
            first
        })?;
        let metadata = yaml_metadata(rt, id, &value, literal)?;
        let data = exported_data(&value, &metadata, Some(yaml::goccy()));
        let root = data.root().expect("one exported document");
        Ok(yaml::encode(root, true))
    })
}

pub fn package() -> Package {
    let bs = Kind::BYTES;
    let sb = bs | Kind::STRING;
    Package::new("encoding/yaml")
        .func("Marshal", &[Kind::TOP], Kind::STRING, |c| {
            let literal = c.arg_literal_text(0).map(str::to_owned);
            let value = c.arg(0);
            marshal(c, &value, literal).map(Val::string)
        })
        .func("MarshalStream", &[Kind::TOP], Kind::STRING, |c| {
            let mut out = String::new();
            for (i, v) in c.list(0)?.iter().enumerate() {
                if i > 0 {
                    out.push_str("---\n");
                }
                out.push_str(&marshal(c, v, None)?);
            }
            Ok(Val::string(out))
        })
        .func("Unmarshal", &[bs], Kind::TOP, |c| {
            let src = text(c, 0)?;
            let d = yaml::decode(&src, FileId(0)).map_err(|e| decode_err(&e, ""))?;
            let file = c.source_file("", &src);
            match d.root() {
                Some(n) => from_data(c, n, file),
                None => Ok(Val::null()),
            }
        })
        .func("UnmarshalStream", &[bs], Kind::TOP, |c| {
            let src = text(c, 0)?;
            let d = yaml::decode_stream(&src, FileId(0)).map_err(|e| decode_err(&e, ""))?;
            let file = c.source_file("", &src);
            // The result is a list of the decoded expressions. Converting
            // them to values first would lose each scalar's source.
            let docs = collect_literals(d.documents().map(|n| crate::data::lit(c, n, file)))?;
            let list = c.lit_list(&docs, file, 0);
            Ok(c.lit_value(list))
        })
        .raw_validator("Validate", &[sb, Kind::TOP], |c| {
            validate(c, "yaml.Validate", true)
        })
        .raw_validator("ValidatePartial", &[sb, Kind::TOP], |c| {
            validate(c, "yaml.ValidatePartial", false)
        })
}
