//! Conversions between CUE values and the `cuecue-encoding` data tree, for the encoding
//! packages (`Marshal` builds a tree from a value, `Unmarshal` a value from a tree).

use cuecue_encoding::{Builder, Data, DateTimeKind, FileId, Kind as D, NodeId, NodeRef, Span};
use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Lit, Val};
use cuecue_num::parse_literal;

/// A one-document tree of a concrete value.
pub(crate) fn to_data(c: &mut Call<'_>, v: &Val) -> Result<Data<'static>, CallError> {
    let mut b = Builder::new(FileId(0));
    let root = node(c, v, &mut b)?;
    b.document(root);
    Ok(b.finish())
}

fn node(c: &mut Call<'_>, v: &Val, b: &mut Builder<'static>) -> Result<NodeId, CallError> {
    cuecue_eval::grow_stack(|| node_inner(c, v, b))
}

fn node_inner(c: &mut Call<'_>, v: &Val, b: &mut Builder<'static>) -> Result<NodeId, CallError> {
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
    // Go's `appendJSON`: a value that is not concrete is reported as such, where it is.
    if !k.is_bottom() && !c.is_concrete(v) {
        let mut e = CallError::incomplete(format!(
            "cannot convert incomplete value {} to JSON",
            cuecue_stdlib::text::strconv::quote(&c.format(v))
        ));
        e.at_all(&c.positions(v));
        return Err(e);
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

/// The CUE value of a decoded node. Duplicate keys unify, as in CUE.
///
/// Like the AST Go's decoders return, its parts are at their positions in `file` (see
/// [`Call::source_file`]).
pub(crate) fn from_data(c: &mut Call<'_>, n: NodeRef<'_, '_>, file: u32) -> Result<Val, CallError> {
    let l = lit(c, n, file)?;
    Ok(c.lit_value(l))
}

fn lit(c: &mut Call<'_>, n: NodeRef<'_, '_>, file: u32) -> Result<Lit, CallError> {
    let at = n.span().start;
    let v = match n.kind() {
        D::Null | D::Empty => Val::null(),
        D::Bool(b) => Val::bool(*b),
        D::Int(t) | D::Float(t) => Val::num(
            parse_literal(t).map_err(|e| CallError::new(format!("invalid number {t}: {e}")))?,
        ),
        D::String(s) => Val::string(s),
        D::Bytes(b) => Val::bytes(b),
        D::DateTime(s, k) => {
            // As CUE's TOML decoder writes it: `"…" & time.Format(layout)`, so an invalid one
            // fails at its field.
            let layout = match k {
                DateTimeKind::LocalDate => cuecue_stdlib::time::RFC3339_DATE,
                DateTimeKind::LocalTime => "15:04:05",
                DateTimeKind::LocalDateTime => "2006-01-02T15:04:05",
                DateTimeKind::DateTime => cuecue_stdlib::time::RFC3339,
            };
            let s = c.lit(&Val::string(s), file, at)?;
            let layout = c.lit(&Val::string(layout), file, at)?;
            return c.lit_and_call(s, ("time", "Format"), &[layout], file, at);
        }
        D::List(_) => {
            let items = n
                .items()
                .map(|e| lit(c, e, file))
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(c.lit_list(&items, file, at));
        }
        D::Map(_) => {
            let mut fields = Vec::new();
            for (k, v) in n.entries() {
                let key = k.as_str().unwrap_or_default().to_owned();
                fields.push((key, k.span().start, lit(c, v, file)?));
            }
            return Ok(c.lit_struct(&fields, file, at));
        }
        _ => return Err(CallError::new("unsupported data")),
    };
    c.lit(&v, file, at)
}

/// Whether a value has no errors anywhere (Go `Validate()`, which reports every error; see
/// `Call::check_final` for `Final`).
pub(crate) fn check(c: &mut Call<'_>, v: &Val) -> Result<(), CallError> {
    let mut errs = Vec::new();
    collect(c, v, &mut errs)?;
    let mut all = errs.into_iter();
    match all.next() {
        None => Ok(()),
        Some(mut first) => {
            first.children.extend(all);
            Err(first)
        }
    }
}

fn collect(c: &mut Call<'_>, v: &Val, out: &mut Vec<CallError>) -> Result<(), CallError> {
    let k = c.kind_of(v);
    if k.is_bottom() {
        out.push(c.as_bool(v).err().map_or_else(
            || CallError::new("invalid value"),
            |e| CallError { raw: false, ..e },
        ));
    } else if k == Kind::LIST {
        for e in c.as_list(v)? {
            collect(c, &e, out)?;
        }
    } else if k == Kind::STRUCT {
        for (_, e) in c.as_fields(v)? {
            collect(c, &e, out)?;
        }
    }
    Ok(())
}
