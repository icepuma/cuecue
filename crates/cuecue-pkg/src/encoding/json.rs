//! `encoding/json`, over the `cuecue-encoding` JSON codec.

use cuecue_encoding::{FileId, json};
use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Package, Val};

use crate::data::{check, from_data, to_data};

const BS: Kind = Kind::BYTES;
const S: Kind = Kind::STRING;

type R = Result<Val, CallError>;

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
    Ok(json::encode(root, "", false))
}

fn unmarshal(c: &mut Call<'_>, src: &str) -> R {
    if !json::valid(src.as_bytes()) {
        return Err(CallError::new("json: invalid JSON"));
    }
    let d = json::decode(src, FileId(0)).map_err(enc_err)?;
    let root = d
        .root()
        .ok_or_else(|| CallError::new("json: invalid JSON"))?;
    from_data(c, root)
}

pub fn package() -> Package {
    Package::new("encoding/json")
        .validator("Valid", &[BS], |c| Ok(Val::bool(json::valid(&c.bytes(0)?))))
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
            let docs = d
                .documents()
                .map(|n| from_data(c, n))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(c.make_list(docs))
        })
        .func("Unmarshal", &[BS], Kind::TOP, |c| {
            let src = text(c, 0)?;
            unmarshal(c, &src)
        })
        // ponytail: Go's Validate is also a validator over a non-concrete schema; that needs a
        // raw validator in the builtin API, so only the call form works.
        .raw_func("Validate", &[BS, Kind::TOP], Kind::BOOL, |c| {
            let src = text(c, 0)?;
            let schema = c.arg(1);
            let v = unmarshal(c, &src)?;
            let u = c.unify(vec![v, schema]);
            check(c, &u, false)?;
            Ok(Val::bool(true))
        })
}
