//! `crypto/{md5,sha1,sha256,sha512,hmac,ed25519}`. The digest functions return the raw sum
//! (CUE `bytes`); the package constants (`Size`, `BlockSize`, …) live in the evaluator binding.

use crate::StdError;
use sha2::Digest;

/// `crypto/md5.Sum`.
pub mod md5 {
    use super::Digest;

    pub fn sum(data: &[u8]) -> [u8; 16] {
        md5::Md5::digest(data).into()
    }
}

/// `crypto/sha1.Sum`.
pub mod sha1 {
    use super::Digest;

    pub fn sum(data: &[u8]) -> [u8; 20] {
        sha1::Sha1::digest(data).into()
    }
}

/// `crypto/sha256.{Sum256,Sum224}`.
pub mod sha256 {
    use super::Digest;

    pub fn sum256(data: &[u8]) -> [u8; 32] {
        sha2::Sha256::digest(data).into()
    }

    pub fn sum224(data: &[u8]) -> [u8; 28] {
        sha2::Sha224::digest(data).into()
    }
}

/// `crypto/sha512.{Sum512,Sum384,Sum512_224,Sum512_256}`.
pub mod sha512 {
    use super::Digest;

    pub fn sum512(data: &[u8]) -> [u8; 64] {
        sha2::Sha512::digest(data).into()
    }

    pub fn sum384(data: &[u8]) -> [u8; 48] {
        sha2::Sha384::digest(data).into()
    }

    pub fn sum512_224(data: &[u8]) -> [u8; 28] {
        sha2::Sha512_224::digest(data).into()
    }

    pub fn sum512_256(data: &[u8]) -> [u8; 32] {
        sha2::Sha512_256::digest(data).into()
    }
}

/// `crypto/hmac.Sign`.
pub mod hmac {
    use crate::StdError;
    use hmac::{Mac, SimpleHmac};

    fn mac<D>(key: &[u8], data: &[u8]) -> Vec<u8>
    where
        D: hmac::digest::Digest + hmac::digest::core_api::BlockSizeUser,
    {
        // `SimpleHmac` accepts keys of any length.
        let mut m = <SimpleHmac<D> as hmac::digest::KeyInit>::new_from_slice(key)
            .unwrap_or_else(|_| unreachable!());
        m.update(data);
        m.finalize().into_bytes().to_vec()
    }

    /// `Sign(hashName, key, data)`; `hash_name` is one of the package's constants.
    pub fn sign(hash_name: &str, key: &[u8], data: &[u8]) -> Result<Vec<u8>, StdError> {
        Ok(match hash_name {
            "MD5" => mac::<md5::Md5>(key, data),
            "SHA1" => mac::<sha1::Sha1>(key, data),
            "SHA224" => mac::<sha2::Sha224>(key, data),
            "SHA256" => mac::<sha2::Sha256>(key, data),
            "SHA384" => mac::<sha2::Sha384>(key, data),
            "SHA512" => mac::<sha2::Sha512>(key, data),
            "SHA512_224" => mac::<sha2::Sha512_224>(key, data),
            "SHA512_256" => mac::<sha2::Sha512_256>(key, data),
            _ => return Err(StdError::new("unsupported hash function")),
        })
    }
}

/// `crypto/ed25519.Valid(publicKey, message, signature)`: Go's `ed25519.Verify` (cofactorless,
/// canonical `S`, non-canonical `A` and `R` encodings accepted).
pub fn ed25519_valid(
    public_key: &[u8],
    message: &[u8],
    signature: &[u8],
) -> Result<bool, StdError> {
    let Ok(key) = <[u8; 32]>::try_from(public_key) else {
        return Err(StdError::new("ed25519: publicKey must be 32 bytes"));
    };
    let Ok(sig) = <[u8; 64]>::try_from(signature) else {
        return Ok(false);
    };
    let Ok(key) = ed25519_dalek::VerifyingKey::from_bytes(&key) else {
        return Ok(false);
    };
    let sig = ed25519_dalek::Signature::from_bytes(&sig);
    Ok(ed25519_dalek::Verifier::verify(&key, message, &sig).is_ok())
}

#[cfg(test)]
mod tests {
    #[test]
    fn known_sums() {
        assert_eq!(
            crate::encoding::hex::encode(&super::md5::sum(b"")),
            "d41d8cd98f00b204e9800998ecf8427e"
        );
    }
}
