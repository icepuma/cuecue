//! Conversions between CUE values and the `cuecue-encoding` data tree, for the encoding
//! packages (`Marshal` builds a tree from a value, `Unmarshal` a value from a tree).

use cuecue_encoding::{Builder, Data, DateTimeKind, FileId, Kind as D, NodeId, NodeRef, Span};
use cuecue_eval::builtin::{Call, CallError, Lit, Val};
use cuecue_eval::{Kind, Pos};
use cuecue_num::compile_literal;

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

/// Compile all elements before returning errors, as for a CUE list or struct literal.
pub(crate) fn collect_literals<T>(
    items: impl Iterator<Item = Result<T, CallError>>,
) -> Result<Vec<T>, CallError> {
    let mut error: Option<CallError> = None;
    let mut values = Vec::with_capacity(items.size_hint().0);
    for item in items {
        match item {
            Ok(value) => values.push(value),
            Err(e) => match &mut error {
                Some(first) => first.children.push(e),
                None => error = Some(e),
            },
        }
    }
    error.map_or(Ok(values), Err)
}

pub(crate) fn lit(c: &mut Call<'_>, n: NodeRef<'_, '_>, file: u32) -> Result<Lit, CallError> {
    let at = n.span().start;
    let v = match n.kind() {
        D::Null | D::Empty => Val::null(),
        D::Bool(b) => Val::bool(*b),
        D::Int(t) | D::Float(t) => {
            // YAML represents -Inf as a unary minus applied to an Inf literal.
            // Signed TOML numbers retain the sign in the literal.
            let text = if t == "-Inf" { "Inf" } else { t.as_ref() };
            Val::num(
                compile_literal(text)
                    .map_err(|e| CallError::new(e).at(Pos { file, offset: at }))?,
            )
        }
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
            let items = collect_literals(n.items().map(|e| lit(c, e, file)))?;
            return Ok(c.lit_list(&items, file, at));
        }
        D::Map(_) => {
            let fields = collect_literals(n.entries().map(|(k, v)| {
                let key = k.as_str().unwrap_or_default().to_owned();
                Ok((key, k.span().start, lit(c, v, file)?))
            }))?;
            return Ok(c.lit_struct(&fields, file, at));
        }
        _ => return Err(CallError::new("unsupported data")),
    };
    c.lit(&v, file, at)
}
