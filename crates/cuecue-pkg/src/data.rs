//! Conversions between CUE values and the `cuecue-encoding` data tree, for the encoding
//! packages (`Marshal` builds a tree from a value, `Unmarshal` a value from a tree).

use cuecue_encoding::{Builder, Data, DateTimeKind, FileId, Kind as D, NodeId, NodeRef, Span};
use cuecue_eval::builtin::{Call, CallError, Val};
use cuecue_eval::{Kind, Pos};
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
        // An error is reported as is; anything else is not concrete.
        if k.is_bottom()
            && let Some(e) = c.as_bool(v).err()
        {
            return Err(CallError { raw: false, ..e });
        }
        return Err(CallError::incomplete(format!(
            "cannot convert incomplete value \"{}\" to JSON",
            k.name()
        )));
    };
    Ok(b.scalar(kind, sp))
}

/// A CUE value of a decoded node. Duplicate keys unify, as in CUE.
pub(crate) fn from_data(c: &mut Call<'_>, n: NodeRef<'_, '_>) -> Result<Val, CallError> {
    from_data_in(c, n, None)
}

/// [`from_data`] of text read as virtual file `file` (see [`Call::source_file`]): each value
/// is placed at its node, as Go's values built from a decoder's AST are.
pub(crate) fn from_data_in(
    c: &mut Call<'_>,
    n: NodeRef<'_, '_>,
    file: Option<u32>,
) -> Result<Val, CallError> {
    let v = from_node(c, n, file)?;
    Ok(match file {
        Some(file) => {
            let offset = n.span().start;
            c.at(v, Pos { file, offset })
        }
        None => v,
    })
}

fn from_node(c: &mut Call<'_>, n: NodeRef<'_, '_>, file: Option<u32>) -> Result<Val, CallError> {
    Ok(match n.kind() {
        D::Null | D::Empty => Val::null(),
        D::Bool(b) => Val::bool(*b),
        D::Int(t) | D::Float(t) => Val::num(
            parse_literal(t).map_err(|e| CallError::new(format!("invalid number {t}: {e}")))?,
        ),
        D::String(s) => Val::string(s),
        D::DateTime(s, k) => datetime(c, s, *k)?,
        D::Bytes(b) => Val::bytes(b),
        D::List(_) => {
            let items = n
                .items()
                .map(|e| from_data_in(c, e, file))
                .collect::<Result<Vec<_>, _>>()?;
            c.make_list(items)
        }
        D::Map(_) => {
            let mut fields: Vec<(String, Val)> = Vec::new();
            for (k, v) in n.entries() {
                let key = k.as_str().unwrap_or_default().to_owned();
                let v = from_data_in(c, v, file)?;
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

/// A decoded datetime: the string `& time.Format(layout)`, as CUE's TOML decoder makes it, so
/// an invalid one fails at its field.
fn datetime(c: &mut Call<'_>, s: &str, k: DateTimeKind) -> Result<Val, CallError> {
    let layout = match k {
        DateTimeKind::LocalDate => cuecue_stdlib::time::RFC3339_DATE,
        DateTimeKind::LocalTime => "15:04:05",
        DateTimeKind::LocalDateTime => "2006-01-02T15:04:05",
        DateTimeKind::DateTime => cuecue_stdlib::time::RFC3339,
    };
    let v = c.validator("time", "Format", vec![Val::string(layout)])?;
    Ok(c.unify(vec![Val::string(s), v]))
}

/// Whether a value has no errors anywhere (Go `Validate()`; see `Call::check_final` for
/// `Final`).
pub(crate) fn check(c: &mut Call<'_>, v: &Val) -> Result<(), CallError> {
    let k = c.kind_of(v);
    if k.is_bottom() {
        return Err(c.as_bool(v).err().map_or_else(
            || CallError::new("invalid value"),
            |e| CallError { raw: false, ..e },
        ));
    }
    if k == Kind::LIST {
        for e in c.as_list(v)? {
            check(c, &e)?;
        }
    } else if k == Kind::STRUCT {
        for (_, e) in c.as_fields(v)? {
            check(c, &e)?;
        }
    }
    Ok(())
}
