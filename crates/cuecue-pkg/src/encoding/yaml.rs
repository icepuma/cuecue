//! `encoding/yaml`, over the `cuecue-encoding` YAML codec.

use cuecue_encoding::{FileId, yaml};
use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Package, Val};

use crate::data::{from_data, to_data};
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

pub fn package() -> Package {
    let bs = Kind::BYTES;
    let sb = bs | Kind::STRING;
    Package::new("encoding/yaml")
        .func("Marshal", &[Kind::TOP], Kind::STRING, |c| {
            let v = c.arg(0);
            c.check_final(&v)?;
            let d = to_data(c, &v)?;
            let root = d.root().ok_or_else(|| CallError::new("no value"))?;
            Ok(Val::string(yaml::encode(root, true)))
        })
        .func("MarshalStream", &[Kind::TOP], Kind::STRING, |c| {
            let mut docs = Vec::new();
            for v in c.list(0)? {
                c.check_final(&v)?;
                docs.push(to_data(c, &v)?);
            }
            let roots = docs.iter().filter_map(cuecue_encoding::Data::root);
            Ok(Val::string(yaml::encode_stream(roots)))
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
            let docs = d
                .documents()
                .map(|n| from_data(c, n, file))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(c.make_list(docs))
        })
        .raw_validator("Validate", &[sb, Kind::TOP], |c| {
            validate(c, "yaml.Validate", true)
        })
        .raw_validator("ValidatePartial", &[sb, Kind::TOP], |c| {
            validate(c, "yaml.ValidatePartial", false)
        })
}
