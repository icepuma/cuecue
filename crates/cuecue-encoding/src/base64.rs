//! Standard base64 (RFC 4648 with padding), as Go's `base64.StdEncoding`.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub(crate) fn encode_into(src: &[u8], out: &mut String) {
    out.reserve(src.len().div_ceil(3) * 4);
    for chunk in src.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
}

/// Strict decoding like Go's `StdEncoding.DecodeString`, except that `\r` and `\n` are skipped
/// (Go ignores them too).
#[allow(dead_code)] // for YAML `!!binary`
pub(crate) fn decode(src: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(src.len() / 4 * 3);
    let mut buf = 0u32;
    let mut n = 0;
    let mut pad = 0;
    for &c in src.as_bytes() {
        let v = match c {
            b'\r' | b'\n' => continue,
            b'=' => {
                pad += 1;
                0
            }
            _ if pad > 0 => return None,
            _ => u32::try_from(ALPHABET.iter().position(|&a| a == c)?).ok()?,
        };
        buf = buf << 6 | v;
        n += 1;
        if n == 4 {
            let bytes = buf.to_be_bytes();
            let bytes = [bytes[1], bytes[2], bytes[3]];
            if pad > 2 {
                return None;
            }
            out.extend_from_slice(&bytes[..3 - pad]);
            buf = 0;
            n = 0;
        }
    }
    (n == 0).then_some(out)
}

#[cfg(test)]
mod tests {
    fn encode(src: &[u8]) -> String {
        let mut s = String::new();
        super::encode_into(src, &mut s);
        s
    }

    #[test]
    fn roundtrip() {
        for s in [&b""[..], b"\x00ab", b"a", b"ab", b"abcd"] {
            assert_eq!(super::decode(&encode(s)).as_deref(), Some(s));
        }
        assert_eq!(encode(b"\x00ab"), "AGFi");
        assert_eq!(super::decode("YQ"), None);
        assert_eq!(super::decode("Y=Q="), None);
    }
}
