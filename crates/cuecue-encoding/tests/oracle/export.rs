//! A tiny stand-in for `cue export` on plain data, so decoders can be checked against the
//! oracle before the evaluator exists: number literals are canonicalised like CUE's `apd`
//! formatting, duplicate keys and stream documents are unified, and the few evaluation errors
//! data can trigger are reported by a phrase that must appear in `cue`'s message.

use cuecue_encoding::{Builder, Data, DateTimeKind, FileId, Kind, NodeId, NodeRef, Span};

#[derive(Clone, Debug, PartialEq)]
pub enum V {
    Null,
    /// `*null | _`
    Empty,
    Bool(bool),
    Int(String),
    /// Canonical text, plus a normalised key for equality.
    Float(String, String),
    Str(String),
    Bytes(Vec<u8>),
    List(Vec<V>),
    Map(Vec<(String, V)>),
}

pub type R<T> = Result<T, String>;

pub fn from_data(d: &Data<'_>) -> R<V> {
    let mut acc = None;
    for doc in d.documents() {
        let v = from_node(doc)?;
        acc = Some(match acc {
            None => v,
            Some(a) => unify(a, v)?,
        });
    }
    Ok(match acc.unwrap_or(V::Empty) {
        V::Empty => V::Null,
        v => v,
    })
}

fn from_node(n: NodeRef<'_, '_>) -> R<V> {
    Ok(match n.kind() {
        Kind::Null => V::Null,
        Kind::Empty => V::Empty,
        Kind::Bool(b) => V::Bool(*b),
        // A float written like an integer (YAML `!!float 1`) is Go's `number & 1`: an int.
        Kind::Int(t) => V::Int(canonical_int(t)?),
        Kind::Float(t) if !t.contains(['.', 'e', 'E', 'i', 'I', 'n', 'N']) => {
            V::Int(canonical_int(t)?)
        }
        Kind::Float(t) => {
            let (c, k) = canonical_float(t)?;
            V::Float(c, k)
        }
        Kind::String(s) => V::Str(s.to_string()),
        Kind::DateTime(s, k) => {
            check_time(s, *k)?;
            V::Str(s.to_string())
        }
        Kind::Bytes(b) => V::Bytes(b.to_vec()),
        Kind::List(_) => V::List(n.items().map(from_node).collect::<R<_>>()?),
        Kind::Map(_) => {
            let mut m: Vec<(String, V)> = Vec::new();
            for (k, v) in n.entries() {
                let k = k.as_str().unwrap_or_default().to_string();
                let v = from_node(v)?;
                match m.iter_mut().find(|(x, _)| *x == k) {
                    Some(slot) => {
                        let old = std::mem::replace(&mut slot.1, V::Null);
                        slot.1 = unify(old, v)?;
                    }
                    None => m.push((k, v)),
                }
            }
            V::Map(m)
        }
        _ => return Err("unknown kind".into()),
    })
}

/// `time.Format` checks for TOML date/times, approximated by shape.
fn check_time(s: &str, k: DateTimeKind) -> R<()> {
    let b = s.as_bytes();
    let ok = match k {
        DateTimeKind::LocalDate => b.len() == 10,
        DateTimeKind::LocalTime => true,
        DateTimeKind::LocalDateTime | DateTimeKind::DateTime => b.get(10) == Some(&b'T'),
    };
    if ok {
        Ok(())
    } else {
        Err("does not satisfy time.Format".into())
    }
}

fn unify(a: V, b: V) -> R<V> {
    Ok(match (a, b) {
        (V::Empty, x) | (x, V::Empty) => x,
        (V::Map(mut a), V::Map(b)) => {
            for (k, v) in b {
                match a.iter_mut().find(|(x, _)| *x == k) {
                    Some(slot) => {
                        let old = std::mem::replace(&mut slot.1, V::Null);
                        slot.1 = unify(old, v)?;
                    }
                    None => a.push((k, v)),
                }
            }
            V::Map(a)
        }
        (V::List(a), V::List(b)) => {
            if a.len() != b.len() {
                return Err("incompatible list lengths".into());
            }
            V::List(
                a.into_iter()
                    .zip(b)
                    .map(|(x, y)| unify(x, y))
                    .collect::<R<_>>()?,
            )
        }
        (V::Float(c, k), V::Float(_, k2)) if k == k2 => V::Float(c, k),
        (a, b) if a == b => a,
        _ => return Err("conflicting values".into()),
    })
}

fn strip(t: &str) -> (bool, String) {
    let t: String = t.chars().filter(|&c| c != '_').collect();
    match t.strip_prefix('-') {
        Some(r) => (true, r.to_string()),
        None => (false, t.strip_prefix('+').unwrap_or(&t).to_string()),
    }
}

