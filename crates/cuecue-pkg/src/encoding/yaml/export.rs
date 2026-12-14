//! Preserve CUE source information when exporting data for the CLI and YAML builtins.

use cuecue_encoding::{Builder, Data, FileId, Kind, NodeId, Span, yaml};
use cuecue_eval::builtin::CallError;
use cuecue_eval::{Exported, Pos, Runtime, VertexId};

/// Source information used by YAML encoders for a single exported node.
#[derive(Debug, Default)]
pub struct YamlMetadata {
    /// Tag selected from the field or declaration attributes.
    pub tag: Option<String>,
    /// Original list literal spelling, when it differs from the canonical form.
    pub literal: Option<String>,
}

/// Tags and literal spellings indexed by child paths into the exported document.
/// The result is sorted by path. For a scalar call argument, pass its
/// source spelling separately because evaluation returns a plain value.
///
/// # Errors
///
/// Invalid or conflicting tags include the attribute position.
pub fn yaml_metadata(
    rt: &mut Runtime,
    v: VertexId,
    e: &Exported,
    literal: Option<String>,
) -> Result<Vec<(Vec<usize>, YamlMetadata)>, CallError> {
    let mut out = Vec::new();
    let mut path = Vec::new();
    let mut meta = yaml_tags_at(rt, v, e, &mut path, &mut out)?;
    meta.literal = literal.or(meta.literal);
    if meta.tag.is_some() || meta.literal.is_some() {
        out.push((Vec::new(), meta));
    }
    out.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// Go's YAML encoder: the tags below `v`, encoded first, then the tag of `v`'s
/// declaration attributes, which the caller replaces with a field tag.
fn yaml_tags_at(
    rt: &mut Runtime,
    v: VertexId,
    e: &Exported,
    path: &mut Vec<usize>,
    out: &mut Vec<(Vec<usize>, YamlMetadata)>,
) -> Result<YamlMetadata, CallError> {
    // Nested values recurse here, on a grown stack as Go's goroutine stacks grow.
    cuecue_eval::grow_stack(|| yaml_tags_at_inner(rt, v, e, path, out))
}

fn yaml_tags_at_inner(
    rt: &mut Runtime,
    v: VertexId,
    e: &Exported,
    path: &mut Vec<usize>,
    out: &mut Vec<(Vec<usize>, YamlMetadata)>,
) -> Result<YamlMetadata, CallError> {
    let children: Vec<(&str, &Exported)> = match e {
        Exported::Struct(fs) => fs.iter().map(|(k, x)| (k.as_str(), x)).collect(),
        Exported::List(xs) => xs.iter().map(|x| ("", x)).collect(),
        _ => Vec::new(),
    };
    if !children.is_empty() {
        // Export already selected a default. Its children carry the
        // literal spelling and field attributes of that branch.
        let selected = rt.default(v).unwrap_or(v);
        let fields = rt.fields(selected);
        let list = matches!(e, Exported::List(_));
        let mut regular = fields
            .iter()
            .filter(|f| !f.is_hidden() && !f.is_definition() && !f.optional);
        for (i, (name, x)) in children.into_iter().enumerate() {
            let f = if list {
                regular.next()
            } else {
                fields
                    .iter()
                    .find(|f| f.name == name && !f.is_hidden() && !f.is_definition() && !f.optional)
            };
            let Some(f) = f else { continue };
            path.push(i);
            let mut meta = yaml_tags_at(rt, f.value, x, path, out)?;
            let attrs = if list {
                Vec::new()
            } else {
                rt.field_attributes(f.value)
            };
            meta.tag = yaml_tag(&attrs)?.or(meta.tag);
            if meta.tag.is_some() || meta.literal.is_some() {
                out.push((path.clone(), meta));
            }
            path.pop();
        }
    }
    let attrs = rt.decl_attributes(v);
    let tag = yaml_tag(&attrs)?;
    let mut literal = None;
    if matches!(e, Exported::Num(_) | Exported::String(_)) {
        let source = rt.base_vertex(v).unwrap_or(v);
        if rt.label(source).as_index().is_some() {
            literal = rt.literal_text(source);
        }
    }
    Ok(YamlMetadata { tag, literal })
}

/// Go's `extractYAMLTag`: the tag of the `@yaml(,tag="...")` attributes among `attrs`.
fn yaml_tag(attrs: &[(cuecue_eval::Attr, Pos)]) -> Result<Option<String>, CallError> {
    let error = |pos, msg: String| CallError::new(msg).at(pos);
    let q = cuecue_encoding::json::go_quote;
    let mut tag: Option<(String, Pos)> = None;
    for (a, pos) in attrs.iter().filter(|(a, _)| a.name == "yaml") {
        let parsed = cuecue_load::parse_attr(&a.body);
        let val = parsed.lookup(1, "tag").map_err(CallError::new)?;
        let Some(val) = val.filter(|v| !v.is_empty()) else {
            continue;
        };
        if let Some((prev, _)) = &tag
            && prev != val
        {
            return Err(error(
                *pos,
                format!("yaml: conflicting tags {} and {}", q(prev), q(val)),
            ));
        }
        tag = Some((val.to_owned(), *pos));
    }
    let Some((value, pos)) = tag else {
        return Ok(None);
    };
    if cuecue_encoding::yaml::goccy() && cuecue_encoding::yaml::goccy_tag(&value).is_none() {
        return Err(error(
            pos,
            format!(
                r#"yaml: invalid tag {}: must be a local tag starting with "!", or a URI"#,
                q(&value)
            ),
        ));
    }
    Ok(Some(value))
}

/// Build the encoder tree. YAML preserves source literals and tags. Other
/// data encoders pass `None` for the YAML codec and use decimal numbers.
pub fn exported_data<'a>(
    e: &'a Exported,
    metadata: &[(Vec<usize>, YamlMetadata)],
    preview: Option<bool>,
) -> Data<'a> {
    let mut b = Builder::new(FileId(0));
    let root = build(&mut b, e, &mut Vec::new(), metadata, preview);
    b.document(root);
    b.finish()
}

