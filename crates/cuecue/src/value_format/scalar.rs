//! Scalar verbs from Go CUE's cue/format.go.
use super::ValueFormat;
use crate::{Context, Int, Kind, Literal, Value};
use cuecue_stdlib::{encoding::hex, text::strconv};

impl Context {
    pub(super) fn format_scalar(&mut self, v: Value, opts: ValueFormat) -> Option<Vec<u8>> {
        match opts.verb {
            's' | 'q' => {
                // Both verbs use a fresh directive without flags or width.
                let bytes = self.value_bytes(v).unwrap_or_else(|_| {
                    self.format_cue(
                        v,
                        ValueFormat {
                            plus: true,
                            ..ValueFormat::default()
                        },
                    )
                    .into_bytes()
                });
                return Some(if opts.verb == 'q' {
                    strconv::quote_bytes(&bytes).into_bytes()
                } else {
                    bytes
                });
            }
            // Hex dispatches on Kind before selecting a default.
            'x' | 'X' => match self.kind(v) {
                Kind::STRING | Kind::BYTES => {
                    let mut text = hex::encode(&self.value_bytes(v).ok()?);
                    if opts.verb == 'X' {
                        text.make_ascii_uppercase();
                    }
                    return Some(text.into_bytes());
                }
                Kind::INT | Kind::NUMBER | Kind::FLOAT => {}
                _ => return None,
            },
            'd' | 'o' | 'O' | 'U' | 'f' | 'e' | 'E' | 'g' | 'G' => {}
            _ => return None,
        }
        let Literal::Num(n) = self.literal(v)? else {
            return None;
        };
        match opts.verb {
            'f' | 'e' | 'E' | 'g' | 'G' => {
                // apd.Decimal.Format uses the exact decimal. Unlike
                // Value.AppendFloat it ignores the precision directive.
                let mut text = String::new();
                n.value()
                    .write_format(&mut text, u8::try_from(opts.verb).ok()?)
                    .ok()?;
                let zero = opts.zero && n.value().is_finite();
                Some(pad_number(text.as_bytes(), "", 0, zero, opts))
            }
            'x' | 'X' if !n.is_int() => {
                Some(format!("%!{}(*apd.Decimal={})", opts.verb, n.value()).into_bytes())
            }
            _ if n.is_int() => {
                // Go's adt.Num.BigInt reads the integral coefficient,
                // which is zero for an infinite result.
                integer(
                    &n.to_int().unwrap_or(Int::ZERO),
                    !n.value().is_finite() && n.value().is_negative(),
                    opts,
                )
            }
            _ => None,
        }
    }
}

fn integer(n: &Int, negative_zero: bool, opts: ValueFormat) -> Option<Vec<u8>> {
    let (radix, prefix) = match opts.verb {
        'U' => return Some(format!("%!U(big.Int={n})").into_bytes()),
        'o' => (8, if opts.alternate { "0" } else { "" }),
        'O' => (8, "0o"),
        'x' => (16, if opts.alternate { "0x" } else { "" }),
        'X' => (16, if opts.alternate { "0X" } else { "" }),
        _ => (10, ""),
    };
    if opts.precision == Some(0) && n.is_zero() {
        return Some(Vec::new());
    }
    let mut digits = Vec::new();
    if negative_zero {
        digits.push(b'-');
    }
    n.append_radix(&mut digits, radix).ok()?;
    if opts.verb == 'X' {
        digits.make_ascii_uppercase();
    }
    let zero = opts.zero && !opts.left && opts.precision.is_none();
    Some(pad_number(
        &digits,
        prefix,
        opts.precision.unwrap_or(0),
        zero,
        opts,
    ))
}

// math/big.Int and apd.Decimal differ in when a zero flag takes
// precedence. Both apply the sign and radix prefix before zero padding.
fn pad_number(
    text: &[u8],
    prefix: &str,
    precision: usize,
    zero: bool,
    opts: ValueFormat,
) -> Vec<u8> {
    let (sign, digits) = if let Some(rest) = text.strip_prefix(b"-") {
        ("-", rest)
    } else if opts.plus {
        ("+", text)
    } else if opts.space {
        (" ", text)
    } else {
        ("", text)
    };
    let len = sign.len() + prefix.len() + precision.max(digits.len());
    let pad = opts.width.unwrap_or(0).saturating_sub(len);
    let mut out = Vec::with_capacity(len + pad);
    if !opts.left && !zero {
        out.resize(pad, b' ');
    }
    out.extend_from_slice(sign.as_bytes());
    out.extend_from_slice(prefix.as_bytes());
    let zeros = precision.saturating_sub(digits.len()) + if zero { pad } else { 0 };
    out.resize(out.len() + zeros, b'0');
    out.extend_from_slice(digits);
    out.resize(len + pad, b' ');
    out
}