pub fn canonical_int(t: &str) -> R<String> {
    let (neg, t) = strip(t);
    let (radix, digits) = match t.get(..2) {
        Some("0x" | "0X") => (16, &t[2..]),
        Some("0o" | "0O") => (8, &t[2..]),
        Some("0b" | "0B") => (2, &t[2..]),
        _ => (10, &t[..]),
    };
    if radix == 10 && digits.len() > 1 && digits.starts_with('0') {
        return Err("illegal integer".into());
    }
    // Base 1e9 little-endian limbs.
    let mut limbs: Vec<u64> = vec![0];
    for c in digits.chars() {
        let d = u64::from(
            c.to_digit(radix)
                .ok_or_else(|| format!("bad digit in {t}"))?,
        );
        let mut carry = d;
        for l in &mut limbs {
            let x = *l * u64::from(radix) + carry;
            *l = x % 1_000_000_000;
            carry = x / 1_000_000_000;
        }
        if carry > 0 {
            limbs.push(carry);
        }
    }
    let mut s = limbs.last().copied().unwrap_or(0).to_string();
    for l in limbs.iter().rev().skip(1) {
        s.push_str(&format!("{l:09}"));
    }
    if neg && s != "0" {
        s.insert(0, '-');
    }
    Ok(s)
}

/// apd's `Decimal.String` (General Decimal Arithmetic to-scientific-string).
pub fn canonical_float(t: &str) -> R<(String, String)> {
    if matches!(
        t,
        "+Inf" | "-Inf" | "NaN" | "inf" | "+inf" | "-inf" | "nan" | "+nan" | "-nan"
    ) {
        return Err("illegal number start".into());
    }
    let (neg, t) = strip(t);
    let (mant, exp) = match t.find(['e', 'E']) {
        Some(i) => (
            &t[..i],
            t[i + 1..].parse::<i64>().map_err(|e| e.to_string())?,
        ),
        None => (&t[..], 0),
    };
    if exp.abs() > i64::from(i32::MAX) {
        return Err("exponent out of range".into());
    }
    let (int, frac) = mant.split_once('.').unwrap_or((mant, ""));
    let digits = format!("{int}{frac}");
    let coeff = digits.trim_start_matches('0');
    let coeff = if coeff.is_empty() { "0" } else { coeff };
    let e = exp - frac.len() as i64;
    let adjusted = e + coeff.len() as i64 - 1;
    let mut s = if e <= 0 && adjusted >= -6 {
        if e == 0 {
            coeff.to_string()
        } else {
            let point = (-e) as usize;
            let padded = format!("{:0>width$}", coeff, width = point + 1);
            let (a, b) = padded.split_at(padded.len() - point);
            format!("{a}.{b}")
        }
    } else {
        let (h, rest) = coeff.split_at(1);
        let dot = if rest.is_empty() {
            String::new()
        } else {
            format!(".{rest}")
        };
        let sign = if adjusted >= 0 { "+" } else { "" };
        format!("{h}{dot}E{sign}{adjusted}")
    };
    let zero = coeff == "0";
    if neg && !zero {
        s.insert(0, '-');
    }
    // Equality key: value without trailing zeros.
    let tz = coeff.len() - coeff.trim_end_matches('0').len();
    let key = if zero {
        "0".to_string()
    } else {
        format!(
            "{}{}e{}",
            if neg { "-" } else { "" },
            coeff.trim_end_matches('0'),
            e + tz as i64
        )
    };
    Ok((s, key))
}

/// Builds a [`Data`] back from a value, for the encoders.
pub fn to_data(v: &V) -> Data<'static> {
    fn go(b: &mut Builder<'static>, v: &V) -> NodeId {
        let sp = Span::default();
        match v {
            V::Null | V::Empty => b.scalar(Kind::Null, sp),
            V::Bool(x) => b.scalar(Kind::Bool(*x), sp),
            V::Int(t) => b.scalar(Kind::Int(t.clone().into()), sp),
            V::Float(t, _) => b.scalar(Kind::Float(t.clone().into()), sp),
            V::Str(s) => b.string(s.clone(), sp),
            V::Bytes(x) => b.scalar(Kind::Bytes(x.clone().into()), sp),
            V::List(xs) => {
                let ids: Vec<_> = xs.iter().map(|x| go(b, x)).collect();
                b.list(&ids, sp)
            }
            V::Map(m) => {
                let mut ids = Vec::new();
                for (k, x) in m {
                    ids.push(b.string(k.clone(), sp));
                    ids.push(go(b, x));
                }
                b.map(&ids, sp)
            }
        }
    }
    let mut b = Builder::new(FileId(0));
    let root = go(&mut b, v);
    b.document(root);
    b.finish()
}

#[test]
fn canonical_numbers() {
    let f = |t: &str| canonical_float(t).unwrap().0;
    assert_eq!(f("1e2"), "1E+2");
    assert_eq!(f("0.1e-3"), "0.0001");
    assert_eq!(f("-0.0"), "0.0");
    assert_eq!(f("0.0e5"), "0E+4");
    assert_eq!(f("0E-5"), "0.00000");
    assert_eq!(f("12345678e-3"), "12345.678");
    assert_eq!(f("1_0.0_1e1_0"), "1.001E+11");
    assert_eq!(f("3.0E-2"), "0.030");
    assert_eq!(canonical_int("0xDEAD_BEEF").unwrap(), "3735928559");
    assert_eq!(canonical_int("-0").unwrap(), "0");
    assert_eq!(
        canonical_int("123456789012345678901234567890").unwrap(),
        "123456789012345678901234567890"
    );
}