// The preview encoder keeps the token if it is a YAML core number.
// CUE separators are stripped before rendering decimal digits. Other
// bases and SI suffixes require the evaluated decimal value.
fn yaml_number(n: &cuecue_eval::Num, literal: Option<&str>, goccy: bool) -> String {
    // The compiler folds unary minus. Go exports that expression as
    // an evaluated number, not as the operand's original literal.
    if let Some(text) = literal.filter(|s| !s.starts_with('-')) {
        // A CUE token is already valid in its base. YAML core excludes
        // binary literals, uppercase prefixes and digit separators.
        if matches!(text.get(..2), Some("0x" | "0X" | "0o" | "0b")) {
            if !goccy || ((text.starts_with("0x") || text.starts_with("0o")) && !text.contains('_'))
            {
                return text.to_owned();
            }
        } else if yaml::is_yaml_style_float(text) {
            return text.to_owned();
        } else {
            let mut decimal = text.replace('_', "");
            if yaml::is_yaml_style_float(&decimal) {
                // Go permits separators between digits. CUE also permits
                // them immediately after a decimal point or exponent sign.
                if !goccy
                    && text
                        .as_bytes()
                        .windows(2)
                        .all(|pair| pair[1] != b'_' || pair[0].is_ascii_digit())
                {
                    return text.to_owned();
                }
                decimal.make_ascii_lowercase();
                if decimal.starts_with('.') {
                    decimal.insert(0, '0');
                }
                return decimal;
            }
        }
    }
    let mut text = n.to_json();
    if n.kind() == cuecue_eval::NumKind::Float && !text.contains(['.', 'E', 'e']) {
        text.push_str(".0");
    }
    text
}

/// An exported value as an encoder tree, with YAML metadata sorted by child-index path.
fn build<'a>(
    b: &mut Builder<'a>,
    e: &'a cuecue_eval::Exported,
    path: &mut Vec<usize>,
    metadata: &[(Vec<usize>, YamlMetadata)],
    preview: Option<bool>,
) -> NodeId {
    // Nested values recurse here, on a grown stack as Go's goroutine stacks grow.
    cuecue_eval::grow_stack(|| build_inner(b, e, path, metadata, preview))
}

fn build_inner<'a>(
    b: &mut Builder<'a>,
    e: &'a cuecue_eval::Exported,
    path: &mut Vec<usize>,
    metadata: &[(Vec<usize>, YamlMetadata)],
    preview: Option<bool>,
) -> NodeId {
    use cuecue_eval::Exported as E;
    let sp = Span::new(0, 0);
    let meta = metadata
        .binary_search_by(|(p, _)| p.as_slice().cmp(path))
        .ok()
        .map(|i| &metadata[i].1);
    let literal = meta.and_then(|m| m.literal.as_deref());
    let id = match e {
        E::Null => b.scalar(Kind::Null, sp),
        E::Bool(x) => b.scalar(Kind::Bool(*x), sp),
        E::Num(n) => {
            let t = if let Some(goccy) = preview {
                yaml_number(n, literal, goccy)
            } else {
                n.to_json()
            };
            match n.kind() {
                cuecue_eval::NumKind::Int => b.scalar(Kind::Int(t.into()), sp),
                cuecue_eval::NumKind::Float => b.scalar(Kind::Float(t.into()), sp),
            }
        }
        E::String(s) => {
            let id = b.string(s.as_str(), sp);
            if let Some(text) = literal {
                b.multiline(id, text.trim_start_matches('#').starts_with("\"\"\""));
            }
            id
        }
        E::Bytes(x) => b.scalar(Kind::Bytes(x.as_slice().into()), sp),
        E::List(xs) => {
            let mut ids = Vec::with_capacity(xs.len());
            for (i, x) in xs.iter().enumerate() {
                path.push(i);
                ids.push(build(b, x, path, metadata, preview));
                path.pop();
            }
            b.list(&ids, sp)
        }
        E::Struct(fs) => {
            let mut ids = Vec::with_capacity(fs.len() * 2);
            for (i, (k, v)) in fs.iter().enumerate() {
                ids.push(b.string(k.as_str(), sp));
                path.push(i);
                ids.push(build(b, v, path, metadata, preview));
                path.pop();
            }
            b.map(&ids, sp)
        }
    };
    if let Some(t) = meta.and_then(|m| m.tag.as_deref()) {
        b.tag(id, t);
    }
    id
}
