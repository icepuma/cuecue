//! `crypto/*` oracle dispatch.

use crate::common::{Res, b, bytes, str};
use cuecue_stdlib::crypto;
use serde_json::Value;
use serde_json::json;

pub(crate) fn call(name: &str, a: &[Value]) -> Option<Res> {
    Some(match name {
        "md5.Sum" => Ok(b(crypto::md5::sum(&bytes(&a[0])))),
        "sha1.Sum" => Ok(b(crypto::sha1::sum(&bytes(&a[0])))),
        "sha256.Sum256" => Ok(b(crypto::sha256::sum256(&bytes(&a[0])))),
        "sha256.Sum224" => Ok(b(crypto::sha256::sum224(&bytes(&a[0])))),
        "sha512.Sum512" => Ok(b(crypto::sha512::sum512(&bytes(&a[0])))),
        "sha512.Sum384" => Ok(b(crypto::sha512::sum384(&bytes(&a[0])))),
        "sha512.Sum512_224" => Ok(b(crypto::sha512::sum512_224(&bytes(&a[0])))),
        "sha512.Sum512_256" => Ok(b(crypto::sha512::sum512_256(&bytes(&a[0])))),
        "hmac.Sign" => crypto::hmac::sign(str(&a[0]), &bytes(&a[1]), &bytes(&a[2])).map(b),
        "ed25519.Valid" => {
            crypto::ed25519_valid(&bytes(&a[0]), &bytes(&a[1]), &bytes(&a[2])).map(|v| json!(v))
        }
        _ => return None,
    })
}
