//! `encoding/yaml`, over the `cuecue-encoding` YAML codec.

use cuecue_encoding::{FileId, yaml};
use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Package, Val};

use crate::data::{check, from_data, to_data};
use crate::encoding::json::text;

fn decode_err(e: &cuecue_encoding::Error, file: &str) -> CallError {
    CallError::new(e.cue_message(file))
}

/// Each document of `src` unified with `schema` and checked.
fn validate(c: &mut Call<'_>, file: &str, concrete: bool) -> Result<Val, CallError> {
    let src = text(c, 0)?;
    let schema = c.arg(1);
    let d = yaml::decode_stream(&src, FileId(0)).map_err(|e| decode_err(&e, file))?;
    for n in d.documents() {
        let v = from_data(c, n)?;
        let u = c.unify(vec![v, schema.clone()]);
        check(c, &u, concrete)?;
    }
    Ok(Val::bool(true))
}

pub fn package() -> Package {
    let bs = Kind::BYTES;
    Package::new("encoding/yaml")
        .func("Marshal", &[Kind::TOP], Kind::STRING, |c| {
            let v = c.arg(0);
            check(c, &v, true)?;
            let d = to_data(c, &v)?;
            let root = d.root().ok_or_else(|| CallError::new("no value"))?;
            Ok(Val::string(yaml::encode(root, true)))
        })
        .func("MarshalStream", &[Kind::TOP], Kind::STRING, |c| {
            let mut docs = Vec::new();
            for v in c.list(0)? {
                check(c, &v, true)?;
                docs.push(to_data(c, &v)?);
            }
            let roots = docs.iter().filter_map(cuecue_encoding::Data::root);
            Ok(Val::string(yaml::encode_stream(roots)))
        })
        .func("Unmarshal", &[bs], Kind::TOP, |c| {
            let src = text(c, 0)?;
            let d = yaml::decode(&src, FileId(0)).map_err(|e| decode_err(&e, ""))?;
            match d.root() {
                Some(n) => from_data(c, n),
                None => Ok(Val::null()),
            }
        })
        .func("UnmarshalStream", &[bs], Kind::TOP, |c| {
            let src = text(c, 0)?;
            let d = yaml::decode_stream(&src, FileId(0)).map_err(|e| decode_err(&e, ""))?;
            let docs = d
                .documents()
                .map(|n| from_data(c, n))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(c.make_list(docs))
        })
        // ponytail: Go's Validate and ValidatePartial are also validators over a non-concrete
        // schema; that needs a raw validator in the builtin API, so only calls work.
        .raw_func("Validate", &[bs, Kind::TOP], Kind::BOOL, |c| {
            validate(c, "yaml.Validate", true)
        })
        .raw_func("ValidatePartial", &[bs, Kind::TOP], Kind::BOOL, |c| {
            validate(c, "yaml.ValidatePartial", false)
        })
}
