//! `encoding/hex`.

use cuecue_eval::Kind;
use cuecue_eval::builtin::{Package, Val};
use cuecue_stdlib::encoding::hex as h;

use crate::arg::std;

pub fn package() -> Package {
    let i = Kind::INT;
    let s = Kind::STRING;
    Package::new("encoding/hex")
        .func("EncodedLen", &[i], i, |c| {
            Ok(Val::int(h::encoded_len(c.int(0)?)))
        })
        .func("DecodedLen", &[i], i, |c| {
            Ok(Val::int(h::decoded_len(c.int(0)?)))
        })
        .func("Decode", &[s], Kind::BYTES, |c| {
            let x = c.string(0)?;
            Ok(Val::bytes(&h::decode(x.as_bytes()).map_err(std)?))
        })
        .func("Dump", &[Kind::BYTES], s, |c| {
            Ok(Val::string(h::dump(&c.bytes(0)?)))
        })
        .func("Encode", &[Kind::BYTES], s, |c| {
            Ok(Val::string(h::encode(&c.bytes(0)?)))
        })
}
