//! Conversions between CUE values and the `cuecue-encoding` data tree, for the encoding
//! packages (`Marshal` builds a tree from a value, `Unmarshal` a value from a tree).

use cuecue_encoding::{Builder, Data, DateTimeKind, FileId, Kind as D, NodeId, NodeRef, Span};
use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Val};
use cuecue_num::parse_literal;

/// A one-document tree of a concrete value.
pub(crate) fn to_data(c: &mut Call<'_>, v: &Val) -> Result<Data<'static>, CallError> {
    let mut b = Builder::new(FileId(0));
    let root = node(c, v, &mut b)?;
    b.document(root);
    Ok(b.finish())
}

fn node(c: &mut Call<'_>, v: &Val, b: &mut Builder<'static>) -> Result<NodeId, CallError> {
    let sp = Span::new(0, 0);
    let k = c.kind_of(v);
    if k == Kind::LIST {
        let items = c
            .as_list(v)?
            .iter()
            .map(|e| node(c, e, b))
            .collect::<Result<Vec<_>, _>>()?;
        return Ok(b.list(&items, sp));
    }
    if k == Kind::STRUCT {
        let mut entries = Vec::new();
        for (name, e) in c.as_fields(v)? {
            entries.push(b.string(name, sp));
            entries.push(node(c, &e, b)?);
        }
        return Ok(b.map(&entries, sp));
    }
    let kind = if k == Kind::NULL {
        D::Null
    } else if k == Kind::BOOL {
        D::Bool(c.as_bool(v)?)
    } else if k == Kind::STRING {
        D::String(c.as_string(v)?.into())
    } else if k == Kind::BYTES {
        D::Bytes(c.as_bytes(v)?.into())
    } else if k.leq(Kind::NUMBER) && !k.is_bottom() {
        let n = c.as_num(v)?;
        if n.is_int() {
            D::Int(n.to_json().into())
        } else {
            D::Float(n.to_json().into())
        }
    } else {
        // Bottom or not concrete: the accessor reports the value's own error.
        return Err(c.as_bool(v).err().unwrap_or_else(|| {
            CallError::incomplete(format!("incomplete value of kind {}", k.name()))
        }));
    };
    Ok(b.scalar(kind, sp))
}

/// A CUE value of a decoded node. Duplicate keys unify, as in CUE.
pub(crate) fn from_data(c: &mut Call<'_>, n: NodeRef<'_, '_>) -> Result<Val, CallError> {
    Ok(match n.kind() {
        D::Null | D::Empty => Val::null(),
        D::Bool(b) => Val::bool(*b),
        D::Int(t) | D::Float(t) => Val::num(
            parse_literal(t).map_err(|e| CallError::new(format!("invalid number {t}: {e}")))?,
        ),
        D::String(s) => Val::string(s),
        D::DateTime(s, k) => datetime(s, *k)?,
        D::Bytes(b) => Val::bytes(b),
        D::List(_) => {
            let items = n
                .items()
                .map(|e| from_data(c, e))
                .collect::<Result<Vec<_>, _>>()?;
            c.make_list(items)
        }
        D::Map(_) => {
            let mut fields: Vec<(String, Val)> = Vec::new();
            for (k, v) in n.entries() {
                let key = k.as_str().unwrap_or_default().to_owned();
                let v = from_data(c, v)?;
                if let Some(i) = fields.iter().position(|(f, _)| *f == key) {
                    let old = fields[i].1.clone();
                    fields[i].1 = c.unify(vec![old, v]);
                } else {
                    fields.push((key, v));
                }
            }
            c.make_struct(fields)
        }
        _ => return Err(CallError::new("unsupported data")),
    })
}

/// A decoded datetime: the string `& time.Format(layout)`, as CUE's TOML decoder makes it.
// ponytail: the error is reported at the call, not at the datetime's field (the builtin API
// cannot return a validator value to unify with).
fn datetime(s: &str, k: DateTimeKind) -> Result<Val, CallError> {
    use cuecue_stdlib::time as t;
    let (layout, name) = match k {
        DateTimeKind::LocalDate => (t::RFC3339_DATE, "\"2006-01-02\""),
        DateTimeKind::LocalTime => ("15:04:05", "\"15:04:05\""),
        DateTimeKind::LocalDateTime => ("2006-01-02T15:04:05", "\"2006-01-02T15:04:05\""),
        DateTimeKind::DateTime => (t::RFC3339, "\"2006-01-02T15:04:05Z07:00\""),
    };
    t::format(s, layout).map_err(|e| {
        CallError::raw(format!(
            "invalid value {s:?} (does not satisfy time.Format({name})): {}",
            e.message()
        ))
    })?;
    Ok(Val::string(s))
}

/// Whether a value has no errors anywhere; with `concrete`, also whether it is concrete
/// everywhere (`Validate(Concrete(true))`).
pub(crate) fn check(c: &mut Call<'_>, v: &Val, concrete: bool) -> Result<(), CallError> {
    let k = c.kind_of(v);
    if k.is_bottom() {
        return Err(c.as_bool(v).err().map_or_else(
            || CallError::new("invalid value"),
            |e| CallError { raw: false, ..e },
        ));
    }
    if k == Kind::LIST {
        for e in c.as_list(v)? {
            check(c, &e, concrete)?;
        }
    } else if k == Kind::STRUCT {
        for (_, e) in c.as_fields(v)? {
            check(c, &e, concrete)?;
        }
    } else if concrete && !c.is_concrete(v) {
        return Err(CallError::new(format!("incomplete value {}", k.name())));
    }
    Ok(())
}
