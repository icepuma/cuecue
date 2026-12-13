//! YAML block collections use indentation. Use the decoder's original byte
//! spans so that nested mappings keep their own field scopes.
use super::{Cursor, literal};
use cuecue_encoding::{FileId, Kind, yaml::decode_stream};

// Each document must be parsed separately. A broken token in one
// document must not hide valid declarations after the next header.
fn segments(input: &str) -> Vec<(usize, &str)> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut pos = 0;
    let mut occupied = false;
    for line in input.split_inclusive('\n') {
        let marker = |prefix| {
            line.strip_prefix(prefix)
                .is_some_and(|tail| tail.is_empty() || tail.starts_with([' ', '\t', '\r', '\n']))
        };
        if marker("---") && occupied {
            parts.push((start, &input[start..pos]));
            start = pos;
        }
        let trimmed = line.trim_start();
        occupied |= !trimmed.is_empty() && !trimmed.starts_with(['#', '%']);
        pos += line.len();
        if marker("...") {
            parts.push((start, &input[start..pos]));
            start = pos;
            occupied = false;
        }
    }
    if occupied {
        parts.push((start, &input[start..]));
    }
    parts
}

fn decode(input: &str) -> Option<cuecue_encoding::Data<'_>> {
    // A header with a comment group alone contributes comments to the
    // next document. A bare header represents an explicit null instead.
    if input.strip_prefix("---").is_some_and(|body| {
        body.trim_start().starts_with('#')
            && body
                .lines()
                .all(|l| l.trim().is_empty() || l.trim_start().starts_with('#'))
    }) {
        return None;
    }
    match decode_stream(input, FileId(0)) {
        Ok(data) => Some(data),
        Err(e) => {
            let start = e.span?.start as usize;
            if start >= input.len() {
                return None;
            }
            let prefix = input.get(..start)?;
            if prefix.trim().is_empty() {
                return None;
            }
            decode_stream(prefix, FileId(0)).ok()
        }
    }
}

pub(super) fn yaml<'a>(
    graph: &mut super::Graph<'a>,
    root: super::Id,
    path: &str,
    src: &'a str,
    at: usize,
) -> Option<()> {
    let input = src.strip_prefix('\u{feff}').unwrap_or(src);
    let mut count = 0;
    for (pos, segment) in segments(input) {
        let Some(stream) = decode(segment) else {
            continue;
        };
        count += stream.documents().len();
        // Go composes several documents as a synthetic list. That list
        // has no source position, so the editor has no file evaluator.
        if count > 1 {
            return None;
        }
        let offset = src.len() - input.len() + pos;
        let focus = at
            .checked_sub(offset)
            .and_then(|local| mapping(stream.root()?, segment, local, offset));
        let file = graph
            .index
            .as_mut()
            .map_or(0, |h| h.file(path, src, None, Some(at), root, false));
        let id = focus.map(|(cursor, id)| {
            graph.cursor = cursor;
            id
        });
        graph.add_data(
            root,
            file,
            super::FileKind::Yaml,
            stream,
            offset,
            (Some(at), id),
        );
    }
    Some(())
}

fn mapping(
    mut node: cuecue_encoding::NodeRef<'_, '_>,
    input: &str,
    at: usize,
    offset: usize,
) -> Option<(Cursor, cuecue_encoding::NodeId)> {
    let mut root = true;
    loop {
        let span = node.span();
        let start = span.start as usize;
        let end = span.end as usize;
        let contains = |s: cuecue_syntax::Span| (s.start as usize..=s.end as usize).contains(&at);
        if matches!(node.kind(), Kind::List(_)) {
            node = node.items().find(|child| contains(child.span()))?;
            root = false;
            continue;
        }
        if !matches!(node.kind(), Kind::Map(_)) {
            return None;
        }
        let mut cursor = Cursor {
            start: at,
            ..Cursor::default()
        };
        let mut nested = None;
        let flow = input[start..].starts_with('{');
        cursor.suffix = flow && at == start && !root;
        if at >= end && (flow || !root) {
            return None;
        }
        let mut entries = node.entries().peekable();
        while let Some((key, value)) = entries.next() {
            let k = key.span().start as usize;
            if at < k {
                break;
            }
            let name = key.as_str().unwrap_or_default();
            if literal::is_valid_ident(name) && at <= k + name.len() {
                cursor.start = k;
                break;
            }
            if at == k {
                cursor.suffix = true;
                break;
            }
            if contains(key.span()) {
                return None;
            }
            let v = value.span();
            // Go creates an explicit null literal after the separator
            // for a missing scalar. Its CUE span includes all four bytes.
            if v.start == v.end && matches!(value.kind(), Kind::Null) {
                // At the end of a mapping the decoder inserts a space
                // before null. Before a sibling it inserts only null.
                let pos =
                    (v.start as usize + usize::from(entries.peek().is_none())).min(input.len());
                if (pos..=pos + "null".len()).contains(&at) {
                    return None;
                }
                continue;
            }
            if contains(v) {
                if at == v.end as usize
                    && entries
                        .peek()
                        .is_some_and(|(key, _)| key.span().start == v.end)
                {
                    continue;
                }
                nested = Some(value);
                break;
            }
            if at < v.start as usize {
                break;
            }
        }
        if let Some(child) = nested {
            node = child;
            root = false;
            continue;
        }
        cursor.start += offset;
        return Some((cursor, node.id()));
    }
}
