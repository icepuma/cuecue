//! `encoding/json`, over the `cuecue-encoding` JSON codec.

use cuecue_encoding::{FileId, json};
use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Lit, Package, Val};

use crate::data::{from_data, to_data};

const BS: Kind = Kind::BYTES;
const S: Kind = Kind::STRING;

#[allow(clippy::needless_pass_by_value)] // used as `map_err(enc_err)`
pub(crate) fn enc_err(e: cuecue_encoding::Error) -> CallError {
    CallError::new(e.message)
}

pub(crate) fn text(c: &mut Call<'_>, i: usize) -> Result<String, CallError> {
    let b = c.bytes(i)?;
    Ok(String::from_utf8_lossy(&b).into_owned())
}

fn marshal(c: &mut Call<'_>, v: &Val) -> Result<String, CallError> {
    let d = to_data(c, v)?;
    let root = d.root().ok_or_else(|| CallError::new("no value"))?;
    let out = json::encode(root, "", false);
    // apd writes non-finite numbers as `Infinity`/`NaN`, which Go's encoder then rejects as
    // JSON; only re-scan when such text can be present.
    if out.contains("Infinity") || out.contains("NaN") {
        json::compact(out.as_bytes()).map_err(enc_err)?;
    }
    Ok(out)
}

/// Go's `json.Unmarshal`: the value of JSON `src`, at positions in a file named `name`.
fn unmarshal(c: &mut Call<'_>, src: &str, name: &str) -> Result<Lit, CallError> {
    if !json::valid(src.as_bytes()) {
        return Err(CallError::new("json: invalid JSON"));
    }
    let d = json::decode(src, FileId(0)).map_err(enc_err)?;
    let root = d
        .root()
        .ok_or_else(|| CallError::new("json: invalid JSON"))?;
    let file = c.source_file(name, src);
    crate::data::lit(c, root, file)
}

pub fn package() -> Package {
    // Validators see a string as it is: their value parameter accepts both.
    let sb = Kind::BYTES | Kind::STRING;
    Package::new("encoding/json")
        .validator("Valid", &[sb], |c| Ok(Val::bool(json::valid(&c.bytes(0)?))))
        .func("Compact", &[BS], S, |c| {
            let b = json::compact(&c.bytes(0)?).map_err(enc_err)?;
            Ok(Val::string(String::from_utf8_lossy(&b)))
        })
        .func("Indent", &[BS, S, S], S, |c| {
            let src = c.bytes(0)?;
            let (prefix, indent) = (c.string(1)?, c.string(2)?);
            let b = json::indent(&src, &prefix, &indent).map_err(enc_err)?;
            Ok(Val::string(String::from_utf8_lossy(&b)))
        })
        .func("HTMLEscape", &[BS], S, |c| {
            let b = json::html_escape(&c.bytes(0)?);
            Ok(Val::string(String::from_utf8_lossy(&b)))
        })
        .func("Marshal", &[Kind::TOP], S, |c| {
            let v = c.arg(0);
            Ok(Val::string(marshal(c, &v)?))
        })
        .func("MarshalStream", &[Kind::TOP], S, |c| {
            let mut out = String::new();
            for v in c.list(0)? {
                out.push_str(&marshal(c, &v)?);
                out.push('\n');
            }
            Ok(Val::string(out))
        })
        .func("UnmarshalStream", &[BS], Kind::TOP, |c| {
            let src = text(c, 0)?;
            let d = json::decode_stream(&src, FileId(0)).map_err(enc_err)?;
            // Go's decoder is given no file name.
            let file = c.source_file("", &src);
            let docs = d
                .documents()
                .map(|n| from_data(c, n, file))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(c.make_list(docs))
        })
        .func("Unmarshal", &[BS], Kind::TOP, |c| {
            let src = text(c, 0)?;
            let l = unmarshal(c, &src, "json")?;
            Ok(c.lit_value(l))
        })
        .raw_validator("Validate", &[sb, Kind::TOP], |c| {
            let src = text(c, 0)?;
            let schema = c.schema(1);
            let l = unmarshal(c, &src, "json.Validate")?;
            let v = c.compile_literal(l)?;
            let u = c.unify(vec![v, schema]);
            // Go's `Validate(Final)`: errors and missing required fields, not concreteness.
            c.check_final_partial(&u)?;
            Ok(Val::bool(true))
        })
}
