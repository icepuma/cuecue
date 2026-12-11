//! `encoding/base64`: only the standard encoding (`null` as the encoding argument).

use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Package, Val};
use cuecue_stdlib::encoding::base64 as b;

use crate::arg::std;

/// The encoding argument must be `null`.
fn null_encoding(c: &mut Call<'_>) -> Result<(), CallError> {
    let v = c.arg(0);
    let k = c.kind_of(&v);
    if k == Kind::NULL {
        return Ok(());
    }
    if !c.is_concrete(&v) && k.overlaps(Kind::NULL) {
        return Err(CallError::incomplete("non-concrete encoding argument"));
    }
    let text = crate::arg::scalar_text(c, &v, k).unwrap_or_else(|| {
        if k == Kind::STRUCT {
            "{}".into()
        } else {
            k.name()
        }
    });
    Err(std(b::unsupported_encoding(&format!(
        "cannot use value {text} (type {}) as null",
        k.name()
    ))))
}

pub fn package() -> Package {
    let t = Kind::TOP;
    Package::new("encoding/base64")
        .func("EncodedLen", &[t, Kind::INT], Kind::INT, |c| {
            null_encoding(c)?;
            Ok(Val::int(b::encoded_len(c.int(1)?)))
        })
        .func("DecodedLen", &[t, Kind::INT], Kind::INT, |c| {
            null_encoding(c)?;
            Ok(Val::int(b::decoded_len(c.int(1)?)))
        })
        .func("Encode", &[t, Kind::BYTES], Kind::STRING, |c| {
            null_encoding(c)?;
            Ok(Val::string(b::encode(&c.bytes(1)?)))
        })
        .func("Decode", &[t, Kind::STRING], Kind::BYTES, |c| {
            null_encoding(c)?;
            let s = c.string(1)?;
            Ok(Val::bytes(&b::decode(s.as_bytes()).map_err(std)?))
        })
}
