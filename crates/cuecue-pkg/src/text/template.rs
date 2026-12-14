//! `text/template`.

use std::collections::BTreeMap;

use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Package, Val};
use cuecue_stdlib::template::{self as tt, Data};

use crate::arg::{big_of, std};

/// A value decoded as Go's `cue.Value.Decode` fills an `interface{}`.
fn data(c: &mut Call<'_>, v: &Val) -> Result<Data, CallError> {
    let k = c.kind_of(v);
    Ok(if k == Kind::LIST {
        let l = c.as_list(v)?;
        Data::List(l.iter().map(|e| data(c, e)).collect::<Result<_, _>>()?)
    } else if k == Kind::STRUCT {
        let mut m = BTreeMap::new();
        for (name, e) in c.as_fields(v)? {
            m.insert(name, data(c, &e)?);
        }
        Data::Map(m)
    } else if k == Kind::NULL {
        Data::Null
    } else if k == Kind::BOOL {
        Data::Bool(c.as_bool(v)?)
    } else if k == Kind::STRING {
        Data::String(c.as_string(v)?)
    } else if k == Kind::BYTES {
        Data::Bytes(c.as_bytes(v)?)
    } else if k == Kind::INT {
        let i = big_of(c, v)?;
        match i64::try_from(&i) {
            Ok(n) => Data::Int(n),
            Err(_) => Data::BigInt(i),
        }
    } else if k == Kind::FLOAT {
        let n = c.as_num(v)?;
        Data::Float(n.value().to_f64().unwrap_or(f64::NAN))
    } else {
        return Err(c
            .as_bool(v)
            .err()
            .unwrap_or_else(|| CallError::incomplete("incomplete value")));
    })
}

pub fn package() -> Package {
    let s = Kind::STRING;
    Package::new("text/template")
        .func("Execute", &[s, Kind::TOP], s, |c| {
            let templ = c.string(0)?;
            let v = c.arg(1);
            let d = data(c, &v)?;
            Ok(Val::string(tt::execute(&templ, &d).map_err(std)?))
        })
        .func("HTMLEscape", &[s], s, |c| {
            Ok(Val::string(tt::html_escape(&c.string(0)?)))
        })
        .func("JSEscape", &[s], s, |c| {
            Ok(Val::string(tt::js_escape(&c.string(0)?)))
        })
}
