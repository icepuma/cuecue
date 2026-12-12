//! `crypto/*`: hashes, HMAC and Ed25519 signature checks.

use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Const, Package, Val};
use cuecue_stdlib::crypto as cr;

use crate::arg::std;

/// `bytes | string` parameters: the evaluator accepts strings for `bytes`.
const BS: Kind = Kind::BYTES;

fn sum<const N: usize>(c: &mut Call<'_>, f: fn(&[u8]) -> [u8; N]) -> Result<Val, CallError> {
    Ok(Val::bytes(&f(&c.bytes(0)?)))
}

pub fn md5() -> Package {
    Package::new("crypto/md5")
        .constant("Size", Const::Int(16))
        .constant("BlockSize", Const::Int(64))
        .func("Sum", &[BS], Kind::BYTES, |c| sum(c, cr::md5::sum))
}

pub fn sha1() -> Package {
    Package::new("crypto/sha1")
        .constant("Size", Const::Int(20))
        .constant("BlockSize", Const::Int(64))
        .func("Sum", &[BS], Kind::BYTES, |c| sum(c, cr::sha1::sum))
}

pub fn sha256() -> Package {
    Package::new("crypto/sha256")
        .constant("Size", Const::Int(32))
        .constant("Size224", Const::Int(28))
        .constant("BlockSize", Const::Int(64))
        .func("Sum256", &[BS], Kind::BYTES, |c| sum(c, cr::sha256::sum256))
        .func("Sum224", &[BS], Kind::BYTES, |c| sum(c, cr::sha256::sum224))
}

pub fn sha512() -> Package {
    Package::new("crypto/sha512")
        .constant("Size", Const::Int(64))
        .constant("Size224", Const::Int(28))
        .constant("Size256", Const::Int(32))
        .constant("Size384", Const::Int(48))
        .constant("BlockSize", Const::Int(128))
        .func("Sum512", &[BS], Kind::BYTES, |c| sum(c, cr::sha512::sum512))
        .func("Sum384", &[BS], Kind::BYTES, |c| sum(c, cr::sha512::sum384))
        .func("Sum512_224", &[BS], Kind::BYTES, |c| {
            sum(c, cr::sha512::sum512_224)
        })
        .func("Sum512_256", &[BS], Kind::BYTES, |c| {
            sum(c, cr::sha512::sum512_256)
        })
}

pub fn hmac() -> Package {
    let mut p = Package::new("crypto/hmac");
    for h in [
        "MD5",
        "SHA1",
        "SHA224",
        "SHA256",
        "SHA384",
        "SHA512",
        "SHA512_224",
        "SHA512_256",
    ] {
        p = p.constant(h, Const::Str(h));
    }
    p.func("Sign", &[Kind::STRING, BS, BS], Kind::BYTES, |c| {
        let h = c.string(0)?;
        let (k, d) = (c.bytes(1)?, c.bytes(2)?);
        Ok(Val::bytes(&cr::hmac::sign(&h, &k, &d).map_err(std)?))
    })
}

pub fn ed25519() -> Package {
    Package::new("crypto/ed25519")
        .constant("PublicKeySize", Const::Int(32))
        .validator("Valid", &[BS, BS, BS], |c| {
            let (k, m, s) = (c.bytes(0)?, c.bytes(1)?, c.bytes(2)?);
            Ok(Val::bool(cr::ed25519_valid(&k, &m, &s).map_err(std)?))
        })
}
